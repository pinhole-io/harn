use super::charlotte_started::{registry, start_eval_charlotte};
use super::*;

pub(in super::super) async fn open(
    completer: Arc<dyn Completer>,
    root: &Path,
    options: EvalOptions,
) -> EvalSession {
    let mut skipped = None;
    let include_shell = if options.shell && !bubblewrap_available() {
        skipped = Some("bubblewrap unavailable");
        false
    } else {
        options.shell
    };
    let include_charlotte = if options.charlotte && !charlotte_ready() {
        skipped = Some("charlotte unavailable");
        false
    } else {
        options.charlotte
    };
    let input = Arc::new(InputBroker::new());
    let agents = match options.coordination {
        CoordinationMode::Orchestrate => {
            let coordinator = AgentCoordinator::new(root.join("agents"));
            coordinator
                .configure(
                    CoordinationMode::Orchestrate,
                    SwarmLimits::default(),
                    root.to_path_buf(),
                )
                .await;
            Some(coordinator)
        }
        CoordinationMode::Single => None,
    };
    let mut plugins = plugin_list(root, Arc::clone(&input), agents.clone(), options.shell_host);
    if !options.workflows.is_empty() {
        plugins.push(Arc::new(EvalWorkflows {
            specs: options.workflows.clone(),
        }));
    }
    let model_name = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let tool_state = Arc::new(RuntimeToolState::new(
        Arc::clone(&model_name),
        Arc::clone(&thinking),
    ));
    let charlotte = start_eval_charlotte(&mut plugins, include_charlotte, &tool_state).await;
    let processes = if options.processes {
        let plugin = Arc::new(Processes::with_host_bins(
            root.to_path_buf(),
            harn_sandbox::HostBins::none(),
        ));
        plugins.push(Arc::clone(&plugin) as Arc<dyn TurnPlugin>);
        Some(plugin)
    } else {
        None
    };
    let dispatcher = if options.dispatch {
        let coordinator = DispatcherCoordinator::new(root.join("dispatcher-jobs"));
        plugins.push(Arc::new(Dispatcher::new(Arc::clone(&coordinator))) as Arc<dyn TurnPlugin>);
        Some(coordinator)
    } else {
        None
    };
    let mut log = EventLog::new();
    match log.record_ready("srv", "0.1.0") {
        Ok(_) => {}
        Err(()) => panic!("ready"),
    }
    let log = Arc::new(tokio::sync::Mutex::new(log));
    let live = log.lock().await.subscribe(0).live;
    let bus = Arc::new(ToolBus::new(Arc::clone(&log), PARENT.to_string()));
    let policy = match &options.approvals {
        ApprovalMode::Policy(policy) => policy.clone(),
        ApprovalMode::Skip | ApprovalMode::Ask => ApprovalPolicy::allow_all(root),
        ApprovalMode::FileWrites => file_write_policy(root),
    };
    let tools = registry(
        &plugins,
        Arc::clone(&bus),
        &policy,
        &input,
        include_shell,
        false,
    )
    .await;
    let unattended_tools = registry(
        &plugins,
        Arc::clone(&bus),
        &policy,
        &input,
        include_shell,
        true,
    )
    .await;
    let workflows = match crate::turns::registry_from_plugins(&plugins, options.tool_loop_rounds) {
        Ok(workflows) => workflows,
        Err(error) => panic!("workflows: {error}"),
    };
    let manager = if agents.is_some() || dispatcher.is_some() {
        let coordinator = match &agents {
            Some(coordinator) => Arc::clone(coordinator),
            None => {
                let coordinator = AgentCoordinator::new(root.join("agents"));
                coordinator
                    .configure(
                        CoordinationMode::Single,
                        SwarmLimits::default(),
                        root.to_path_buf(),
                    )
                    .await;
                coordinator
            }
        };
        Some(
            wire_manager(ManagerWire {
                root,
                coordinator,
                plugins: plugins.clone(),
                completer: Arc::clone(&completer),
                model: Arc::clone(&model_name),
                thinking: Arc::clone(&thinking),
                policy: policy.clone(),
                max_tool_rounds: options.max_tool_rounds,
                tool_loop_rounds: options.tool_loop_rounds,
                coordination: options.coordination,
            })
            .await,
        )
    } else {
        None
    };
    if let (Some(dispatcher), Some(manager)) = (&dispatcher, &manager)
        && let Err(error) = dispatcher.start(Arc::downgrade(manager)).await
    {
        panic!("dispatcher: {}", error.message());
    }
    let skip_approvals = matches!(options.approvals, ApprovalMode::Skip);
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log,
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input,
        client: Arc::new(crate::turns::ClientBroker::new()),
        trusted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tool_state,
        pending: Vec::new(),
        slots: ModelSlots {
            model: model_name,
            thinking,
        },
        session: None,
        conversation_id: PARENT.to_string(),
        max_tool_rounds: options.max_tool_rounds,
        workflows,
        skip_approvals,
        context_windows: ContextWindows::new(),
        coordination: options.coordination,
        agents,
        agent: &crate::plugins::coding::HARN,
        client_prompt: String::new(),
        bind_plugin_session: true,
    }));
    if let Some(manager) = &manager {
        manager.adopt_runtime(Arc::clone(&hub)).await;
    }
    EvalSession {
        hub,
        live,
        skipped,
        _manager: manager,
        processes,
        dispatcher,
        charlotte,
    }
}

pub(super) fn file_write_policy(root: &Path) -> ApprovalPolicy {
    use crate::turns::approval::{PolicyDecision, Rule};
    let rule = |tool: &str, decision| Rule {
        tool: tool.to_string(),
        resource: "*".to_string(),
        decision,
    };
    // The last matching rule wins, so the write rules follow the allow-all rule.
    ApprovalPolicy::with_rules(
        root,
        vec![
            rule("*", PolicyDecision::Allow),
            rule("write", PolicyDecision::Ask),
            rule("apply_patch", PolicyDecision::Ask),
            rule("delete", PolicyDecision::Ask),
        ],
    )
}

pub(super) fn plugin_list(
    root: &Path,
    input: Arc<InputBroker>,
    agents: Option<Arc<AgentCoordinator>>,
    shell_host: bool,
) -> Vec<Arc<dyn TurnPlugin>> {
    let mut plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(ToolsCore::new(root.to_path_buf()).with_shell_host(shell_host)),
        Arc::new(Plans::new(root.join("plans.json"))),
        Arc::new(Fetch::new()),
        Arc::new(UserInput::new(input)),
        Arc::new(Skills),
        Arc::new(Sessions::memory(&root.to_string_lossy())),
    ];
    if let Some(coordinator) = agents {
        let agents = Agents::new(coordinator);
        if let Some(runtime) = TurnPlugin::for_runtime(&agents, PARENT) {
            plugins.push(runtime);
        }
    }
    plugins
}

pub(super) struct ManagerWire<'a> {
    pub(super) root: &'a Path,
    pub(super) coordinator: Arc<AgentCoordinator>,
    pub(super) plugins: Vec<Arc<dyn TurnPlugin>>,
    pub(super) completer: Arc<dyn Completer>,
    pub(super) model: Arc<std::sync::Mutex<String>>,
    pub(super) thinking: Arc<std::sync::Mutex<String>>,
    pub(super) policy: ApprovalPolicy,
    pub(super) max_tool_rounds: u32,
    pub(super) tool_loop_rounds: u32,
    pub(super) coordination: CoordinationMode,
}

pub(super) async fn wire_manager(wire: ManagerWire<'_>) -> Arc<ConversationManager> {
    let ManagerWire {
        root,
        coordinator,
        plugins,
        completer,
        model,
        thinking,
        policy,
        max_tool_rounds,
        tool_loop_rounds,
        coordination,
    } = wire;
    let sessions = root.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("session root: {error:?}"));
    let initial = crate::plugins::sessions::Conversation::disk(&sessions, &root.to_string_lossy());
    let manager = ConversationManager::new(ConversationManagerConfig {
        root: sessions,
        cwd: root.to_string_lossy().into_owned(),
        completer,
        plugins,
        model,
        thinking,
        initial: Some(Arc::new(Mutex::new(initial))),
        approval_policy: Arc::new(policy),
        agent_coordinator: Some(Arc::clone(&coordinator)),
        max_tool_rounds,
        tool_loop_rounds,
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        context_windows: ContextWindows::new(),
        coordination,
        swarm: SwarmLimits::default(),
        delegate_client: false,
    })
    .await
    .unwrap_or_else(|error| panic!("eval manager: {error:?}"));
    let manager = Arc::new(manager);
    coordinator.set_manager(Arc::downgrade(&manager)).await;
    manager
}

/// One scripted reply to an input request.
#[derive(Clone, Copy)]
pub(in super::super) enum Answer {
    Text(&'static str),
    Select(&'static str),
    Allow,
    Deny,
}
