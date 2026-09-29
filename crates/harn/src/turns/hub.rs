use std::sync::Arc;

use harn_protocol::v1::{self, UiCommand};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::completion::{Completer, ModelReply};
use super::gate::ToolBus;
use super::limits::COMPACT_FAILED;
use super::plugin::{SessionHandle, TurnPlugin};
use super::session::{apply_slots, lock_session};
use crate::plugins::user_input::InputBroker;
use crate::server::log::{CommandOutcome, EventLog, INVALID_COMMAND_ID};

pub(crate) fn read_slot(slot: &std::sync::Mutex<String>) -> String {
    match slot.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

pub(crate) fn write_slot(slot: &std::sync::Mutex<String>, value: &str) {
    match slot.lock() {
        Ok(mut guard) => *guard = value.to_string(),
        Err(poisoned) => *poisoned.into_inner() = value.to_string(),
    }
}

pub(super) struct ActiveTurn {
    pub(super) command_id: String,
    pub(super) cancel: CancellationToken,
}

pub(super) struct TurnInner {
    pub(super) session: Option<SessionHandle>,
    pub(super) active: Option<ActiveTurn>,
    pub(super) plugins: Vec<Arc<dyn TurnPlugin>>,
}

pub(super) struct Finished {
    pub(super) reply: ModelReply,
    pub(super) reasoning: String,
}

pub(super) enum TurnStop {
    Static(&'static str),
    Detail(String),
}

impl TurnStop {
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Static(text) => text,
            Self::Detail(text) => text,
        }
    }

    pub(super) fn static_reason(&self) -> &'static str {
        match self {
            Self::Static(text) => text,
            Self::Detail(_) => COMPACT_FAILED,
        }
    }
}

impl From<&'static str> for TurnStop {
    fn from(text: &'static str) -> Self {
        Self::Static(text)
    }
}

pub(super) struct Job {
    pub(super) command_id: String,
    pub(super) prompt: String,
    pub(super) cancel: CancellationToken,
}

/// Transcript, plugin list, and the single active turn.
pub(crate) struct TurnHub {
    pub(super) log: Arc<Mutex<EventLog>>,
    pub(super) inner: Mutex<TurnInner>,
    pub(super) completer: Arc<dyn Completer>,
    pub(super) tools: superglue::tools::ToolRegistry,
    pub(super) bus: Arc<ToolBus>,
    pub(super) input: Arc<InputBroker>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    pub(super) model: Arc<std::sync::Mutex<String>>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    pub(super) thinking: Arc<std::sync::Mutex<String>>,
    /// Model from config. A new session restores this when the path has no model.
    pub(super) boot_model: String,
    /// Thinking level from config. A new session restores this when the path has none.
    pub(super) boot_thinking: String,
}

/// Live model name and thinking level. The completer reads the same mutexes.
pub(crate) struct ModelSlots {
    pub(crate) model: Arc<std::sync::Mutex<String>>,
    pub(crate) thinking: Arc<std::sync::Mutex<String>>,
}

impl TurnHub {
    /// Create a hub that shares `log` with the HTTP routes.
    pub(crate) fn new(
        log: Arc<Mutex<EventLog>>,
        completer: Arc<dyn Completer>,
        plugins: Vec<Arc<dyn TurnPlugin>>,
        tools: superglue::tools::ToolRegistry,
        bus: Arc<ToolBus>,
        input: Arc<InputBroker>,
        slots: ModelSlots,
    ) -> Self {
        let model = slots.model;
        let thinking = slots.thinking;
        let boot_model = read_slot(&model);
        let boot_thinking = read_slot(&thinking);
        let session = plugins.iter().find_map(|plugin| plugin.session());
        if let Some(session) = session.as_ref() {
            let session = lock_session(session);
            apply_slots(
                &model,
                &thinking,
                &boot_model,
                &boot_thinking,
                Some(&session),
            );
        }
        Self {
            log,
            inner: Mutex::new(TurnInner {
                session,
                active: None,
                plugins,
            }),
            completer,
            tools,
            bus,
            input,
            model,
            thinking,
            boot_model,
            boot_thinking,
        }
    }

    /// Model name used for the next completion.
    pub(crate) fn current_model(&self) -> String {
        read_slot(&self.model)
    }

    /// Thinking level used for the next completion.
    pub(crate) fn current_thinking(&self) -> String {
        read_slot(&self.thinking)
    }

    /// Cancel the active model call. The turn task stores the error event.
    pub(crate) async fn cancel_active(&self) {
        let inner = self.inner.lock().await;
        if let Some(active) = &inner.active {
            active.cancel.cancel();
        }
    }

    /// User and assistant messages on the active path.
    #[cfg(test)]
    pub(crate) async fn history_len(&self) -> usize {
        let inner = self.inner.lock().await;
        inner
            .session
            .as_ref()
            .map(|session| lock_session(session).projection().messages.len())
            .unwrap_or(0)
    }

    /// Active session id and leaf id. The leaf is empty when there are no entries.
    pub(crate) async fn session_ids(&self) -> (String, String) {
        let inner = self.inner.lock().await;
        let Some(session) = inner.session.as_ref() else {
            return (String::new(), String::new());
        };
        let session = lock_session(session);
        (
            session.id().to_string(),
            session.leaf_id().unwrap_or("").to_string(),
        )
    }

    /// Dispatch submit and cancel. Other commands stay on [`EventLog::apply`].
    pub(crate) async fn handle(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        match &command.command {
            Some(v1::ui_command::Command::Submit(_)) => self.handle_submit(command).await,
            Some(v1::ui_command::Command::Cancel(_)) => self.handle_cancel(command).await,
            Some(v1::ui_command::Command::AnswerInput(_)) => self.handle_answer(command).await,
            Some(v1::ui_command::Command::SetModel(_)) => self.handle_set_model(command).await,
            Some(v1::ui_command::Command::SetThinking(_)) => {
                self.handle_set_thinking(command).await
            }
            Some(v1::ui_command::Command::NewSession(_)) => self.handle_new_session(command).await,
            Some(v1::ui_command::Command::Branch(_)) => self.handle_branch(command).await,
            Some(v1::ui_command::Command::Fork(_)) => self.handle_fork(command).await,
            Some(v1::ui_command::Command::Compact(_)) => self.handle_compact(command).await,
            _ => CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        }
    }
}
