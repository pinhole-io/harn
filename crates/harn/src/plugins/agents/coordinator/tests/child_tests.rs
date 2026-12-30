use super::*;

#[test]
fn a_nonzero_shell_exit_is_not_a_pass() {
    assert!(shell_command_ok(true, r#"{"ok":true,"exit_code":0}"#));
    assert!(!shell_command_ok(true, r#"{"ok":true,"exit_code":101}"#));
    assert!(!shell_command_ok(false, r#"{"ok":true,"exit_code":0}"#));
    assert!(!shell_command_ok(true, r#"{"ok":false,"exit_code":0}"#));
}

#[tokio::test]
async fn a_sentence_scope_does_not_start_a_child() {
    let coordinator = AgentCoordinator::new(std::env::temp_dir());
    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "Clarify request",
        "role": "generic",
        "objective": "Assess the user message.",
        "context": "Use the known task facts.",
        "scope": ["Interpret only the user input and conversation context"],
        "output_format": "One line",
        "definition_of_done": "The assessment is present.",
        "dependency": "independent",
        "depends_on": []
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    assert_eq!(
        coordinator.enqueue("parent", vec![brief]).await,
        Err(swarm::CHUNK_SCOPE)
    );
}

#[test]
fn a_child_tool_is_mirrored_with_the_agent_label() {
    let tool = v1::ToolEvent {
        command_id: "child".to_string(),
        name: "read".to_string(),
        phase: v1::ToolPhase::Call as i32,
        ok: true,
        error: String::new(),
        arguments: r#"{"path":"/work/settings.json"}"#.to_string(),
        call_id: "call-3".to_string(),
        result: String::new(),
        owner: String::new(),
    };
    let mirrored =
        parent_tool("parent-cmd", "agent", "Explorer", &tool).unwrap_or_else(|| panic!("mirror"));
    assert_eq!(mirrored.command_id, "parent-cmd");
    assert_eq!(mirrored.call_id, "agent-agent-call-3");
    assert_eq!(mirrored.owner, "Explorer");
    assert_eq!(mirrored.name, "read");
    assert_eq!(short_tool_step(&tool), "read settings.json");
    assert!(parent_tool("", "agent", "Explorer", &tool).is_none());
}

#[tokio::test]
async fn a_child_uses_the_conversation_workspace() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let server = std::env::temp_dir().join(format!("harn-ws-server-{stamp}"));
    let client = std::env::temp_dir().join(format!("harn-ws-client-{stamp}"));
    let sessions = std::env::temp_dir().join(format!("harn-ws-sessions-{stamp}"));
    fs::create_dir_all(&server).unwrap_or_else(|error| panic!("server: {error:?}"));
    fs::create_dir_all(&client).unwrap_or_else(|error| panic!("client: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let server = server
        .canonicalize()
        .unwrap_or_else(|error| panic!("server path: {error:?}"));
    let client = client
        .canonicalize()
        .unwrap_or_else(|error| panic!("client path: {error:?}"));
    let coordinator = AgentCoordinator::new(sessions.clone());
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits::default(),
            server.clone(),
        )
        .await;
    let initial =
        crate::plugins::sessions::Conversation::disk(&sessions, &server.to_string_lossy());
    let manager = crate::turns::ConversationManager::new(crate::turns::ConversationManagerConfig {
        root: sessions.clone(),
        cwd: server.to_string_lossy().into_owned(),
        completer: Arc::new(QuietCompleter),
        plugins: Vec::new(),
        model: Arc::new(std::sync::Mutex::new(String::new())),
        thinking: Arc::new(std::sync::Mutex::new(String::new())),
        initial: Some(Arc::new(std::sync::Mutex::new(initial))),
        approval_policy: Arc::new(crate::turns::ApprovalPolicy::safe(&server)),
        agent_coordinator: Some(Arc::clone(&coordinator)),
        max_tool_rounds: 4,
        tool_loop_rounds: 4,
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        context_windows: crate::turns::ContextWindows::new(),
        coordination: CoordinationMode::Orchestrate,
        swarm: SwarmLimits::default(),
        delegate_client: false,
    })
    .await
    .unwrap_or_else(|error| panic!("manager: {error:?}"));
    let manager = Arc::new(manager);
    coordinator.set_manager(Arc::downgrade(&manager)).await;
    let hub = manager
        .create_with_client(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
            Some(client.clone()),
            crate::turns::ClientOffer::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("conversation: {error:?}"));
    let found = coordinator
        .conversation_workspace(&hub.conversation_id())
        .await;
    assert_eq!(
        found
            .canonicalize()
            .unwrap_or_else(|error| panic!("found: {error:?}")),
        client
    );
    let _ = fs::remove_dir_all(&server);
    let _ = fs::remove_dir_all(&client);
    let _ = fs::remove_dir_all(&sessions);
}

#[tokio::test]
async fn orchestrate_graph_from_main_creates_an_integration_branch() {
    orchestrate_graph_e2e("main").await;
}

#[test]
fn format_shell_failure_redacts_secrets_and_reports_exit_and_refusal() {
    let refused = swarm::format_shell_failure(
        r#"{"command":"rm -rf artifacts"}"#,
        "destructive command",
        "",
    );
    assert_eq!(refused, "rm -rf artifacts: destructive command");

    let exited = swarm::format_shell_failure(
        r#"{"command":"curl https://user:secretpass@example.com/api"}"#,
        "",
        r#"{"ok":true,"exit_code":1,"stderr":"token=ghp_12345678901234567890123456 failed"}"#,
    );
    assert!(exited.contains("exit 1"), "{exited}");
    assert!(!exited.contains("secretpass"), "{exited}");
    assert!(
        !exited.contains("ghp_12345678901234567890123456"),
        "{exited}"
    );
}

#[tokio::test]
async fn run_child_preserves_steps_on_error_including_blocked_tools() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-child-metrics-{stamp}"));
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    let initial = crate::plugins::sessions::Conversation::disk(&sessions, &root.to_string_lossy());
    let policy = crate::turns::ApprovalPolicy::with_rules(
        &root,
        vec![crate::turns::Rule {
            tool: "probe".to_string(),
            resource: "*".to_string(),
            decision: crate::turns::PolicyDecision::Allow,
        }],
    );
    let manager = Arc::new(
        ConversationManager::new(crate::turns::ConversationManagerConfig {
            root: sessions.clone(),
            cwd: root.to_string_lossy().into_owned(),
            completer: Arc::new(ToolThenFailCompleter),
            plugins: vec![Arc::new(ProbePlugin)],
            model: Arc::new(std::sync::Mutex::new(String::new())),
            thinking: Arc::new(std::sync::Mutex::new(String::new())),
            initial: Some(Arc::new(std::sync::Mutex::new(initial))),
            approval_policy: Arc::new(policy),
            agent_coordinator: Some(Arc::clone(&coordinator)),
            max_tool_rounds: 4,
            tool_loop_rounds: 4,
            host_bins: harn_sandbox::HostBins::none(),
            shell_host: false,
            context_windows: crate::turns::ContextWindows::new(),
            coordination: CoordinationMode::Single,
            swarm: SwarmLimits::default(),
            delegate_client: false,
        })
        .await
        .unwrap_or_else(|error| panic!("manager: {error:?}")),
    );
    let hub = manager
        .create_with_client(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
            Some(root.clone()),
            crate::turns::ClientOffer::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("hub: {error:?}"));
    let report = run_child(ChildLaunch {
        runtime: hub,
        prompt: "run probes".to_string(),
        cancel: CancellationToken::new(),
        coordinator: Arc::clone(&coordinator),
        parent_id: "parent-m".to_string(),
        agent_id: "agent-m".to_string(),
        shutdown: CancellationToken::new(),
        timeout: Duration::from_secs(5),
    })
    .await;
    assert_eq!(report.outcome, ChildOutcome::Failed);
    assert!(report.steps >= 2, "steps={}", report.steps);
    assert!(
        report.tools.contains(&"probe".to_string()),
        "{:?}",
        report.tools
    );
    assert!(
        report.tools.contains(&"blocked_probe".to_string()),
        "{:?}",
        report.tools
    );
    assert!(report.text.contains("provider crashed"), "{}", report.text);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn identical_shell_results_trip_the_loop_guard() {
    let mut guard = shell_loop::ShellLoop::default();
    let call = r#"{"command":"rm db.sqlite3"}"#;
    let result = r#"{"ok":true,"exit_code":0}"#;
    for _ in 1..shell_loop::MAX_IDENTICAL_SHELL_CALLS {
        assert!(!guard.observe(call, result));
        assert!(!guard.observe(r#"{"command":"ls"}"#, result));
    }
    assert!(guard.observe(call, result));
}

#[test]
fn changing_shell_results_do_not_trip_the_loop_guard() {
    let mut guard = shell_loop::ShellLoop::default();
    let call = r#"{"command":"cargo test"}"#;
    for attempt in 0..shell_loop::MAX_IDENTICAL_SHELL_CALLS * 2 {
        let result = format!(r#"{{"ok":true,"exit_code":0,"stdout":"{attempt}"}}"#);
        assert!(!guard.observe(call, &result));
    }
}
