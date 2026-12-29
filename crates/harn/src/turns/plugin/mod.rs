//! In-process turn plugins.
//!
//! Add a hook by adding a [`Hook`] variant, then call [`run_hook`] with that
//! variant from the turn. A plugin matches the variants it handles. The default
//! [`TurnPlugin::on`] returns `Ok`.
//!
//! Add a plugin by registering it in [`catalog`]. The config `plugins` list
//! enables ids in that order. The server starts with an empty list.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use tokio_util::sync::CancellationToken;

use crate::plugins::sessions::{Session, StoredImage};
use crate::plugins::user_input::InputBroker;
use crate::prompting::{PromptContext, PromptSlots};
use crate::server::state::AppState;

use super::settings::{
    PluginSettingError, PluginSettingSpec, PluginSettings, ResolvedPluginSettings, resolve_setting,
    validate_specs, validate_value,
};

mod plugin_registry;
mod types;

#[cfg(test)]
pub(crate) use plugin_registry::catalog;
pub use plugin_registry::plugin_report;
pub(crate) use plugin_registry::{
    MAX_PLUGINS, cancel_prompt, catalog_with, notify_interaction, notify_tool, run_hook,
    run_prompt, valid_plugin_id,
};
pub(crate) use types::{Hook, InteractionEvent, PluginError, PluginSpec, TurnPlugin};
pub use types::{PluginReport, PluginStatus};

/// Shared handle for the session owned by the sessions plugin.
pub(crate) type SessionHandle = Arc<std::sync::Mutex<Session>>;

/// Handle to one durable conversation.
pub(crate) type ConversationHandle = SessionHandle;

/// Routes contributed by one enabled plugin.
pub(crate) type PluginRouter = Router<AppState>;

/// Builds a non-sensitive capability resource from untrusted tool arguments.
pub(crate) type ApprovalResourceProjector = Arc<dyn Fn(&serde_json::Value) -> String + Send + Sync>;

/// Builds non-sensitive event arguments from untrusted tool arguments.
pub(crate) type AuditArgumentProjector =
    Arc<dyn Fn(&serde_json::Value) -> serde_json::Value + Send + Sync>;

/// Builds the stored result body from the request and the tool return value.
pub(crate) type AuditResultProjector =
    Arc<dyn Fn(&serde_json::Value, &serde_json::Value) -> serde_json::Value + Send + Sync>;

/// One plugin tool and its SuperGlue error policy.
#[derive(Clone)]
pub(crate) struct PluginTool {
    pub(crate) tool: Arc<dyn superglue::tools::Tool>,
    pub(crate) retry_policy: superglue::tools::ToolRetryPolicy,
    /// Build a bounded, non-sensitive approval resource from untrusted arguments.
    pub(crate) approval_resource: Option<ApprovalResourceProjector>,
    /// Explain the capability in an interactive approval request.
    pub(crate) approval_detail: Option<&'static str>,
    /// Permit the global `skip_approvals` setting to bypass this tool.
    pub(crate) skip_approvals_allowed: bool,
    /// Require an exact configured rule before unattended use.
    pub(crate) exact_unattended_rule: bool,
    /// Select the non-sensitive arguments stored in tool events.
    pub(crate) audit_arguments: Option<AuditArgumentProjector>,
    /// Select the non-sensitive result stored on a finished tool call.
    pub(crate) audit_result: Option<AuditResultProjector>,
    /// Replace the tool output stored in the `result` field of a tool event.
    pub(crate) logged_result: Option<AuditResultProjector>,
}

impl PluginTool {
    pub(crate) fn new(tool: Arc<dyn superglue::tools::Tool>) -> Self {
        Self {
            tool,
            retry_policy: superglue::tools::ToolRetryPolicy::default(),
            approval_resource: None,
            approval_detail: None,
            skip_approvals_allowed: true,
            exact_unattended_rule: false,
            audit_arguments: None,
            audit_result: None,
            logged_result: None,
        }
    }
}

/// Model and cancellation state for one live conversation runtime.
pub(crate) struct RuntimeToolState {
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
    cancel: std::sync::Mutex<Option<CancellationToken>>,
}

impl RuntimeToolState {
    pub(crate) fn new(
        model: Arc<std::sync::Mutex<String>>,
        thinking: Arc<std::sync::Mutex<String>>,
    ) -> Self {
        Self {
            model,
            thinking,
            cancel: std::sync::Mutex::new(None),
        }
    }

    #[cfg_attr(
        not(feature = "charlotte"),
        expect(dead_code, reason = "Charlotte reads the active model")
    )]
    pub(crate) fn model(&self) -> String {
        super::hub::read_slot(&self.model)
    }

    #[cfg_attr(
        not(feature = "charlotte"),
        expect(dead_code, reason = "Charlotte reads the active thinking level")
    )]
    pub(crate) fn thinking(&self) -> String {
        super::hub::read_slot(&self.thinking)
    }

    #[cfg_attr(
        not(feature = "charlotte"),
        expect(dead_code, reason = "Charlotte reads turn cancellation")
    )]
    pub(crate) fn cancellation(&self) -> Option<CancellationToken> {
        match self.cancel.lock() {
            Ok(cancel) => cancel.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub(crate) fn begin(&self, cancel: CancellationToken) {
        match self.cancel.lock() {
            Ok(mut active) => *active = Some(cancel),
            Err(poisoned) => *poisoned.into_inner() = Some(cancel),
        }
    }

    pub(crate) fn end(&self) {
        match self.cancel.lock() {
            Ok(mut active) => *active = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }
}

/// What one plugin contributes to a runtime.
pub(crate) enum StartedRuntime {
    /// Keep the server instance.
    Keep,
    /// Use this instance instead.
    Replace(Arc<dyn TurnPlugin>),
    /// Leave this plugin out of the runtime.
    Skip,
}

/// Inputs for asynchronous per-conversation plugin construction.
pub(crate) struct RuntimePluginContext {
    pub(crate) parent_id: String,
    /// True only for a primary conversation runtime, not the server compatibility runtime.
    pub(crate) primary_conversation: bool,
    #[cfg_attr(
        not(feature = "charlotte"),
        expect(dead_code, reason = "Charlotte uses the active tool state")
    )]
    pub(crate) tool_state: Arc<RuntimeToolState>,
    pub(crate) client: Arc<super::ClientSession>,
    pub(crate) workspace: PathBuf,
    pub(crate) host_bins: harn_sandbox::HostBins,
    pub(crate) shell_host: bool,
    pub(crate) input: Arc<InputBroker>,
    /// The conversation runtime owns the session handle. The sessions plugin stays out.
    pub(crate) owns_session: bool,
}

/// Server-owned inputs used while constructing built-in plugins.
pub(crate) struct PluginContext {
    pub(crate) workspace: String,
    pub(crate) session_root: PathBuf,
    pub(crate) input: Arc<InputBroker>,
    pub(crate) agents: Arc<crate::plugins::agents::AgentCoordinator>,
    pub(crate) dispatcher: Arc<crate::plugins::dispatcher::DispatcherCoordinator>,
    #[cfg(feature = "keel")]
    pub(crate) keel: Arc<crate::plugins::keel::KeelPlugin>,
    #[cfg(feature = "charlotte")]
    pub(crate) charlotte: Arc<crate::plugins::charlotte::Charlotte>,
    #[cfg(feature = "porque")]
    pub(crate) porque: Option<Arc<porque::AppState>>,
    pub(crate) host_bins: harn_sandbox::HostBins,
    pub(crate) shell_host: bool,
    /// User Lua directory. `None` when the process has no config home.
    pub(crate) lua_dir: Option<PathBuf>,
    /// Opted-in Lua package directories. Empty when none are configured.
    pub(crate) lua_packages: Vec<PathBuf>,
    /// Shared Lua permission rules. Reloads replace the value inside the lock.
    pub(crate) lua_permissions: Arc<std::sync::RwLock<harn_lua::Permissions>>,
    /// Shared Lua role, prompt, and check values. Reloads replace the value.
    pub(crate) lua_policy: Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
}

/// Build the plugin list for one runtime.
///
/// [`StartedRuntime::Skip`] leaves that plugin out. [`StartedRuntime::Keep`] uses the server instance.
pub(crate) async fn start_plugins_for_runtime(
    plugins: &[Arc<dyn TurnPlugin>],
    context: &RuntimePluginContext,
) -> Result<Vec<Arc<dyn TurnPlugin>>, TurnError> {
    let mut runtime_plugins: Vec<Arc<dyn TurnPlugin>> = Vec::with_capacity(plugins.len());
    for plugin in plugins {
        let runtime = match plugin.start_runtime(context).await {
            Ok(StartedRuntime::Replace(runtime)) => runtime,
            Ok(StartedRuntime::Keep) => Arc::clone(plugin),
            Ok(StartedRuntime::Skip) => continue,
            Err(error) => {
                for runtime in runtime_plugins {
                    runtime.shutdown().await;
                }
                return Err(error);
            }
        };
        runtime_plugins.push(runtime);
    }
    Ok(runtime_plugins)
}

impl PluginContext {
    pub(crate) fn from_environment() -> Self {
        let session_root = crate::plugins::sessions::session_root();
        let agents = crate::plugins::agents::AgentCoordinator::new(session_root.clone());
        let lua_policy = agents.policy_slot();
        Self {
            workspace: crate::prompting::workspace_root()
                .to_string_lossy()
                .into_owned(),
            session_root: session_root.clone(),
            input: Arc::new(InputBroker::new()),
            agents,
            dispatcher: crate::plugins::dispatcher::DispatcherCoordinator::new(
                session_root.clone(),
            ),
            #[cfg(feature = "keel")]
            keel: Arc::new(crate::plugins::keel::KeelPlugin::idle()),
            #[cfg(feature = "charlotte")]
            charlotte: Arc::new(crate::plugins::charlotte::Charlotte::metadata()),
            #[cfg(feature = "porque")]
            porque: None,
            host_bins: harn_sandbox::HostBins::docker(),
            shell_host: false,
            lua_dir: None,
            lua_packages: Vec::new(),
            lua_permissions: Arc::new(std::sync::RwLock::new(harn_lua::Permissions::default())),
            lua_policy,
        }
    }
}

/// One chat message the model will see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnMessage {
    /// `user` or `assistant`.
    pub(crate) role: TurnRole,
    /// Message text.
    pub(crate) text: String,
    /// Images attached to this message.
    pub(crate) images: Vec<StoredImage>,
}

/// Role stored in the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnRole {
    /// Text from the caller.
    User,
    /// Text from the model.
    Assistant,
}

/// Mutable view of the next model call.
#[derive(Clone)]
pub(crate) struct TurnPrep {
    /// Prior transcript plus the new user message. A plugin may edit this list.
    pub(crate) messages: Vec<TurnMessage>,
}

/// Finished reply. A plugin may append to the assistant text.
pub(crate) struct TurnDone {
    /// User text for this turn.
    pub(crate) user_text: String,
    /// Assistant text. A plugin may append a notice.
    pub(crate) assistant_text: String,
}

/// Failure from a plugin. `message` is safe to store on the event bus.
pub(crate) struct TurnError {
    /// Static client-facing reason.
    pub(crate) message: &'static str,
}

/// One tool call a plugin may accept or reject.
pub(crate) struct ToolRequest<'a> {
    /// Tool name. Tracing records this name. The tool event also stores the arguments.
    pub(crate) name: &'a str,
    /// Arguments the model sent. Do not log this value.
    pub(crate) arguments: &'a serde_json::Value,
}

/// Where a tool call is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolPoint {
    /// The call is about to run.
    Call,
    /// The call finished.
    Result,
    /// A plugin rejected the call.
    Blocked,
}

/// Read-only notice of one tool call.
pub(crate) struct ToolNotice<'a> {
    /// Active turn. Empty when the call has no turn.
    pub(crate) command_id: &'a str,
    /// Tool name.
    pub(crate) name: &'a str,
    /// Call, result, or blocked.
    pub(crate) point: ToolPoint,
    /// `true` when `point` is a successful result.
    pub(crate) ok: bool,
    /// Short reason when the call is blocked or the result is not ok.
    pub(crate) error: &'a str,
    /// Arguments the model passed.
    pub(crate) arguments: &'a serde_json::Value,
    /// Tool result body. Empty until the call finishes.
    pub(crate) result: Option<&'a serde_json::Value>,
}

/// A child agent result that is about to enter the parent prompt.
pub(crate) struct ChildReturnNotice<'a> {
    /// Parent conversation id.
    pub(crate) parent_id: &'a str,
    /// Untrusted child text.
    pub(crate) child_text: &'a str,
    /// Child conversation ids whose results are entering the parent.
    pub(crate) child_ids: Vec<String>,
}

/// Known plugins. [`catalog`] is the list the server can enable.
pub(crate) struct PluginRegistry {
    plugins: Vec<Arc<dyn TurnPlugin>>,
}

#[cfg(test)]
mod tests;
