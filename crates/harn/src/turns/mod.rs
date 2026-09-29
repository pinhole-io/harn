//! One in-flight model turn.
//!
//! Lock `inner` before `log`. Do not hold either lock across the model call.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::FutureExt;
use harn_protocol::v1::{self, UiCommand};
use harn_protocol::{
    assistant_with_usage, delta_event, error_event, reasoning_event, session_changed_event,
    user_prompt_event,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

mod gate;
mod model;
mod plugin;

use crate::plugins::sessions::{
    AssistantDraft, ProjectedMessage, ProjectedRole, Projection, Session, SessionError, ToolDraft,
};
use crate::plugins::user_input::InputBroker;
use crate::prompting::{PromptBuilder, PromptContext, PromptSlots};
use crate::server::log::{
    CommandOutcome, EventLog, INVALID_COMMAND_ID, INVALID_FIELD, SOURCE_SERVER, valid_command_id,
    valid_token,
};
use plugin::{Hook, ToolPoint, TurnDone, TurnPrep, TurnRole, run_hook, run_prompt};

pub(crate) use crate::prompting::PromptBlocks;
pub(crate) use gate::{ToolBus, registry_from};
pub(crate) use model::SuperGlueCompleter;
pub(crate) use plugin::{
    MAX_PLUGINS, PluginContext, PluginRouter, SessionHandle, TurnMessage, TurnPlugin, catalog_with,
    valid_plugin_id,
};
pub use plugin::{PluginReport, PluginStatus, plugin_report};

const MAX_PROMPT_BYTES: usize = 16 * 1024;
const MAX_REPLY_BYTES: usize = 64 * 1024;
const DELTA_CHARS: usize = 32;
const COMPACT_PASSES: usize = 4;
const SUMMARY_SYSTEM: &str = "Summarize the earlier conversation. Keep decisions, names, and open work. Reply with the summary only.";

const TURN_IN_PROGRESS: &str = "turn in progress";
const INVALID_MODEL: &str = "invalid model";
const INVALID_THINKING: &str = "invalid thinking level";
const NO_TURN: &str = "no turn";
const TURN_CANCELLED: &str = "turn cancelled";
const TURN_FAILED: &str = "turn failed";
const REPLY_TOO_LARGE: &str = "reply too large";
const ENCODE_FAILED: &str = "failed to encode event";
const COMPACT_FAILED: &str = "compaction failed";
const CONTEXT_TOO_LARGE: &str = "context too large";
const NOTHING_TO_COMPACT: &str = "nothing to compact";
const SESSIONS_DISABLED: &str = "sessions plugin is disabled";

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

/// Failure from the model call.
///
/// Detail strings are passed through [`crate::fault::safe_error`].
/// They do not carry the prompt, the key, or tool output.
pub(crate) enum CompleterError {
    /// The cancel token fired.
    Cancelled,
    /// The provider key is missing. The string names the provider, not the key.
    Credentials(String),
    /// The provider or tool round failed. The string is the cause.
    Failed(String),
    /// [`plugin::Hook::BeforeTool`] rejected the call.
    Plugin(String),
}

/// One streamed piece from the model or a tool call.
pub(crate) enum StreamPiece {
    /// Visible reply text.
    Text(String),
    /// Model reasoning. This is not part of the reply.
    Reasoning(String),
    /// A tool call, result, or block. `drive` stores this after the text ahead of it.
    Tool(ToolPiece),
    /// A question waiting for an attached client.
    Input(InputPiece),
}

/// One tool notice waiting on the turn lane.
#[derive(Clone)]
pub(crate) struct ToolPiece {
    /// Tool name.
    pub(crate) name: String,
    /// Call, result, or blocked.
    pub(crate) point: ToolPoint,
    /// `true` when `point` is a successful result.
    pub(crate) ok: bool,
    /// Short reason when the call is blocked or the result is not ok.
    pub(crate) error: String,
    /// JSON arguments the model passed.
    pub(crate) arguments: String,
}

/// One user-input request waiting on the turn lane.
pub(crate) struct InputPiece {
    /// Typed request sent to the attached client.
    pub(crate) request: harn_protocol::v1::InputRequest,
}

/// Ordered pieces for one turn. The turn loop is the only publisher.
pub(crate) struct PieceLane {
    pieces: std::sync::Mutex<Vec<StreamPiece>>,
    notify: tokio::sync::Notify,
}

impl PieceLane {
    pub(crate) fn new() -> Self {
        Self {
            pieces: std::sync::Mutex::new(Vec::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Append `piece` and wake the turn loop.
    pub(crate) fn push(&self, piece: StreamPiece) {
        match self.pieces.lock() {
            Ok(mut guard) => guard.push(piece),
            Err(poisoned) => poisoned.into_inner().push(piece),
        }
        self.notify.notify_one();
    }

    /// Take every piece pushed since the last take.
    pub(crate) fn take(&self) -> Vec<StreamPiece> {
        match self.pieces.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        }
    }

    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Token counts from the latest model call. Absent fields mean the provider sent none.
pub(crate) struct TokenCounts {
    pub prompt_tokens: u32,
    pub cached_tokens: u32,
}

/// One finished model call.
pub(crate) struct ModelReply {
    pub text: String,
    pub usage: Option<TokenCounts>,
}

/// Streams one reply. Tests supply a fake. Production uses SuperGlue.
pub(crate) trait Completer: Send + Sync {
    /// Push pieces on `lane`, then return the full reply.
    ///
    /// An empty `tools` registry uses a completion with no tool round.
    /// `usage` is the latest call, not a sum across tool rounds.
    fn complete<'a>(
        &'a self,
        prompt: &'a PromptBlocks,
        messages: &'a [TurnMessage],
        tools: &'a superglue::tools::ToolRegistry,
        cancel: CancellationToken,
        lane: Arc<PieceLane>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>>;
}

struct ActiveTurn {
    command_id: String,
    cancel: CancellationToken,
}

struct TurnInner {
    session: Option<SessionHandle>,
    active: Option<ActiveTurn>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
}

struct Finished {
    reply: ModelReply,
    reasoning: String,
}

enum TurnStop {
    Static(&'static str),
    Detail(String),
}

impl TurnStop {
    fn as_str(&self) -> &str {
        match self {
            Self::Static(text) => text,
            Self::Detail(text) => text,
        }
    }

    fn static_reason(&self) -> &'static str {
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

struct Job {
    command_id: String,
    prompt: String,
    cancel: CancellationToken,
}

/// Transcript, plugin list, and the single active turn.
pub(crate) struct TurnHub {
    log: Arc<Mutex<EventLog>>,
    inner: Mutex<TurnInner>,
    completer: Arc<dyn Completer>,
    tools: superglue::tools::ToolRegistry,
    bus: Arc<ToolBus>,
    input: Arc<InputBroker>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    model: Arc<std::sync::Mutex<String>>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    thinking: Arc<std::sync::Mutex<String>>,
    /// Model from config. A new session restores this when the path has no model.
    boot_model: String,
    /// Thinking level from config. A new session restores this when the path has none.
    boot_thinking: String,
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

    async fn handle_answer(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let (request_id, answer) = match &command.command {
            Some(v1::ui_command::Command::AnswerInput(answer)) => {
                (answer.request_id.clone(), answer.answer.clone())
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&request_id) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        {
            let log = self.log.lock().await;
            if let Some(ack) = log.stored_ack(&command.command_id) {
                return CommandOutcome::Ack(ack);
            }
            if !log.has_ack_room() {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, "too many commands"),
                );
            }
        }
        let result: Result<(), crate::plugins::user_input::InputAnswerError> = self
            .input
            .answer(
                self.active_command_id().await.as_deref().unwrap_or(""),
                &request_id,
                answer,
            )
            .await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        let ack = match result {
            Ok(()) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: true,
                event_seq: log.last_seq(),
                error: String::new(),
            },
            Err(err) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: false,
                event_seq: log.last_seq(),
                error: err.message().to_string(),
            },
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn active_command_id(&self) -> Option<String> {
        self.inner
            .lock()
            .await
            .active
            .as_ref()
            .map(|active| active.command_id.clone())
    }

    async fn handle_submit(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        let prompt = match &command.command {
            Some(v1::ui_command::Command::Submit(submit)) => submit.text.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&command.source) || !prompt_ok(&prompt) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let (ack, job) = {
            let mut inner = self.inner.lock().await;
            let mut log = self.log.lock().await;
            if let Some(ack) = log.stored_ack(&command.command_id) {
                return CommandOutcome::Ack(ack);
            }
            if !log.has_ack_room() {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, "too many commands"),
                );
            }
            if inner.active.is_some() {
                return CommandOutcome::Ack(log.rejection(&command.command_id, TURN_IN_PROGRESS));
            }
            if let Some(session) = inner.session.as_ref()
                && let Err(err) = lock_session(session).append_user(&prompt)
            {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
            let event = user_prompt_event(&prompt, &command.command_id);
            let ack = match log.store_acceptance(&command.command_id, &command.source, event) {
                Ok(ack) => ack,
                Err(reason) => return CommandOutcome::BadRequest(reason),
            };
            let cancel = CancellationToken::new();
            inner.active = Some(ActiveTurn {
                command_id: command.command_id.clone(),
                cancel: cancel.clone(),
            });
            (
                ack,
                Job {
                    command_id: command.command_id,
                    prompt,
                    cancel,
                },
            )
        };
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let command_id = job.command_id.clone();
            let run = AssertUnwindSafe(hub.run_turn(job));
            let outcome = run.catch_unwind().await;
            hub.clear_active(&command_id).await;
            if outcome.is_err() {
                hub.store_error(&command_id, TURN_FAILED).await;
            }
        });
        CommandOutcome::Ack(ack)
    }

    async fn handle_set_model(&self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let model = match &command.command {
            Some(v1::ui_command::Command::SetModel(set)) => set.model.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !crate::config::valid_model(&model) {
            return self.reject_stored(&command.command_id, INVALID_MODEL).await;
        }
        let inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        if inner.active.is_some() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, TURN_IN_PROGRESS));
        }
        if let Some(session) = inner.session.as_ref()
            && let Err(err) = lock_session(session).append_model(&model)
        {
            return CommandOutcome::Ack(log.rejection(&command.command_id, err.client_reason()));
        }
        write_slot(&self.model, &model);
        tracing::info!(model = %model, "model set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn handle_set_thinking(&self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let raw = match &command.command {
            Some(v1::ui_command::Command::SetThinking(set)) => set.level.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        let Some(level) = crate::config::valid_thinking(&raw) else {
            return self
                .reject_stored(&command.command_id, INVALID_THINKING)
                .await;
        };
        let inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        if inner.active.is_some() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, TURN_IN_PROGRESS));
        }
        if let Some(session) = inner.session.as_ref()
            && let Err(err) = lock_session(session).append_thinking(&level)
        {
            return CommandOutcome::Ack(log.rejection(&command.command_id, err.client_reason()));
        }
        write_slot(&self.thinking, &level);
        tracing::info!(thinking = %level, "thinking set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn handle_cancel(&self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        let Some(active) = &inner.active else {
            return CommandOutcome::Ack(log.rejection(&command.command_id, NO_TURN));
        };
        active.cancel.cancel();
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn reject_stored(&self, command_id: &str, reason: &'static str) -> CommandOutcome {
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(command_id, "too many commands"));
        }
        CommandOutcome::Ack(log.store_rejection(command_id, reason))
    }

    async fn run_turn(&self, job: Job) {
        self.bus.set_command(&job.command_id).await;
        self.input
            .begin_turn(&job.command_id, job.cancel.clone())
            .await;
        self.run_turn_inner(job).await;
        self.bus.clear_command().await;
    }

    async fn run_turn_inner(&self, job: Job) {
        if let Err(reason) = self.maybe_compact(&job.cancel).await {
            self.store_error(&job.command_id, reason.as_str()).await;
            return;
        }
        let (plugins, projection) = {
            let inner = self.inner.lock().await;
            let projection = inner
                .session
                .as_ref()
                .map(|session| lock_session(session).projection())
                .unwrap_or_else(empty_projection);
            (inner.plugins.clone(), projection)
        };
        let context = PromptContext {
            user_text: &job.prompt,
            system_note: &projection.system_note,
            current_time: jiff::Timestamp::now(),
        };
        let mut prompt_slots = PromptSlots::new();
        if let Err(err) = run_prompt(&plugins, &context, &mut prompt_slots) {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        let prompt = match PromptBuilder::new(context, prompt_slots).build() {
            Ok(prompt) => prompt,
            Err(reason) => {
                self.store_error(&job.command_id, reason).await;
                return;
            }
        };
        let mut prep = TurnPrep {
            messages: projection.messages.into_iter().map(to_turn).collect(),
        };
        if let Err(err) = run_hook(&plugins, Hook::BeforeModel(&mut prep)).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        if job.cancel.is_cancelled() {
            self.store_error(&job.command_id, TURN_CANCELLED).await;
            return;
        }
        let finished = match self.drive(&job, &prep, &prompt).await {
            Ok(finished) => finished,
            Err(reason) => {
                self.store_error(&job.command_id, reason.as_str()).await;
                return;
            }
        };
        let done = TurnDone {
            user_text: &job.prompt,
            assistant_text: &finished.reply.text,
        };
        if let Err(err) = run_hook(&plugins, Hook::AfterModel(&done)).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        tracing::debug!(
            user_bytes = done.user_text.len(),
            assistant_bytes = done.assistant_text.len(),
            "turn reply"
        );
        self.commit(&job.command_id, &finished).await;
    }

    async fn drive(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
    ) -> Result<Finished, TurnStop> {
        let lane = Arc::new(PieceLane::new());
        self.bus.install_lane(Arc::clone(&lane)).await;
        self.input.install_lane(Arc::clone(&lane)).await;
        let outcome = self.read_lane(job, prep, prompt, Arc::clone(&lane)).await;
        self.bus.clear_lane().await;
        self.input.clear_lane().await;
        outcome
    }

    async fn read_lane(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        lane: Arc<PieceLane>,
    ) -> Result<Finished, TurnStop> {
        let run = self.completer.complete(
            prompt,
            &prep.messages,
            &self.tools,
            job.cancel.clone(),
            Arc::clone(&lane),
        );
        tokio::pin!(run);
        let mut text_buf = DeltaBuf::default();
        let mut reason_buf = DeltaBuf::default();
        let mut reasoning = String::new();
        let mut result = None;
        loop {
            let notified = lane.notified();
            tokio::pin!(notified);
            let batch = lane.take();
            if batch.is_empty() {
                if result.is_some() {
                    break;
                }
                tokio::select! {
                    () = &mut notified => {}
                    value = &mut run, if result.is_none() => {
                        result = Some(value);
                    }
                }
                if text_buf.too_big {
                    job.cancel.cancel();
                }
                continue;
            }
            for piece in batch {
                self.absorb_piece(
                    &mut text_buf,
                    &mut reason_buf,
                    &mut reasoning,
                    &job.command_id,
                    piece,
                )
                .await?;
                if text_buf.too_big {
                    job.cancel.cancel();
                }
            }
        }
        for piece in lane.take() {
            self.absorb_piece(
                &mut text_buf,
                &mut reason_buf,
                &mut reasoning,
                &job.command_id,
                piece,
            )
            .await?;
        }
        self.flush_reasoning(&mut reason_buf, &job.command_id)
            .await?;
        self.flush_text(&mut text_buf, &job.command_id).await?;
        if text_buf.too_big {
            return Err(TurnStop::Static(REPLY_TOO_LARGE));
        }
        let value = match result {
            Some(value) => value,
            None => run.await,
        };
        match value {
            Ok(reply) if reply.text.len() > MAX_REPLY_BYTES => {
                Err(TurnStop::Static(REPLY_TOO_LARGE))
            }
            Ok(reply) => Ok(Finished { reply, reasoning }),
            Err(CompleterError::Cancelled) => Err(TurnStop::Static(TURN_CANCELLED)),
            Err(
                CompleterError::Credentials(message)
                | CompleterError::Failed(message)
                | CompleterError::Plugin(message),
            ) => Err(TurnStop::Detail(message)),
        }
    }

    async fn absorb_piece(
        &self,
        text: &mut DeltaBuf,
        reason: &mut DeltaBuf,
        reasoning: &mut String,
        command_id: &str,
        piece: StreamPiece,
    ) -> Result<(), &'static str> {
        match piece {
            StreamPiece::Text(chunk) => {
                // Thinking from this step stays ahead of the reply text.
                self.flush_reasoning(reason, command_id).await?;
                for piece in text.push(&chunk) {
                    self.publish_delta(command_id, &piece).await?;
                }
            }
            StreamPiece::Reasoning(chunk) => {
                if reason.too_big {
                    return Ok(());
                }
                reasoning.push_str(&chunk);
                // Reply text already on the lane stays ahead of this thought.
                self.flush_text(text, command_id).await?;
                for piece in reason.push(&chunk) {
                    self.publish_reasoning(command_id, &piece).await?;
                }
                if reason.too_big {
                    tracing::warn!("reasoning truncated");
                }
            }
            StreamPiece::Tool(piece) => {
                // The tool follows the thinking and text that asked for it.
                self.flush_reasoning(reason, command_id).await?;
                self.flush_text(text, command_id).await?;
                self.store_tool(&piece).await?;
                self.bus.record_tool(piece).await;
            }
            StreamPiece::Input(piece) => {
                self.flush_reasoning(reason, command_id).await?;
                self.flush_text(text, command_id).await?;
                self.store_input(&piece.request).await?;
            }
        }
        Ok(())
    }

    async fn flush_reasoning(
        &self,
        reason: &mut DeltaBuf,
        command_id: &str,
    ) -> Result<(), &'static str> {
        if let Some(piece) = reason.flush() {
            self.publish_reasoning(command_id, &piece).await?;
        }
        Ok(())
    }

    async fn flush_text(&self, text: &mut DeltaBuf, command_id: &str) -> Result<(), &'static str> {
        if let Some(piece) = text.flush() {
            self.publish_delta(command_id, &piece).await?;
        }
        Ok(())
    }

    async fn publish_delta(&self, command_id: &str, text: &str) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.publish_live(SOURCE_SERVER, delta_event(text, command_id))
            .map_err(|()| ENCODE_FAILED)?;
        Ok(())
    }

    async fn publish_reasoning(&self, command_id: &str, text: &str) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.publish_live(SOURCE_SERVER, reasoning_event(text, command_id))
            .map_err(|()| ENCODE_FAILED)?;
        Ok(())
    }

    async fn commit(&self, command_id: &str, finished: &Finished) {
        let reply = &finished.reply;
        {
            let inner = self.inner.lock().await;
            let draft = AssistantDraft {
                text: reply.text.clone(),
                model: self.current_model(),
                thinking: self.current_thinking(),
                reasoning: finished.reasoning.clone(),
                prompt_tokens: reply.usage.as_ref().map(|usage| usage.prompt_tokens),
                cached_tokens: reply.usage.as_ref().map(|usage| usage.cached_tokens),
            };
            if let Some(session) = inner.session.as_ref()
                && let Err(err) = lock_session(session).append_assistant(draft)
            {
                tracing::warn!(reason = err.client_reason(), "session append failed");
            }
        }
        let prompt_tokens = reply.usage.as_ref().map(|usage| usage.prompt_tokens);
        let cached_tokens = reply.usage.as_ref().map(|usage| usage.cached_tokens);
        let event = assistant_with_usage(
            &reply.text,
            command_id,
            prompt_tokens,
            reply.usage.as_ref().map(|usage| usage.cached_tokens),
        );
        let mut log = self.log.lock().await;
        if log.append_stored(SOURCE_SERVER, event).is_err() {
            tracing::warn!("failed to encode event");
        } else {
            tracing::info!(
                event_seq = log.last_seq(),
                prompt_tokens,
                cached_tokens,
                "turn finished"
            );
        }
    }

    async fn store_error(&self, command_id: &str, reason: &str) {
        tracing::debug!(command_id, "turn failed");
        tracing::warn!(reason, "turn failed");
        let mut log = self.log.lock().await;
        if log
            .append_stored(SOURCE_SERVER, error_event(reason))
            .is_err()
        {
            tracing::warn!("failed to encode event");
        }
    }

    async fn store_tool(&self, piece: &ToolPiece) -> Result<(), &'static str> {
        let inner = self.inner.lock().await;
        let Some(session) = inner.session.as_ref() else {
            return Ok(());
        };
        lock_session(session)
            .append_tool(ToolDraft {
                name: piece.name.clone(),
                phase: phase_name(piece.point).to_string(),
                ok: piece.ok,
                error: piece.error.clone(),
                arguments: piece.arguments.clone(),
            })
            .map_err(|err| err.client_reason())?;
        Ok(())
    }

    async fn store_input(
        &self,
        request: &harn_protocol::v1::InputRequest,
    ) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.append_stored(
            SOURCE_SERVER,
            harn_protocol::input_request_event(request.clone()),
        )
        .map_err(|_| ENCODE_FAILED)?;
        Ok(())
    }

    async fn maybe_compact(&self, cancel: &CancellationToken) -> Result<(), TurnStop> {
        for _ in 0..COMPACT_PASSES {
            let cut = {
                let inner = self.inner.lock().await;
                let Some(session) = inner.session.as_ref() else {
                    return Ok(());
                };
                let session = lock_session(session);
                if !session.over_budget() {
                    return Ok(());
                }
                match session.plan_cut() {
                    Ok(cut) => cut,
                    Err(SessionError::NothingToCompact) => {
                        return Err(TurnStop::Static(CONTEXT_TOO_LARGE));
                    }
                    Err(err) => return Err(TurnStop::Static(err.client_reason())),
                }
            };
            if cancel.is_cancelled() {
                return Err(TurnStop::Static(TURN_CANCELLED));
            }
            let summary = self.summarize(&cut.older_text, "", cancel).await?;
            let inner = self.inner.lock().await;
            let Some(session) = inner.session.as_ref() else {
                return Ok(());
            };
            if let Err(err) = lock_session(session).append_compaction(
                &summary,
                cut.first_kept_id.as_deref(),
                cut.tokens_before,
            ) {
                return Err(TurnStop::Static(err.client_reason()));
            }
        }
        let inner = self.inner.lock().await;
        if inner
            .session
            .as_ref()
            .is_some_and(|session| lock_session(session).over_budget())
        {
            return Err(TurnStop::Static(CONTEXT_TOO_LARGE));
        }
        Ok(())
    }

    async fn summarize(
        &self,
        older: &str,
        instructions: &str,
        cancel: &CancellationToken,
    ) -> Result<String, TurnStop> {
        let mut text = String::from("Summarize the earlier conversation.\n\n");
        if !instructions.is_empty() {
            text.push_str("Focus:\n");
            text.push_str(instructions);
            text.push_str("\n\n");
        }
        text.push_str(older);
        let messages = [TurnMessage {
            role: TurnRole::User,
            text,
        }];
        let prompt = PromptBlocks::cached_only(SUMMARY_SYSTEM);
        let tools = superglue::tools::ToolRegistry::new();
        let lane = Arc::new(PieceLane::new());
        let reply = self
            .completer
            .complete(&prompt, &messages, &tools, cancel.clone(), lane)
            .await;
        match reply {
            Ok(reply) if reply.text.is_empty() => Err(TurnStop::Static(COMPACT_FAILED)),
            Ok(reply) if reply.text.len() > MAX_REPLY_BYTES => {
                Err(TurnStop::Static(REPLY_TOO_LARGE))
            }
            Ok(reply) => Ok(reply.text),
            Err(CompleterError::Cancelled) => Err(TurnStop::Static(TURN_CANCELLED)),
            Err(
                CompleterError::Credentials(message)
                | CompleterError::Failed(message)
                | CompleterError::Plugin(message),
            ) => {
                tracing::warn!(reason = %message, "summary failed");
                Err(TurnStop::Static(COMPACT_FAILED))
            }
        }
    }

    async fn handle_new_session(&self, command: UiCommand) -> CommandOutcome {
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        if let Err(outcome) = self.claim(&command).await {
            return outcome;
        }
        {
            let inner = self.inner.lock().await;
            if let Some(session) = inner.session.as_ref() {
                let mut session = lock_session(session);
                session.start_new();
                apply_slots(
                    &self.model,
                    &self.thinking,
                    &self.boot_model,
                    &self.boot_thinking,
                    Some(&session),
                );
            }
        }
        self.finish_ok(&command.command_id, "new").await
    }

    async fn handle_branch(&self, command: UiCommand) -> CommandOutcome {
        let (entry_id, summarize) = match &command.command {
            Some(v1::ui_command::Command::Branch(branch)) => {
                (branch.entry_id.clone(), branch.summarize)
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&entry_id) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        let cancel = match self.claim(&command).await {
            Ok(cancel) => cancel,
            Err(outcome) => return outcome,
        };
        {
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let summary = if summarize {
                let abandoned = {
                    let result = { lock_session(&session).abandoned_text(&entry_id) };
                    match result {
                        Ok(text) => text,
                        Err(err) => {
                            let reason = err.client_reason();
                            return self.fail_claim(&command.command_id, reason).await;
                        }
                    }
                };
                if abandoned.is_empty() {
                    None
                } else {
                    match self.summarize(&abandoned, "", &cancel).await {
                        Ok(summary) => Some(summary),
                        Err(stop) => {
                            return self
                                .fail_claim(&command.command_id, stop.static_reason())
                                .await;
                        }
                    }
                }
            } else {
                None
            };
            let result = {
                let mut session = lock_session(&session);
                session.branch_to(&entry_id, summary.as_deref())
            };
            if let Err(err) = result {
                let reason = err.client_reason();
                return self.fail_claim(&command.command_id, reason).await;
            }
            let session = lock_session(&session);
            apply_slots(
                &self.model,
                &self.thinking,
                &self.boot_model,
                &self.boot_thinking,
                Some(&session),
            );
        }
        self.finish_ok(&command.command_id, "branch").await
    }

    async fn handle_fork(&self, command: UiCommand) -> CommandOutcome {
        let entry_id = match &command.command {
            Some(v1::ui_command::Command::Fork(fork)) => fork.entry_id.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !entry_id.is_empty() && !valid_token(&entry_id) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        if let Err(outcome) = self.claim(&command).await {
            return outcome;
        }
        {
            let target = if entry_id.is_empty() {
                None
            } else {
                Some(entry_id.as_str())
            };
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let result = {
                let mut session = lock_session(&session);
                session.fork(target)
            };
            if let Err(err) = result {
                let reason = err.client_reason();
                return self.fail_claim(&command.command_id, reason).await;
            }
            let session = lock_session(&session);
            apply_slots(
                &self.model,
                &self.thinking,
                &self.boot_model,
                &self.boot_thinking,
                Some(&session),
            );
        }
        self.finish_ok(&command.command_id, "fork").await
    }

    async fn handle_compact(&self, command: UiCommand) -> CommandOutcome {
        let instructions = match &command.command {
            Some(v1::ui_command::Command::Compact(compact)) => compact.instructions.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if instructions.len() > MAX_PROMPT_BYTES || instructions.as_bytes().contains(&0) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        let cancel = match self.claim(&command).await {
            Ok(cancel) => cancel,
            Err(outcome) => return outcome,
        };
        let cut = {
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let result = { lock_session(&session).plan_cut() };
            match result {
                Ok(cut) => cut,
                Err(SessionError::NothingToCompact) => {
                    return self
                        .fail_claim(&command.command_id, NOTHING_TO_COMPACT)
                        .await;
                }
                Err(err) => {
                    let reason = err.client_reason();
                    return self.fail_claim(&command.command_id, reason).await;
                }
            }
        };
        let summary = match self
            .summarize(&cut.older_text, &instructions, &cancel)
            .await
        {
            Ok(summary) => summary,
            Err(stop) => {
                return self
                    .fail_claim(&command.command_id, stop.static_reason())
                    .await;
            }
        };
        {
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let result = {
                lock_session(&session).append_compaction(
                    &summary,
                    cut.first_kept_id.as_deref(),
                    cut.tokens_before,
                )
            };
            if let Err(err) = result {
                let reason = err.client_reason();
                return self.fail_claim(&command.command_id, reason).await;
            }
        }
        self.finish_ok(&command.command_id, "compact").await
    }

    async fn claim(&self, command: &UiCommand) -> Result<CancellationToken, CommandOutcome> {
        if !valid_command_id(&command.command_id) {
            return Err(CommandOutcome::BadRequest(INVALID_COMMAND_ID));
        }
        if !valid_token(&command.source) {
            return Err(self.reject_stored(&command.command_id, INVALID_FIELD).await);
        }
        let mut inner = self.inner.lock().await;
        let log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return Err(CommandOutcome::Ack(ack));
        }
        if !log.has_ack_room() {
            return Err(CommandOutcome::Ack(
                log.rejection(&command.command_id, "too many commands"),
            ));
        }
        if inner.active.is_some() {
            return Err(CommandOutcome::Ack(
                log.rejection(&command.command_id, TURN_IN_PROGRESS),
            ));
        }
        let cancel = CancellationToken::new();
        inner.active = Some(ActiveTurn {
            command_id: command.command_id.clone(),
            cancel: cancel.clone(),
        });
        Ok(cancel)
    }

    pub(crate) async fn sessions_enabled(&self) -> bool {
        self.inner.lock().await.session.is_some()
    }

    async fn fail_claim(&self, command_id: &str, reason: &'static str) -> CommandOutcome {
        let mut inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.command_id == command_id)
        {
            inner.active = None;
        }
        if let Some(ack) = log.stored_ack(command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(command_id, "too many commands"));
        }
        CommandOutcome::Ack(log.store_rejection(command_id, reason))
    }

    async fn finish_ok(&self, command_id: &str, reason: &str) -> CommandOutcome {
        let mut inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        let session_id = inner
            .session
            .as_ref()
            .map(|session| lock_session(session).id().to_string())
            .unwrap_or_default();
        if log
            .append_stored(SOURCE_SERVER, session_changed_event(&session_id, reason))
            .is_err()
        {
            tracing::warn!("failed to encode event");
        }
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.command_id == command_id)
        {
            inner.active = None;
        }
        let ack = harn_protocol::v1::CommandAck {
            command_id: command_id.to_string(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn clear_active(&self, command_id: &str) {
        self.bus.clear_command().await;
        self.input.end_turn().await;
        let mut inner = self.inner.lock().await;
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.command_id == command_id)
        {
            inner.active = None;
        }
    }
}

fn apply_slots(
    model_slot: &std::sync::Mutex<String>,
    thinking_slot: &std::sync::Mutex<String>,
    boot_model: &str,
    boot_thinking: &str,
    session: Option<&Session>,
) {
    let projection = session
        .map(Session::projection)
        .unwrap_or_else(empty_projection);
    match projection.model {
        Some(model) if crate::config::valid_model(&model) => write_slot(model_slot, &model),
        Some(_) => {}
        None => write_slot(model_slot, boot_model),
    }
    match projection.thinking.as_deref() {
        Some(level) => {
            if let Some(level) = crate::config::valid_thinking(level) {
                write_slot(thinking_slot, &level);
            }
        }
        None => write_slot(thinking_slot, boot_thinking),
    }
}

fn empty_projection() -> Projection {
    Projection {
        messages: Vec::new(),
        system_note: String::new(),
        model: None,
        thinking: None,
    }
}

fn lock_session(session: &SessionHandle) -> std::sync::MutexGuard<'_, Session> {
    match session.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn to_turn(message: ProjectedMessage) -> TurnMessage {
    TurnMessage {
        role: match message.role {
            ProjectedRole::User => TurnRole::User,
            ProjectedRole::Assistant => TurnRole::Assistant,
        },
        text: message.text,
    }
}

fn phase_name(point: ToolPoint) -> &'static str {
    match point {
        ToolPoint::Call => "call",
        ToolPoint::Result => "result",
        ToolPoint::Blocked => "blocked",
    }
}

fn prompt_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_PROMPT_BYTES && !text.as_bytes().contains(&0)
}

#[derive(Default)]
struct DeltaBuf {
    pending: String,
    total: usize,
    too_big: bool,
}

impl DeltaBuf {
    fn push(&mut self, chunk: &str) -> Vec<String> {
        self.total = self.total.saturating_add(chunk.len());
        if self.total > MAX_REPLY_BYTES {
            self.too_big = true;
            return Vec::new();
        }
        self.pending.push_str(chunk);
        let mut out = Vec::new();
        while self.pending.chars().count() >= DELTA_CHARS {
            out.push(take_chars(&mut self.pending, DELTA_CHARS));
        }
        out
    }

    fn flush(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.pending))
        }
    }
}

fn take_chars(buf: &mut String, count: usize) -> String {
    let mut end = buf.len();
    for (seen, (idx, _)) in buf.char_indices().enumerate() {
        if seen == count {
            end = idx;
            break;
        }
    }
    buf.drain(..end).collect()
}

#[cfg(test)]
mod tests;
