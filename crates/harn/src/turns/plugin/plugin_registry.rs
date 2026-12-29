use super::*;

/// Most plugins the process will load.
pub(crate) const MAX_PLUGINS: usize = 32;

pub(super) const INVALID_PLUGIN: &str = "invalid plugin";

pub(super) const DUPLICATE_PLUGIN: &str = "duplicate plugin";

pub(super) const UNKNOWN_PLUGIN: &str = "unknown plugin";

pub(super) const TOO_MANY_PLUGINS: &str = "too many plugins";

pub(super) const INVALID_PLUGIN_SETTINGS: &str = "invalid plugin settings";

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
        value: &super::super::settings::PluginSettingValue,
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

pub(super) fn builtins(context: &PluginContext) -> Vec<Arc<dyn TurnPlugin>> {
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
