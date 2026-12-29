use super::plugin_registry::DUPLICATE_PLUGIN;
use super::*;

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
