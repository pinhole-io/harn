use super::*;

pub(super) async fn boot_with_shared(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
    input: Arc<InputBroker>,
    extras: BootExtras<'_>,
) -> Result<AppState, ServeError> {
    let BootExtras {
        max_tool_rounds,
        tool_loop_rounds,
        coordination,
        swarm,
        capabilities,
        agent_coordinator,
        dispatcher_coordinator,
        plugin_registry,
        config_store,
        host_bins,
        shell_host,
        delegate_client,
        lua_permissions,
        lua_dir,
    } = extras;
    if let Some(agents) = &agent_coordinator {
        agents
            .configure(
                coordination,
                swarm,
                crate::prompting::workspace_root().to_path_buf(),
            )
            .await;
    }
    let server_id = new_server_id();
    let version = env!("CARGO_PKG_VERSION");
    let mut log = EventLog::new();
    log.record_ready(&server_id, version)
        .map_err(|_| ServeError::Ready)?;
    let log = Arc::new(Mutex::new(log));
    let context_windows = ContextWindows::new();
    let bus = Arc::new(crate::turns::ToolBus::new(Arc::clone(&log), String::new()));
    let workspace = crate::prompting::workspace_root();
    let mut approval_policy =
        ApprovalPolicy::with_rules(&workspace, crate::config::capability_rules(capabilities));
    if capabilities.skip_approvals {
        tracing::warn!("tool approvals are disabled by config");
        approval_policy = approval_policy.skipping_approvals();
    }
    let approval_policy = Arc::new(approval_policy.with_lua(lua_permissions, lua_dir));
    let enabled_plugins = plugins.clone();
    let tool_state = Arc::new(RuntimeToolState::new(
        Arc::clone(&model),
        Arc::clone(&thinking),
    ));
    let client_broker = Arc::new(ClientBroker::new());
    let client_session = Arc::new(ClientSession::inactive(Arc::clone(&client_broker)));
    let trusted = Arc::new(AtomicBool::new(false));
    let plugins = match start_plugins_for_runtime(
        &plugins,
        &RuntimePluginContext {
            parent_id: server_id.clone(),
            primary_conversation: false,
            tool_state: Arc::clone(&tool_state),
            client: Arc::clone(&client_session),
            workspace: workspace.clone(),
            host_bins: host_bins.clone(),
            shell_host,
            input: Arc::clone(&input),
            owns_session: false,
        },
    )
    .await
    {
        Ok(plugins) => plugins,
        Err(error) => {
            shutdown_started(agent_coordinator.as_ref(), dispatcher_coordinator.as_ref()).await;
            shutdown_plugins(&enabled_plugins).await;
            return Err(ServeError::Plugins(error.message.to_string()));
        }
    };
    let tools = match registry_from_selected(
        &plugins,
        Arc::clone(&bus),
        Arc::new(
            approval_policy
                .gate(Arc::clone(&input), true)
                .observing(plugins.clone()),
        ),
        ToolSelection::All,
    )
    .await
    {
        Ok(tools) => tools,
        Err(error) => {
            shutdown_started(agent_coordinator.as_ref(), dispatcher_coordinator.as_ref()).await;
            shutdown_plugins(&plugins).await;
            shutdown_plugins(&enabled_plugins).await;
            return Err(ServeError::Plugins(error.message.to_string()));
        }
    };
    let unattended_tools = match registry_from_selected(
        &plugins,
        Arc::clone(&bus),
        Arc::new(
            approval_policy
                .gate(Arc::clone(&input), false)
                .observing(plugins.clone()),
        ),
        ToolSelection::AllExcept(&["ask_user"]),
    )
    .await
    {
        Ok(tools) => tools,
        Err(error) => {
            shutdown_started(agent_coordinator.as_ref(), dispatcher_coordinator.as_ref()).await;
            shutdown_plugins(&plugins).await;
            shutdown_plugins(&enabled_plugins).await;
            return Err(ServeError::Plugins(error.message.to_string()));
        }
    };
    let initial = plugins.iter().find_map(|plugin| plugin.session());
    let conversations = match ConversationManager::new(ConversationManagerConfig {
        root: crate::plugins::sessions::session_root(),
        cwd: crate::prompting::workspace_root()
            .to_string_lossy()
            .into_owned(),
        completer: Arc::clone(&completer),
        plugins: enabled_plugins.clone(),
        model: Arc::clone(&model),
        thinking: Arc::clone(&thinking),
        initial,
        approval_policy: Arc::clone(&approval_policy),
        agent_coordinator: agent_coordinator.clone(),
        max_tool_rounds,
        tool_loop_rounds,
        host_bins,
        shell_host,
        context_windows: context_windows.clone(),
        coordination,
        swarm,
        delegate_client,
    })
    .await
    {
        Ok(conversations) => Arc::new(conversations),
        Err(error) => {
            shutdown_started(agent_coordinator.as_ref(), dispatcher_coordinator.as_ref()).await;
            shutdown_plugins(&plugins).await;
            shutdown_plugins(&enabled_plugins).await;
            return Err(error);
        }
    };
    if let Some(ref agent_coordinator) = agent_coordinator {
        agent_coordinator
            .set_manager(Arc::downgrade(&conversations))
            .await;
    }
    let dispatcher_failed = if let Some(dispatcher) = dispatcher_coordinator.as_ref() {
        dispatcher
            .start(Arc::downgrade(&conversations))
            .await
            .is_err()
    } else {
        false
    };
    if dispatcher_failed {
        shutdown_started(agent_coordinator.as_ref(), dispatcher_coordinator.as_ref()).await;
        conversations.shutdown().await;
        shutdown_plugins(&plugins).await;
        shutdown_plugins(&enabled_plugins).await;
        return Err(ServeError::PluginStart {
            plugin: crate::plugins::dispatcher::ID,
            reason: "schedule store is unavailable".to_string(),
        });
    }
    let workflows = match crate::turns::registry_from_plugins(&plugins, tool_loop_rounds) {
        Ok(workflows) => workflows,
        Err(reason) => {
            shutdown_started(agent_coordinator.as_ref(), dispatcher_coordinator.as_ref()).await;
            conversations.shutdown().await;
            shutdown_plugins(&plugins).await;
            shutdown_plugins(&enabled_plugins).await;
            return Err(ServeError::Plugins(reason.to_string()));
        }
    };
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log: Arc::clone(&log),
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input,
        client: client_broker,
        trusted,
        tool_state,
        pending: Vec::new(),
        slots: crate::turns::ModelSlots { model, thinking },
        session: None,
        conversation_id: String::new(),
        max_tool_rounds,
        workflows,
        skip_approvals: approval_policy.skips_approvals(),
        context_windows: context_windows.clone(),
        coordination,
        agents: agent_coordinator.clone(),
        agent: &crate::plugins::coding::HARN,
        client_prompt: String::new(),
        bind_plugin_session: false,
    }));
    Ok(AppState {
        server_id,
        version,
        log,
        hub,
        conversations,
        plugins: enabled_plugins,
        plugin_registry,
        config_store,
        agent_coordinator,
        dispatcher_coordinator,
        shutdown: CancellationToken::new(),
        context_windows,
        token: Arc::new(super::super::auth::ServerAuth::issue()?),
        subscribers: Arc::new(AtomicUsize::new(0)),
    })
}

pub(super) async fn shutdown_plugins(plugins: &[Arc<dyn TurnPlugin>]) {
    for plugin in plugins {
        plugin.shutdown().await;
    }
}

pub(super) async fn shutdown_started(
    agents: Option<&Arc<crate::plugins::agents::AgentCoordinator>>,
    dispatcher: Option<&Arc<crate::plugins::dispatcher::DispatcherCoordinator>>,
) {
    if let Some(dispatcher) = dispatcher {
        dispatcher.shutdown().await;
    }
    if let Some(agents) = agents {
        agents.shutdown().await;
    }
}

pub(super) struct BootExtras<'a> {
    pub(super) max_tool_rounds: u32,
    pub(super) tool_loop_rounds: u32,
    pub(super) coordination: crate::config::CoordinationMode,
    pub(super) swarm: crate::config::SwarmLimits,
    pub(super) capabilities: &'a crate::config::CapabilityConfig,
    pub(super) agent_coordinator: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
    pub(super) dispatcher_coordinator:
        Option<Arc<crate::plugins::dispatcher::DispatcherCoordinator>>,
    pub(super) plugin_registry: Arc<PluginRegistry>,
    pub(super) config_store: Option<Arc<crate::config::ConfigFileStore>>,
    pub(super) host_bins: harn_sandbox::HostBins,
    pub(super) shell_host: bool,
    pub(super) delegate_client: bool,
    pub(super) lua_permissions: Arc<std::sync::RwLock<harn_lua::Permissions>>,
    pub(super) lua_dir: Option<std::path::PathBuf>,
}

#[cfg(test)]
pub(super) fn registry_for_plugins(
    plugins: &[Arc<dyn TurnPlugin>],
) -> Result<Arc<PluginRegistry>, ServeError> {
    let mut registry = PluginRegistry::new();
    for plugin in plugins {
        registry
            .register(Arc::clone(plugin))
            .map_err(|error| ServeError::Plugins(error.message.to_string()))?;
    }
    Ok(Arc::new(registry))
}

pub(super) fn new_server_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos:x}-{n}", std::process::id())
}
