use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use harn_protocol::v1::{self, UiCommand};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::agent::AgentSpec;
use super::completion::{Completer, ModelReply};
use super::control::{RunState, TurnDriver, VerifierRegistry, WorkflowRegistry, drivers_for};
use super::gate::ToolBus;
use super::limits::{COMPACT_FAILED, ContextWindows};
use super::plugin::{RuntimeToolState, SessionHandle, TurnPlugin};
use super::session::{apply_slots, commit_session, lock_session};
use crate::plugins::sessions::StoredImage;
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

pub(crate) struct ActiveTurn {
    pub(crate) command_id: String,
    pub(crate) cancel: CancellationToken,
}

pub(crate) struct TurnInner {
    pub(crate) session: Option<SessionHandle>,
    pub(crate) active: Option<ActiveTurn>,
    pub(crate) plugins: Vec<Arc<dyn TurnPlugin>>,
    pub(crate) pending: VecDeque<PendingJob>,
}

pub(crate) struct Finished {
    pub(crate) reply: ModelReply,
    pub(crate) reasoning: String,
}

pub(crate) enum TurnStop {
    Static(&'static str),
    Detail(String),
}

impl TurnStop {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Static(text) => text,
            Self::Detail(text) => text,
        }
    }

    pub(crate) fn static_reason(&self) -> &'static str {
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

pub(crate) struct Job {
    pub(crate) command_id: String,
    pub(crate) prompt: String,
    pub(crate) images: Vec<StoredImage>,
    pub(crate) unattended: bool,
    pub(crate) cancel: CancellationToken,
}

pub(crate) struct PendingJob {
    pub(crate) command_id: String,
    pub(crate) prompt: String,
    pub(crate) images: Vec<StoredImage>,
    pub(crate) unattended: bool,
    pub(crate) mode: v1::PromptMode,
    pub(crate) target_command_id: String,
}

/// Transcript, plugin list, and the single active turn.
pub(crate) struct TurnHub {
    pub(crate) log: Arc<Mutex<EventLog>>,
    pub(crate) inner: Mutex<TurnInner>,
    pub(crate) completer: Arc<dyn Completer>,
    pub(crate) tools: superglue::tools::ToolRegistry,
    pub(crate) unattended_tools: superglue::tools::ToolRegistry,
    pub(crate) bus: Arc<ToolBus>,
    pub(crate) input: Arc<InputBroker>,
    pub(crate) client: Arc<super::ClientBroker>,
    /// `trusted` session mode. Shared with both approval gates.
    pub(crate) trusted: Arc<AtomicBool>,
    pub(crate) tool_state: Arc<RuntimeToolState>,
    pub(crate) steering: Arc<Mutex<VecDeque<super::plugin::TurnMessage>>>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    pub(crate) model: Arc<std::sync::Mutex<String>>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    pub(crate) thinking: Arc<std::sync::Mutex<String>>,
    /// Model from config. A new session restores this when the path has no model.
    pub(crate) boot_model: String,
    /// Thinking level from config. A new session restores this when the path has none.
    pub(crate) boot_thinking: String,
    /// Session id for this runtime. Empty on the legacy hub.
    pub(crate) conversation_id: std::sync::Mutex<String>,
    pub(crate) max_tool_rounds: u32,
    /// Workflows registered for this runtime, including built-in `chat`.
    pub(crate) workflows: WorkflowRegistry,
    /// Verifiers available to the control machine.
    pub(crate) verifiers: VerifierRegistry,
    /// In-flight control sidecar. Cleared when a run finishes.
    pub(crate) run_state: Mutex<Option<RunState>>,
    /// Mirrors [`super::ApprovalPolicy::skips_approvals`] for plan RiskGate.
    pub(crate) skip_approvals: bool,
    /// Published context windows from the model catalog.
    pub(crate) context_windows: ContextWindows,
    /// `orchestrate` on the primary runtime. Children stay `single`.
    pub(crate) coordination: crate::config::CoordinationMode,
    /// Child-agent coordinator. Empty on a hub that cannot spawn.
    pub(crate) agents: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
    /// Agent this runtime is running.
    pub(crate) agent: &'static AgentSpec,
    /// ACP client instructions. Empty when the client sent none.
    pub(crate) client_prompt: String,
    /// Drivers this agent may run.
    pub(crate) drivers: Vec<Arc<dyn TurnDriver>>,
    closed: AtomicBool,
}

/// Live model name and thinking level. The completer reads the same mutexes.
pub(crate) struct ModelSlots {
    pub(crate) model: Arc<std::sync::Mutex<String>>,
    pub(crate) thinking: Arc<std::sync::Mutex<String>>,
}

/// Components that make up one isolated conversation runtime.
pub(crate) struct TurnHubConfig {
    pub(crate) log: Arc<Mutex<EventLog>>,
    pub(crate) completer: Arc<dyn Completer>,
    pub(crate) plugins: Vec<Arc<dyn TurnPlugin>>,
    pub(crate) tools: superglue::tools::ToolRegistry,
    pub(crate) unattended_tools: superglue::tools::ToolRegistry,
    pub(crate) bus: Arc<ToolBus>,
    pub(crate) input: Arc<InputBroker>,
    pub(crate) client: Arc<super::ClientBroker>,
    pub(crate) trusted: Arc<AtomicBool>,
    pub(crate) tool_state: Arc<RuntimeToolState>,
    pub(crate) pending: Vec<PendingJob>,
    pub(crate) slots: ModelSlots,
    pub(crate) session: Option<SessionHandle>,
    /// Session id for this runtime. Empty on the legacy hub.
    pub(crate) conversation_id: String,
    pub(crate) max_tool_rounds: u32,
    pub(crate) workflows: WorkflowRegistry,
    pub(crate) skip_approvals: bool,
    pub(crate) context_windows: ContextWindows,
    pub(crate) coordination: crate::config::CoordinationMode,
    pub(crate) agents: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
    pub(crate) agent: &'static AgentSpec,
    pub(crate) client_prompt: String,
    /// When false, an empty session stays empty. The server hub uses this so it
    /// does not lock the conversation the manager already owns.
    pub(crate) bind_plugin_session: bool,
}

fn coding_verifiers(
    agents: Option<&Arc<crate::plugins::agents::AgentCoordinator>>,
) -> VerifierRegistry {
    let policy = agents
        .map(|agents| agents.policy_slot())
        .unwrap_or_else(|| Arc::new(std::sync::RwLock::new(harn_lua::PolicySpec::default())));
    let mut verifiers = VerifierRegistry::with_builtins();
    crate::plugins::coding::register_verifiers(&mut verifiers, policy);
    verifiers
}

impl TurnHub {
    /// Create a hub with an explicit conversation handle.
    pub(crate) fn new_with_session(config: TurnHubConfig) -> Self {
        let TurnHubConfig {
            log,
            completer,
            plugins,
            tools,
            unattended_tools,
            bus,
            input,
            client,
            trusted,
            tool_state,
            pending,
            slots,
            session: explicit_session,
            conversation_id,
            max_tool_rounds,
            workflows,
            skip_approvals,
            context_windows,
            coordination,
            agents,
            agent,
            client_prompt,
            bind_plugin_session,
        } = config;
        let model = slots.model;
        let thinking = slots.thinking;
        let boot_model = read_slot(&model);
        let boot_thinking = read_slot(&thinking);
        let session = if bind_plugin_session {
            explicit_session.or_else(|| plugins.iter().find_map(|plugin| plugin.session()))
        } else {
            explicit_session
        };
        if let Some(session) = session.as_ref()
            && let Ok(session) = lock_session(session)
        {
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
                pending: pending.into_iter().collect(),
            }),
            completer,
            tools,
            unattended_tools,
            bus,
            input,
            client,
            trusted,
            tool_state,
            steering: Arc::new(Mutex::new(VecDeque::new())),
            model,
            thinking,
            boot_model,
            boot_thinking,
            conversation_id: std::sync::Mutex::new(conversation_id),
            max_tool_rounds,
            workflows,
            verifiers: coding_verifiers(agents.as_ref()),
            run_state: Mutex::new(None),
            skip_approvals,
            context_windows,
            coordination,
            agents,
            agent,
            client_prompt,
            drivers: drivers_for(agent.drivers),
            closed: AtomicBool::new(false),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Session id for this runtime.
    pub(crate) fn conversation_id(&self) -> String {
        match self.conversation_id.lock() {
            Ok(id) => id.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// True when no turn is active.
    pub(crate) async fn is_idle(&self) -> bool {
        self.inner.lock().await.active.is_none()
    }

    /// Directory this conversation was opened in.
    pub(crate) async fn workspace_path(&self) -> Option<std::path::PathBuf> {
        let inner = self.inner.lock().await;
        let session = inner.session.as_ref()?;
        let session = lock_session(session).ok()?;
        let cwd = session.cwd();
        if cwd.is_empty() {
            return None;
        }
        Some(std::path::PathBuf::from(cwd))
    }

    /// Cancel the active turn and close every runtime plugin.
    pub(crate) async fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let plugins = {
            let mut inner = self.inner.lock().await;
            if let Some(active) = &inner.active {
                active.cancel.cancel();
            }
            inner.pending.clear();
            inner.active = None;
            std::mem::take(&mut inner.plugins)
        };
        self.run_state.lock().await.take();
        self.tool_state.end();
        for plugin in plugins {
            plugin.shutdown().await;
        }
    }

    /// Notify runtime plugins that the client selected another conversation.
    pub(crate) async fn focus_lost(&self) {
        let plugins = self.inner.lock().await.plugins.clone();
        for plugin in plugins {
            plugin.focus_lost().await;
        }
    }

    /// Subscribe to this conversation's event log.
    pub(crate) async fn subscribe(&self, after: u64) -> crate::server::log::Subscription {
        self.log.lock().await.subscribe(after)
    }

    pub(crate) async fn publish_tool(&self, event: v1::ToolEvent) {
        let mut log = self.log.lock().await;
        let _ = log.append_stored(
            crate::server::log::SOURCE_SERVER,
            v1::AgentEvent {
                event: Some(v1::agent_event::Event::Tool(event)),
            },
        );
    }

    pub(crate) async fn publish_sub_agent_update(&self, summary: v1::SubAgentSummary) {
        let mut log = self.log.lock().await;
        let _ = log.append_stored(
            crate::server::log::SOURCE_SERVER,
            harn_protocol::sub_agent_update_event(summary),
        );
    }

    pub(crate) async fn publish_input_request(&self, request: v1::InputRequest) {
        let mut log = self.log.lock().await;
        let _ = log.append_stored(
            crate::server::log::SOURCE_SERVER,
            harn_protocol::input_request_event(request),
        );
    }

    pub(crate) async fn answer_input(
        &self,
        request_id: &str,
        answer: Option<v1::answer_input::Answer>,
    ) -> Result<(), &'static str> {
        let (_, command_id, _) = self.runtime_metadata().await;
        if command_id.is_empty() {
            return Err("child turn is not waiting for input");
        }
        self.input
            .answer(&command_id, request_id, answer)
            .await
            .map_err(|error| error.message())
    }

    /// Apply a non-turn command to this conversation's event log.
    pub(crate) async fn apply_event_command(
        &self,
        command: harn_protocol::v1::UiCommand,
    ) -> crate::server::log::CommandOutcome {
        self.log.lock().await.apply(command)
    }

    /// Read this conversation's snapshot.
    pub(crate) async fn snapshot(&self) -> Option<harn_protocol::v1::SessionSnapshot> {
        let inner = self.inner.lock().await;
        inner
            .session
            .as_ref()
            .and_then(|session| lock_session(session).ok().map(|guard| guard.snapshot()))
    }

    pub(crate) async fn runtime_metadata(&self) -> (v1::ConversationTurnState, String, u64) {
        let (state, command_id) = {
            let inner = self.inner.lock().await;
            match inner.active.as_ref() {
                None => (v1::ConversationTurnState::Idle, String::new()),
                Some(active) if active.cancel.is_cancelled() => (
                    v1::ConversationTurnState::Cancelling,
                    active.command_id.clone(),
                ),
                Some(active) => (
                    v1::ConversationTurnState::Running,
                    active.command_id.clone(),
                ),
            }
        };
        let state = if state == v1::ConversationTurnState::Running && self.input.is_waiting().await
        {
            v1::ConversationTurnState::WaitingForInput
        } else {
            state
        };
        let last_event_seq = self.log.lock().await.last_seq();
        (state, command_id, last_event_seq)
    }

    pub(crate) async fn pending_prompts(&self) -> Vec<v1::PendingPrompt> {
        let inner = self.inner.lock().await;
        inner
            .pending
            .iter()
            .enumerate()
            .map(|(index, pending)| v1::PendingPrompt {
                command_id: pending.command_id.clone(),
                mode: pending.mode as i32,
                target_command_id: pending.target_command_id.clone(),
                preview: pending.prompt.chars().take(256).collect(),
                position: u32::try_from(index).unwrap_or(u32::MAX),
            })
            .collect()
    }

    /// Copy this runtime's conversation into a new durable conversation.
    pub(crate) async fn fork_copy(
        &self,
        entry_id: Option<&str>,
    ) -> Result<SessionHandle, &'static str> {
        let inner = self.inner.lock().await;
        let Some(session) = inner.session.as_ref() else {
            return Err("sessions plugin is disabled");
        };
        let copy = lock_session(session)
            .and_then(|guard| guard.fork_copy(entry_id))
            .map_err(|err| err.client_reason())?;
        drop(inner);
        let handle = Arc::new(std::sync::Mutex::new(copy));
        commit_session(&handle)
            .await
            .map_err(|err| err.client_reason())?;
        Ok(handle)
    }

    /// Model name used for the next completion.
    pub(crate) fn current_model(&self) -> String {
        read_slot(&self.model)
    }

    /// Thinking level used for the next completion.
    ///
    /// A stored level the active model rejects is replaced with one it accepts.
    pub(crate) fn current_thinking(&self) -> String {
        let raw = read_slot(&self.thinking);
        let snapped = crate::server::catalog::accepted_thinking(&self.current_model(), &raw);
        if snapped != raw {
            write_slot(&self.thinking, &snapped);
        }
        snapped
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
            .and_then(|session| {
                lock_session(session)
                    .ok()
                    .map(|guard| guard.projection().messages.len())
            })
            .unwrap_or(0)
    }

    /// Active session id and leaf id. The leaf is empty when there are no entries.
    pub(crate) async fn session_ids(&self) -> (String, String) {
        let inner = self.inner.lock().await;
        let Some(session) = inner.session.as_ref() else {
            return (String::new(), String::new());
        };
        let Ok(session) = lock_session(session) else {
            return (String::new(), String::new());
        };
        (
            session.id().to_string(),
            session.leaf_id().unwrap_or("").to_string(),
        )
    }

    /// Dispatch submit and cancel. Other commands stay on [`EventLog::apply`].
    pub(crate) async fn handle(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        match &command.command {
            Some(v1::ui_command::Command::Submit(_)) => self.handle_submit(command).await,
            Some(v1::ui_command::Command::InvokeSkill(_)) => {
                self.handle_invoke_skill(command).await
            }
            Some(v1::ui_command::Command::QueuePrompt(_)) => {
                self.handle_queue_prompt(command).await
            }
            Some(v1::ui_command::Command::SteerPrompt(_)) => {
                self.handle_steer_prompt(command).await
            }
            Some(v1::ui_command::Command::CancelPending(_)) => {
                self.handle_cancel_pending(command).await
            }
            Some(v1::ui_command::Command::Cancel(_)) => self.handle_cancel(command).await,
            Some(v1::ui_command::Command::AnswerInput(_)) => self.handle_answer(command).await,
            Some(v1::ui_command::Command::SetSessionMode(_)) => self.handle_set_mode(command).await,
            Some(v1::ui_command::Command::ClientResponse(_)) => {
                self.handle_client_response(command).await
            }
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
