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

mod session_publish;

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
