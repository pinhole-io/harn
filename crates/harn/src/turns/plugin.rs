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

/// A user interaction the runtime observed. Resource strings are capability labels.
///
/// Shell command text is replaced with `command://redacted` before this value is built.
#[derive(Clone, Debug)]
pub(crate) enum InteractionEvent {
    ToolApproval {
        tool: String,
        resources: Vec<String>,
        decision: crate::plugins::user_input::ApprovalDecision,
        scope: crate::plugins::user_input::ApprovalScope,
    },
    PlanStepApproval {
        step_id: String,
        risk: String,
        decision: crate::plugins::user_input::ApprovalDecision,
    },
    TurnCancelled {
        stage: String,
    },
    QuestionUnanswered {
        kind: String,
    },
}

/// One point where the turn calls plugins.
///
/// Add a variant here, then pass it to [`run_hook`] from the turn.
pub(crate) enum Hook<'a> {
    /// Edit the next model call.
    BeforeModel(&'a mut TurnPrep),
    /// Read the finished reply. A plugin may append a notice.
    ///
    /// History commits only after every plugin returns `Ok`.
    AfterModel(&'a mut TurnDone),
    /// Accept or reject one tool call. The default allows the call.
    BeforeTool(&'a ToolRequest<'a>),
    /// Read one tool call, result, or block. The default ignores it.
    Tool(&'a ToolNotice<'a>),
    /// Accept or reject a child result before it enters the parent prompt.
    BeforeSubagentReturn(&'a ChildReturnNotice<'a>),
    /// Read one user interaction. The default ignores it.
    Interaction(&'a InteractionEvent),
}

/// Metadata the host reads. A plugin keeps its tools and startup on the trait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PluginSpec {
    /// Stable name used in the config list and in logs.
    pub(crate) id: &'static str,
    /// One sentence for the settings list and `harn plugins`.
    pub(crate) description: &'static str,
    /// Typed, non-sensitive settings. Empty when the plugin has none.
    pub(crate) settings: &'static [PluginSettingSpec],
}

impl PluginSpec {
    /// A plugin with no settings.
    pub(crate) const fn new(id: &'static str, description: &'static str) -> Self {
        Self {
            id,
            description,
            settings: &[],
        }
    }

    /// A test double that only needs an id.
    #[cfg(test)]
    pub(crate) const fn named(id: &'static str) -> Self {
        Self::new(id, "")
    }

    /// Attach the plugin's settings slice.
    pub(crate) const fn with_settings(mut self, settings: &'static [PluginSettingSpec]) -> Self {
        self.settings = settings;
        self
    }
}

/// Hook set the base loop calls around one model request.
pub(crate) trait TurnPlugin: Send + Sync {
    /// Identity, description, and settings.
    fn spec(&self) -> PluginSpec;

    /// Stable name used in the config list and in logs.
    fn id(&self) -> &'static str {
        self.spec().id
    }

    /// One sentence for the settings list and `harn plugins`.
    fn description(&self) -> &'static str {
        self.spec().description
    }

    /// Typed, non-sensitive settings this plugin exposes through `/config`.
    fn settings(&self) -> &'static [PluginSettingSpec] {
        self.spec().settings
    }

    /// Tools this plugin adds. The default adds none.
    ///
    /// Boot wraps each tool so [`Hook::BeforeTool`] runs before the tool.
    fn tools(&self) -> Vec<std::sync::Arc<dyn superglue::tools::Tool>> {
        Vec::new()
    }

    /// Tools paired with their model-loop error policies.
    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.tools().into_iter().map(PluginTool::new).collect()
    }

    /// Control workflows this plugin adds. The default adds none.
    ///
    /// Ids are `plugin_id/name`. The built-in `chat` workflow is reserved.
    fn workflows(&self) -> Vec<crate::turns::WorkflowSpec> {
        Vec::new()
    }

    /// Return the session owned by this plugin, if it provides one.
    fn session(&self) -> Option<SessionHandle> {
        None
    }

    /// Build runtime-local state for a conversation when the plugin needs it.
    fn for_runtime(&self, _parent_id: &str) -> Option<Arc<dyn TurnPlugin>> {
        None
    }

    /// Build asynchronous runtime-local state.
    #[allow(clippy::type_complexity)]
    fn start_runtime<'a>(
        &'a self,
        context: &'a RuntimePluginContext,
    ) -> Pin<Box<dyn Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(match self.for_runtime(&context.parent_id) {
                Some(plugin) => StartedRuntime::Replace(plugin),
                None => StartedRuntime::Keep,
            })
        })
    }

    /// Release resources that only belong to the focused conversation.
    fn focus_lost(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }

    /// Release resources owned by this plugin instance.
    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }

    /// Add HTTP routes owned by this plugin.
    fn routes(&self) -> PluginRouter {
        Router::new()
    }

    /// Start slow prompt work before the model call.
    ///
    /// The default does nothing. A plugin that overrides this stores the task
    /// and finishes it in [`TurnPlugin::contribute_prompt`].
    fn prime_prompt(&self, _user_text: &str) {}

    /// Abort prompt work that [`TurnPlugin::prime_prompt`] started.
    fn cancel_prompt(&self) {}

    /// Add content to the ordered prompt slots.
    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        _slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    /// Append a correction when the reply claims a result the plugin can disprove.
    fn correct_reply<'a>(
        &'a self,
        _text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async { None })
    }

    /// Handle `hook`. The default ignores every hook.
    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        if let Hook::BeforeTool(request) = &hook {
            // A later plugin reads these fields. Keep them live on the default path.
            let _ = (request.name, request.arguments);
        }
        Box::pin(async { Ok(()) })
    }
}

/// Most plugins the process will load.
pub(crate) const MAX_PLUGINS: usize = 32;

const INVALID_PLUGIN: &str = "invalid plugin";
const DUPLICATE_PLUGIN: &str = "duplicate plugin";
const UNKNOWN_PLUGIN: &str = "unknown plugin";
const TOO_MANY_PLUGINS: &str = "too many plugins";
const INVALID_PLUGIN_SETTINGS: &str = "invalid plugin settings";

/// Failure while registering or enabling a plugin. `message` is static.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PluginError {
    /// Static reason.
    pub(crate) message: &'static str,
}

impl PluginError {
    pub(crate) const fn duplicate() -> Self {
        Self {
            message: DUPLICATE_PLUGIN,
        }
    }
}

/// Known plugins. [`catalog`] is the list the server can enable.
pub(crate) struct PluginRegistry {
    plugins: Vec<Arc<dyn TurnPlugin>>,
}

/// One built-in plugin and whether the config list names it.
pub struct PluginStatus {
    /// Plugin id.
    pub id: &'static str,
    /// `true` when `enabled` contains this id.
    pub enabled: bool,
    /// One sentence. Empty when the plugin does not provide one.
    pub description: &'static str,
}

/// Catalog rows plus config ids that are not in the catalog.
pub struct PluginReport {
    /// Built-in plugins in catalog order.
    pub known: Vec<PluginStatus>,
    /// Config ids that the built-in catalog does not contain.
    pub unknown: Vec<String>,
}

impl PluginRegistry {
    pub(crate) fn new() -> Self {
        Self {
            plugins: Vec::new(),
        }
    }

    /// Append `plugin`. A duplicate or invalid id is rejected.
    pub(crate) fn register(&mut self, plugin: Arc<dyn TurnPlugin>) -> Result<(), PluginError> {
        if self.plugins.len() >= MAX_PLUGINS {
            return Err(PluginError {
                message: TOO_MANY_PLUGINS,
            });
        }
        let id = plugin.id();
        if !valid_plugin_id(id) {
            return Err(PluginError {
                message: INVALID_PLUGIN,
            });
        }
        if self.plugins.iter().any(|item| item.id() == id) {
            return Err(PluginError {
                message: DUPLICATE_PLUGIN,
            });
        }
        if validate_specs(plugin.settings()).is_err() {
            return Err(PluginError {
                message: INVALID_PLUGIN_SETTINGS,
            });
        }
        self.plugins.push(plugin);
        Ok(())
    }

    /// Registered plugins in catalog order.
    pub(crate) fn plugins(&self) -> &[Arc<dyn TurnPlugin>] {
        &self.plugins
    }

    /// Ids in registration order.
    pub(crate) fn ids(&self) -> Vec<&'static str> {
        self.plugins.iter().map(|plugin| plugin.id()).collect()
    }

    /// Plugins named by `ids`, in that order.
    ///
    /// When `charlotte` is enabled, the Harn `fetch` plugin is skipped so Charlotte
    /// owns the agent-facing `fetch` tool.
    pub(crate) fn enable(&self, ids: &[String]) -> Result<Vec<Arc<dyn TurnPlugin>>, PluginError> {
        if ids.len() > MAX_PLUGINS {
            return Err(PluginError {
                message: TOO_MANY_PLUGINS,
            });
        }
        let charlotte_owns_fetch = ids.iter().any(|id| id == "charlotte");
        let mut selected = Vec::with_capacity(ids.len());
        for id in ids {
            if charlotte_owns_fetch && id == crate::plugins::fetch::ID {
                continue;
            }
            if !valid_plugin_id(id) {
                return Err(PluginError {
                    message: INVALID_PLUGIN,
                });
            }
            if selected
                .iter()
                .any(|plugin: &Arc<dyn TurnPlugin>| plugin.id() == id)
            {
                return Err(PluginError {
                    message: DUPLICATE_PLUGIN,
                });
            }
            let Some(plugin) = self.plugins.iter().find(|plugin| plugin.id() == id) else {
                return Err(PluginError {
                    message: UNKNOWN_PLUGIN,
                });
            };
            selected.push(Arc::clone(plugin));
        }
        Ok(selected)
    }

    /// Validate file values and resolve defaults, file values, and environment overrides.
    pub(crate) fn resolve_settings(
        &self,
        file: &PluginSettings,
    ) -> Result<ResolvedPluginSettings, PluginSettingError> {
        for (plugin_id, values) in file {
            let Some(plugin) = self.plugins.iter().find(|plugin| plugin.id() == plugin_id) else {
                // The file can name a plugin this binary did not compile.
                tracing::warn!(plugin = plugin_id.as_str(), "plugin settings skipped");
                continue;
            };
            for (key, value) in values {
                let Some(spec) = plugin.settings().iter().find(|spec| spec.key == key) else {
                    return Err(PluginSettingError {
                        message: "unknown plugin setting",
                    });
                };
                validate_value(spec, value)?;
            }
        }

        let mut resolved = ResolvedPluginSettings::new();
        for plugin in &self.plugins {
            let file_values = file.get(plugin.id());
            let mut values = std::collections::BTreeMap::new();
            for spec in plugin.settings() {
                values.insert(
                    spec.key.to_string(),
                    resolve_setting(
                        spec,
                        file_values.and_then(|settings| settings.get(spec.key)),
                    )?,
                );
            }
            resolved.insert(plugin.id().to_string(), values);
        }
        Ok(resolved)
    }

    /// Find one registered setting and validate an updated file value.
    pub(crate) fn validate_setting(
        &self,
        plugin_id: &str,
        key: &str,
        value: &super::settings::PluginSettingValue,
    ) -> Result<(), PluginSettingError> {
        let plugin = self
            .plugins
            .iter()
            .find(|plugin| plugin.id() == plugin_id)
            .ok_or(PluginSettingError {
                message: "unknown plugin settings",
            })?;
        let spec = plugin
            .settings()
            .iter()
            .find(|spec| spec.key == key)
            .ok_or(PluginSettingError {
                message: "unknown plugin setting",
            })?;
        validate_value(spec, value)
    }
}

/// Built-in plugins. Push a plugin onto [`builtins`] so config and `harn plugins` can see it.
pub(crate) fn catalog() -> Result<PluginRegistry, PluginError> {
    catalog_with(&PluginContext::from_environment())
}

/// Build the built-in catalog with explicit server context.
pub(crate) fn catalog_with(context: &PluginContext) -> Result<PluginRegistry, PluginError> {
    let mut registry = PluginRegistry::new();
    for plugin in builtins(context) {
        registry.register(plugin)?;
    }
    Ok(registry)
}

fn builtins(context: &PluginContext) -> Vec<Arc<dyn TurnPlugin>> {
    let mut plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(
            crate::plugins::tools_core::ToolsCore::from_env()
                .with_configured_bins(context.host_bins.clone())
                .with_shell_host(context.shell_host),
        ),
        Arc::new(crate::plugins::fetch::Fetch::new()),
        Arc::new(crate::plugins::plan::Plans::new(
            crate::prompting::harn_home()
                .join("plans")
                .join("registry.json"),
        )),
        Arc::new(crate::plugins::skills::Skills::new()),
        Arc::new(crate::plugins::sessions::Sessions::new(
            context.session_root.clone(),
            context.workspace.clone(),
        )),
    ];
    #[cfg(feature = "porque")]
    plugins.push(Arc::new(crate::plugins::porque::Porque::new(
        context.porque.clone(),
    )));
    #[cfg(feature = "ideas")]
    plugins.push(Arc::new(crate::plugins::ideas::IdeasPlugin::new(
        context.porque.clone(),
    )));
    #[cfg(feature = "charlotte")]
    plugins.push(Arc::clone(&context.charlotte) as Arc<dyn TurnPlugin>);
    #[cfg(feature = "keel")]
    plugins.push(Arc::clone(&context.keel) as Arc<dyn TurnPlugin>);
    plugins.extend([
        Arc::new(crate::plugins::user_input::UserInput::new(Arc::clone(
            &context.input,
        ))) as Arc<dyn TurnPlugin>,
        Arc::new(crate::plugins::processes::Processes::with_host_bins(
            PathBuf::from(&context.workspace),
            context.host_bins.clone(),
        )) as Arc<dyn TurnPlugin>,
        Arc::new(crate::plugins::agents::Agents::new(Arc::clone(
            &context.agents,
        ))) as Arc<dyn TurnPlugin>,
        Arc::new(crate::plugins::dispatcher::Dispatcher::new(Arc::clone(
            &context.dispatcher,
        ))) as Arc<dyn TurnPlugin>,
        Arc::new(crate::plugins::mcp::McpPlugin) as Arc<dyn TurnPlugin>,
        Arc::new(crate::plugins::lua::LuaPlugin::new(
            context.lua_dir.clone(),
            context.lua_packages.clone(),
            Arc::clone(&context.lua_permissions),
            Arc::clone(&context.lua_policy),
            Arc::clone(&context.dispatcher),
        )) as Arc<dyn TurnPlugin>,
    ]);
    plugins
}

/// Compare `enabled` with the built-in catalog.
pub fn plugin_report(enabled: &[String]) -> PluginReport {
    let Ok(catalog) = catalog() else {
        return PluginReport {
            known: Vec::new(),
            unknown: enabled.to_vec(),
        };
    };
    let ids = catalog.ids();
    let known = catalog
        .plugins()
        .iter()
        .map(|plugin| PluginStatus {
            id: plugin.id(),
            enabled: enabled.iter().any(|name| name == plugin.id()),
            description: plugin.description(),
        })
        .collect();
    let unknown = enabled
        .iter()
        .filter(|name| !ids.iter().any(|id| id == name))
        .cloned()
        .collect();
    PluginReport { known, unknown }
}

/// A plugin id: non-empty, no spaces, no control characters, at most 128 bytes.
pub(crate) fn valid_plugin_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|ch| !ch.is_whitespace() && !ch.is_control())
}

/// Call `hook` on each plugin. The first error stops the rest.
pub(crate) async fn run_hook(
    plugins: &[Arc<dyn TurnPlugin>],
    mut hook: Hook<'_>,
) -> Result<(), TurnError> {
    for plugin in plugins {
        let step = match &mut hook {
            Hook::BeforeModel(prep) => plugin.on(Hook::BeforeModel(prep)).await,
            Hook::AfterModel(done) => plugin.on(Hook::AfterModel(done)).await,
            Hook::BeforeTool(request) => plugin.on(Hook::BeforeTool(request)).await,
            Hook::Tool(notice) => plugin.on(Hook::Tool(notice)).await,
            Hook::BeforeSubagentReturn(child) => plugin.on(Hook::BeforeSubagentReturn(child)).await,
            Hook::Interaction(event) => plugin.on(Hook::Interaction(event)).await,
        };
        if let Err(err) = step {
            tracing::warn!(plugin = plugin.id(), error = err.message, "plugin failed");
            return Err(err);
        }
    }
    Ok(())
}

/// Abort prompt work started by [`TurnPlugin::prime_prompt`].
pub(crate) fn cancel_prompt(plugins: &[Arc<dyn TurnPlugin>]) {
    for plugin in plugins {
        plugin.cancel_prompt();
    }
}

/// Ask every plugin to contribute to the prompt slots in plugin order.
pub(crate) async fn run_prompt(
    plugins: &[Arc<dyn TurnPlugin>],
    context: &PromptContext<'_>,
    slots: &mut PromptSlots,
) -> Result<(), TurnError> {
    for plugin in plugins {
        if let Err(message) = plugin.contribute_prompt(context, slots).await {
            tracing::warn!(
                plugin = plugin.id(),
                error = message,
                "plugin prompt failed"
            );
            return Err(TurnError { message });
        }
    }
    Ok(())
}

/// Tell every plugin about one user interaction. One plugin error does not stop the rest.
pub(crate) async fn notify_interaction(plugins: &[Arc<dyn TurnPlugin>], event: &InteractionEvent) {
    for plugin in plugins {
        if let Err(err) = plugin.on(Hook::Interaction(event)).await {
            tracing::warn!(plugin = plugin.id(), error = err.message, "plugin failed");
        }
    }
}

/// Tell every plugin about one tool notice. One plugin error does not stop the rest.
pub(crate) async fn notify_tool(plugins: &[Arc<dyn TurnPlugin>], notice: &ToolNotice<'_>) {
    let _ = (
        notice.command_id,
        notice.name,
        notice.point,
        notice.ok,
        notice.error,
        notice.arguments,
    );
    for plugin in plugins {
        if let Err(err) = plugin.on(Hook::Tool(notice)).await {
            tracing::warn!(plugin = plugin.id(), error = err.message, "plugin failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Arc;

    use super::{
        Hook, PluginError, PluginRegistry, PluginSpec, PromptContext, PromptSlots, TurnDone,
        TurnPlugin, TurnPrep, catalog, plugin_report, run_hook, run_prompt,
    };
    use crate::prompting::{PromptBuilder, PromptSlot};
    use crate::turns::{PluginSettingDefault, PluginSettingKind, PluginSettingSpec};

    struct Named(&'static str);

    impl TurnPlugin for Named {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named(self.0)
        }
    }

    struct PromptNamed(&'static str);

    impl TurnPlugin for PromptNamed {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("prompt")
        }

        fn contribute_prompt<'a>(
            &'a self,
            _context: &'a PromptContext<'_>,
            slots: &'a mut PromptSlots,
        ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
            Box::pin(async move { slots.add(PromptSlot::DynamicPlugin, self.0) })
        }
    }

    struct InvalidSettings;

    impl TurnPlugin for InvalidSettings {
        fn spec(&self) -> PluginSpec {
            const SETTINGS: &[PluginSettingSpec] = &[
                PluginSettingSpec {
                    key: "same",
                    label: "Same",
                    description: "",
                    kind: PluginSettingKind::Boolean,
                    default: PluginSettingDefault::Boolean(false),
                    environment: &[],
                },
                PluginSettingSpec {
                    key: "same",
                    label: "Duplicate",
                    description: "",
                    kind: PluginSettingKind::Boolean,
                    default: PluginSettingDefault::Boolean(false),
                    environment: &[],
                },
            ];
            PluginSpec::named("invalid-settings").with_settings(SETTINGS)
        }
    }

    fn registry(ids: &[&'static str]) -> PluginRegistry {
        let mut registry = PluginRegistry::new();
        for id in ids {
            match registry.register(Arc::new(Named(id))) {
                Ok(()) => {}
                Err(err) => panic!("register {id}: {}", err.message),
            }
        }
        registry
    }

    #[tokio::test]
    async fn prompt_contributions_follow_plugin_order() {
        let current_time = jiff::Timestamp::now();
        let context = PromptContext {
            user_text: "hello",
            system_note: "",
            current_time,
        };
        let plugins: Vec<Arc<dyn TurnPlugin>> =
            vec![Arc::new(PromptNamed("one")), Arc::new(PromptNamed("two"))];
        let mut slots = PromptSlots::new();
        assert!(run_prompt(&plugins, &context, &mut slots).await.is_ok());
        let prompt = match PromptBuilder::new(context, slots).build() {
            Ok(prompt) => prompt,
            Err(err) => panic!("prompt: {err}"),
        };

        assert_eq!(&prompt.volatile[..2], ["one", "two"]);
    }

    #[test]
    fn enable_follows_the_requested_order() {
        let registry = registry(&["one", "two"]);
        let enabled = match registry.enable(&["two".to_string(), "one".to_string()]) {
            Ok(enabled) => enabled,
            Err(err) => panic!("enable: {}", err.message),
        };
        let ids: Vec<&str> = enabled.iter().map(|plugin| plugin.id()).collect();
        assert_eq!(ids, ["two", "one"]);
    }

    #[test]
    fn enable_skips_harn_fetch_when_charlotte_is_enabled() {
        let registry = registry(&["fetch", "charlotte", "sessions"]);
        let enabled = match registry.enable(&[
            "fetch".to_string(),
            "charlotte".to_string(),
            "sessions".to_string(),
        ]) {
            Ok(enabled) => enabled,
            Err(err) => panic!("enable: {}", err.message),
        };
        let ids: Vec<&str> = enabled.iter().map(|plugin| plugin.id()).collect();
        assert_eq!(ids, ["charlotte", "sessions"]);
    }

    #[test]
    fn settings_for_an_unregistered_plugin_are_skipped() {
        let registry = registry(&["one"]);
        let mut file = crate::turns::PluginSettings::new();
        file.insert("missing".to_string(), Default::default());
        let resolved = match registry.resolve_settings(&file) {
            Ok(resolved) => resolved,
            Err(err) => panic!("resolve: {}", err.message),
        };
        assert!(resolved.contains_key("one"));
        assert!(!resolved.contains_key("missing"));
    }

    #[test]
    fn unknown_and_duplicate_ids_fail() {
        let registry = registry(&["one"]);
        assert_eq!(
            registry.enable(&["missing".to_string()]).map(|_| ()),
            Err(PluginError {
                message: "unknown plugin"
            })
        );
        assert_eq!(
            registry
                .enable(&["one".to_string(), "one".to_string()])
                .map(|_| ()),
            Err(PluginError {
                message: "duplicate plugin"
            })
        );
    }

    #[test]
    fn registration_rejects_invalid_setting_schemas() {
        let mut registry = PluginRegistry::new();
        assert_eq!(
            registry.register(Arc::new(InvalidSettings)),
            Err(PluginError {
                message: "invalid plugin settings"
            })
        );
    }

    #[test]
    fn catalog_report_marks_unknown_ids() {
        let report = plugin_report(&["missing".to_string()]);
        let mut expected = vec!["tools-core", "fetch", "plan", "skills", "sessions"];
        #[cfg(feature = "porque")]
        expected.push("porque");
        #[cfg(feature = "ideas")]
        expected.push("ideas");
        #[cfg(feature = "charlotte")]
        expected.push("charlotte");
        #[cfg(feature = "keel")]
        expected.push("keel");
        expected.extend([
            "user-input",
            "processes",
            "agents",
            "dispatcher",
            "mcp",
            "lua",
        ]);

        assert_eq!(
            report
                .known
                .iter()
                .map(|plugin| plugin.id)
                .collect::<Vec<_>>(),
            expected
        );
        assert!(report.known.iter().all(|plugin| !plugin.enabled));
        assert!(
            report
                .known
                .iter()
                .all(|plugin| !plugin.description.is_empty())
        );
        assert_eq!(report.unknown, ["missing".to_string()]);
        let ids = match catalog() {
            Ok(catalog) => catalog.ids(),
            Err(err) => panic!("catalog: {}", err.message),
        };
        assert_eq!(ids, expected);
    }

    #[test]
    fn tools_are_empty_unless_tools_core_is_enabled() {
        let catalog = match catalog() {
            Ok(catalog) => catalog,
            Err(err) => panic!("catalog: {}", err.message),
        };
        let disabled = match catalog.enable(&[]) {
            Ok(plugins) => plugins,
            Err(err) => panic!("enable: {}", err.message),
        };
        assert!(disabled.is_empty());
        assert!(Named("one").tools().is_empty());
        let enabled = match catalog.enable(&["tools-core".to_string()]) {
            Ok(plugins) => plugins,
            Err(err) => panic!("enable tools-core: {}", err.message),
        };
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].tools().len(), 7);
        let sessions = match catalog.enable(&["sessions".to_string()]) {
            Ok(plugins) => plugins,
            Err(err) => panic!("enable sessions: {}", err.message),
        };
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].session().is_some());
        let processes = match catalog.enable(&["processes".to_string()]) {
            Ok(plugins) => plugins,
            Err(err) => panic!("enable processes: {}", err.message),
        };
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].tools().len(), 5);
    }

    #[tokio::test]
    async fn default_hook_accepts_both_points() {
        let plugin = Named("one");
        let mut prep = TurnPrep {
            messages: Vec::new(),
        };
        match plugin.on(Hook::BeforeModel(&mut prep)).await {
            Ok(()) => {}
            Err(err) => panic!("before: {}", err.message),
        }
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: "ok".to_string(),
        };
        match plugin.on(Hook::AfterModel(&mut done)).await {
            Ok(()) => {}
            Err(err) => panic!("after: {}", err.message),
        }
        match run_hook(&[Arc::new(Named("one"))], Hook::AfterModel(&mut done)).await {
            Ok(()) => {}
            Err(err) => panic!("run: {}", err.message),
        }
        let request = super::ToolRequest {
            name: "read",
            arguments: &serde_json::json!({}),
        };
        match run_hook(&[Arc::new(Named("one"))], Hook::BeforeTool(&request)).await {
            Ok(()) => {}
            Err(err) => panic!("before tool: {}", err.message),
        }
    }
}
