use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::log::EventLog;
use super::serve::ServeError;
use crate::plugins::user_input::InputBroker;
use crate::turns::{
    ApprovalPolicy, ClientBroker, ClientSession, Completer, ContextWindows, ConversationManager,
    ConversationManagerConfig, PluginRegistry, PluginSettings, RuntimePluginContext,
    RuntimeToolState, SuperGlueCompleter, ToolSelection, TurnHub, TurnHubConfig, TurnPlugin,
    registry_from_selected, start_plugins_for_runtime,
};

mod shared;

#[cfg(test)]
use shared::registry_for_plugins;
use shared::{BootExtras, boot_with_shared};

/// Shared server state. One event log and the enabled plugins.
#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) server_id: String,
    pub(crate) version: &'static str,
    pub(crate) log: Arc<Mutex<EventLog>>,
    pub(crate) hub: Arc<TurnHub>,
    pub(crate) conversations: Arc<ConversationManager>,
    pub(crate) plugins: Vec<Arc<dyn TurnPlugin>>,
    pub(crate) plugin_registry: Arc<PluginRegistry>,
    pub(crate) config_store: Option<Arc<crate::config::ConfigFileStore>>,
    pub(crate) agent_coordinator: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
    pub(crate) dispatcher_coordinator:
        Option<Arc<crate::plugins::dispatcher::DispatcherCoordinator>>,
    /// Cancelled on Ctrl-C so open event streams can end.
    pub(crate) shutdown: CancellationToken,
    /// Published context windows from the model catalog.
    pub(crate) context_windows: ContextWindows,
    pub(crate) token: Arc<super::auth::ServerAuth>,
    pub(crate) subscribers: Arc<AtomicUsize>,
}

impl AppState {
    /// Close conversation runtimes before server-owned plugin resources.
    pub(crate) async fn shutdown_resources(&self) {
        self.token.clear_file();
        if let Some(agents) = &self.agent_coordinator {
            agents.shutdown().await;
        }
        if let Some(dispatcher) = &self.dispatcher_coordinator {
            dispatcher.shutdown().await;
        }
        self.hub.shutdown().await;
        self.conversations.shutdown().await;
        for plugin in &self.plugins {
            plugin.shutdown().await;
        }
    }
}

/// Create state with the default model. Tests use this so they do not read a config file.
#[cfg(test)]
pub(crate) async fn boot_state() -> Result<AppState, ServeError> {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let completer = SuperGlueCompleter::new(
        Arc::clone(&model),
        Arc::clone(&thinking),
        crate::config::DEFAULT_MAX_TOOL_ROUNDS,
    )?;
    boot_with(Arc::new(completer), Vec::new(), model, thinking).await
}

/// Inputs for [`boot_with_model`].
pub(crate) struct ModelBoot<'a> {
    pub(crate) model: &'a str,
    pub(crate) plugin_ids: &'a [String],
    pub(crate) thinking: &'a str,
    pub(crate) max_tool_rounds: u32,
    pub(crate) tool_loop_rounds: u32,
    pub(crate) coordination: crate::config::CoordinationMode,
    pub(crate) swarm: crate::config::SwarmLimits,
    pub(crate) capabilities: &'a crate::config::CapabilityConfig,
    pub(crate) plugin_settings: &'a PluginSettings,
    pub(crate) config_store: Option<Arc<crate::config::ConfigFileStore>>,
    pub(crate) host_bins: harn_sandbox::HostBins,
    pub(crate) shell_host: bool,
    pub(crate) delegate_client: bool,
    pub(crate) lua_dir: Option<std::path::PathBuf>,
    pub(crate) lua_packages: Vec<std::path::PathBuf>,
    pub(crate) lua_permissions: harn_lua::PermissionSpec,
    pub(crate) lua_package_permissions: harn_lua::PermissionSpec,
    pub(crate) lua_policy: harn_lua::PolicySpec,
}

fn compile_lua(
    user: &harn_lua::PermissionSpec,
    package: &harn_lua::PermissionSpec,
) -> harn_lua::Permissions {
    let user = match harn_lua::Permissions::compile(user) {
        Ok(permissions) => permissions,
        Err(error) => {
            tracing::warn!(
                error = %crate::fault::sanitize(&error.to_string()),
                "lua permissions failed"
            );
            harn_lua::Permissions::default()
        }
    };
    let package = match harn_lua::Permissions::compile(package) {
        Ok(permissions) => permissions,
        Err(error) => {
            tracing::warn!(
                error = %crate::fault::sanitize(&error.to_string()),
                "lua package permissions failed"
            );
            harn_lua::Permissions::default()
        }
    };
    user.tighten(package)
}

#[cfg(feature = "porque")]
fn warn_local_stack(stack: &porque::local_stack::StackReport) {
    for (name, state) in [
        ("redis", &stack.redis),
        ("qdrant", &stack.qdrant),
        ("graphiti", &stack.graphiti),
    ] {
        if let porque::local_stack::ServiceState::Unavailable { detail } = state {
            tracing::warn!(service = name, %detail, "local service unavailable");
        }
    }
}

/// Boot the production completer with `model` and the enabled plugin ids.
pub(crate) async fn boot_with_model(boot: ModelBoot<'_>) -> Result<AppState, ServeError> {
    let ModelBoot {
        model,
        plugin_ids,
        thinking,
        max_tool_rounds,
        tool_loop_rounds,
        coordination,
        swarm,
        capabilities,
        plugin_settings,
        config_store,
        host_bins,
        shell_host,
        delegate_client,
        lua_dir,
        lua_packages,
        lua_permissions,
        lua_package_permissions,
        lua_policy,
    } = boot;
    let model_slot = Arc::new(std::sync::Mutex::new(model.to_string()));
    let thinking_slot = Arc::new(std::sync::Mutex::new(thinking.to_string()));
    let completer = Arc::new(SuperGlueCompleter::new(
        Arc::clone(&model_slot),
        Arc::clone(&thinking_slot),
        max_tool_rounds,
    )?);
    let mut context = crate::turns::PluginContext::from_environment();
    context.agents.recover_interrupted();
    context.host_bins = host_bins;
    context.shell_host = shell_host;
    context.lua_dir = lua_dir.clone();
    context.lua_packages = lua_packages;
    context.lua_permissions = Arc::new(std::sync::RwLock::new(compile_lua(
        &lua_permissions,
        &lua_package_permissions,
    )));
    *context
        .lua_policy
        .write()
        .unwrap_or_else(|poison| poison.into_inner()) = lua_policy;
    if shell_host {
        tracing::warn!("shell runs as the server user");
    }
    let metadata_registry = crate::turns::catalog_with(&context)
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    let resolved_settings = metadata_registry
        .resolve_settings(plugin_settings)
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    #[cfg(not(feature = "porque"))]
    #[cfg(not(feature = "charlotte"))]
    let _ = &resolved_settings;
    #[cfg(feature = "porque")]
    {
        let mut needs_porque = plugin_ids
            .iter()
            .any(|plugin| plugin == crate::plugins::porque::ID);
        #[cfg(feature = "ideas")]
        if plugin_ids
            .iter()
            .any(|plugin| plugin == crate::plugins::ideas::ID)
        {
            needs_porque = true;
        }
        if needs_porque {
            let stack = porque::local_stack::ensure().await;
            warn_local_stack(&stack);
            if let porque::local_stack::ServiceState::Unavailable { detail } = &stack.postgres {
                return Err(ServeError::PluginStart {
                    plugin: crate::plugins::porque::ID,
                    reason: detail.clone(),
                });
            }
            let overrides = crate::plugins::porque::external_agent_overrides(&resolved_settings)
                .map_err(|reason| ServeError::Plugins(reason.to_string()))?;
            let mut config = porque::config::PorqueConfig::from_env_for_external_agent_with(
                overrides,
            )
            .map_err(|error| {
                let error = crate::fault::safe_error(&error);
                tracing::warn!(
                    plugin = crate::plugins::porque::ID,
                    %error,
                    "porque configuration failed"
                );
                ServeError::PluginStart {
                    plugin: crate::plugins::porque::ID,
                    reason: error,
                }
            })?;
            stack.apply_unset_urls(&mut config);
            let porque = porque::AppState::build(config).await.map_err(|error| {
                let error = crate::fault::safe_error(&error);
                tracing::warn!(
                    plugin = crate::plugins::porque::ID,
                    %error,
                    "porque startup failed"
                );
                ServeError::PluginStart {
                    plugin: crate::plugins::porque::ID,
                    reason: error,
                }
            })?;
            context.porque = Some(Arc::new(porque));
        }
    }
    #[cfg(feature = "charlotte")]
    if plugin_ids
        .iter()
        .any(|plugin| plugin == crate::plugins::charlotte::ID)
    {
        let settings = resolved_settings
            .get(crate::plugins::charlotte::ID)
            .ok_or_else(|| ServeError::Plugins("Charlotte settings are unavailable".to_string()))?;
        let charlotte = crate::plugins::charlotte::Charlotte::start(settings)
            .await
            .map_err(|reason| ServeError::PluginStart {
                plugin: crate::plugins::charlotte::ID,
                reason,
            })?;
        context.charlotte = Arc::new(charlotte);
    }
    #[cfg(feature = "keel")]
    if plugin_ids
        .iter()
        .any(|plugin| plugin == crate::plugins::keel::ID)
    {
        context.keel = Arc::new(crate::plugins::keel::KeelPlugin::from_environment_with(
            Arc::clone(&completer) as Arc<dyn crate::turns::Completer>,
            Some(Arc::clone(&context.agents)),
        ));
    }
    let plugin_registry = Arc::new(
        crate::turns::catalog_with(&context)
            .map_err(|err| ServeError::Plugins(err.message.to_string()))?,
    );
    let plugins = plugin_registry
        .enable(plugin_ids)
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    let dispatcher_coordinator = plugins
        .iter()
        .any(|plugin| plugin.id() == crate::plugins::dispatcher::ID)
        .then(|| Arc::clone(&context.dispatcher));
    boot_with_shared(
        completer,
        plugins,
        model_slot,
        thinking_slot,
        context.input,
        BootExtras {
            max_tool_rounds,
            tool_loop_rounds,
            coordination,
            swarm,
            capabilities,
            agent_coordinator: Some(Arc::clone(&context.agents)),
            dispatcher_coordinator,
            plugin_registry,
            config_store,
            host_bins: context.host_bins.clone(),
            shell_host,
            delegate_client,
            lua_permissions: Arc::clone(&context.lua_permissions),
            lua_dir,
        },
    )
    .await
}

/// Boot with a caller-supplied completer and plugin list.
#[cfg(test)]
pub(crate) async fn boot_with(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
) -> Result<AppState, ServeError> {
    let plugin_registry = registry_for_plugins(&plugins)?;
    boot_with_shared(
        completer,
        plugins,
        model,
        thinking,
        Arc::new(InputBroker::new()),
        BootExtras {
            max_tool_rounds: crate::config::DEFAULT_MAX_TOOL_ROUNDS,
            tool_loop_rounds: crate::config::DEFAULT_TOOL_LOOP_ROUNDS,
            coordination: crate::config::CoordinationMode::Single,
            swarm: crate::config::SwarmLimits::default(),
            capabilities: &crate::config::CapabilityConfig::default(),
            agent_coordinator: None,
            dispatcher_coordinator: None,
            plugin_registry,
            config_store: None,
            host_bins: harn_sandbox::HostBins::docker(),
            shell_host: false,
            delegate_client: false,
            lua_permissions: Arc::new(std::sync::RwLock::new(harn_lua::Permissions::default())),
            lua_dir: None,
        },
    )
    .await
}
