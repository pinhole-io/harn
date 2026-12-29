use super::narrowed_tools;

#[test]
fn an_explorer_overlay_keeps_read_and_drops_shell() {
    let spec = crate::plugins::coding::EXPLORER;
    let mut policy = harn_lua::PolicySpec::default();
    policy.roles.insert(
        "explorer".to_string(),
        harn_lua::RoleOverlay {
            tools: vec!["shell".to_string(), "read".to_string()],
            instructions: None,
        },
    );
    let names = match narrowed_tools(&spec, true, false, &policy) {
        Some(names) => names,
        None => panic!("the overlay removed every tool"),
    };
    assert_eq!(names, vec!["read".to_string()]);
    assert!(narrowed_tools(&spec, true, false, &harn_lua::PolicySpec::default()).is_none());
}

#[test]
fn the_lead_can_start_an_agent_and_a_child_cannot() {
    let lead = crate::plugins::coding::HARN.tools;
    assert!(lead.single_attended.allows("agents"));
    assert!(lead.single_attended.allows("dispatch"));
    assert!(!lead.single_unattended.allows("agents"));
    assert!(lead.single_unattended.allows("dispatch"));
    let child = crate::plugins::coding::GENERIC.tools;
    assert!(!child.single_attended.allows("agents"));
    assert!(!child.single_attended.allows("dispatch"));
    assert!(!child.single_attended.allows("schedules"));
}

struct NoopCompleter;

impl crate::turns::Completer for NoopCompleter {
    fn complete<'a>(
        &'a self,
        _request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async {
            Ok(crate::turns::ModelReply {
                text: "ok".to_string(),
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn create_agent_groups_child_session_under_parent_workspace() {
    let sandbox = std::env::temp_dir().join(format!("harn-mgr-cwd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sandbox);
    let root = sandbox.join("sessions");
    let server_dir = sandbox.join("mancer");
    let parent_dir = sandbox.join("jig");
    let worktree_dir = sandbox.join(".harn-wt-jig-t1");
    std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("root: {error:?}"));
    std::fs::create_dir_all(&server_dir).unwrap_or_else(|error| panic!("server dir: {error:?}"));
    std::fs::create_dir_all(&parent_dir).unwrap_or_else(|error| panic!("parent dir: {error:?}"));
    std::fs::create_dir_all(&worktree_dir)
        .unwrap_or_else(|error| panic!("worktree dir: {error:?}"));
    let server_cwd = server_dir.to_string_lossy().into_owned();
    let parent_cwd = parent_dir.to_string_lossy().into_owned();

    let initial = super::session_handle(crate::plugins::sessions::Conversation::disk(
        &root,
        &server_cwd,
    ));
    let manager = super::ConversationManager::new(super::ConversationManagerConfig {
        root: root.clone(),
        cwd: server_cwd.clone(),
        completer: std::sync::Arc::new(NoopCompleter),
        plugins: Vec::new(),
        model: std::sync::Arc::new(std::sync::Mutex::new("test-model".to_string())),
        thinking: std::sync::Arc::new(std::sync::Mutex::new("none".to_string())),
        initial: Some(initial),
        approval_policy: std::sync::Arc::new(crate::turns::ApprovalPolicy::safe(&server_dir)),
        agent_coordinator: None,
        max_tool_rounds: 8,
        tool_loop_rounds: 8,
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        context_windows: crate::turns::ContextWindows::default(),
        coordination: crate::config::CoordinationMode::Single,
        swarm: crate::config::SwarmLimits::default(),
        delegate_client: false,
    })
    .await
    .unwrap_or_else(|error| panic!("manager: {error:?}"));

    let (child_id, _) = manager
        .create_agent(
            &crate::plugins::coding::GENERIC,
            Some(worktree_dir.clone()),
            Some(parent_dir.clone()),
        )
        .await
        .unwrap_or_else(|error| panic!("create child: {error:?}"));
    assert!(
        crate::plugins::sessions::Conversation::load_by_id(&root, &parent_cwd, &child_id).is_some()
    );
    assert!(
        crate::plugins::sessions::Conversation::load_by_id(&root, &server_cwd, &child_id).is_none()
    );
    manager.runtimes.lock().await.remove(&child_id);
    assert!(
        manager
            .agent_runtime(&child_id, &crate::plugins::coding::GENERIC)
            .await
            .is_ok()
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&sandbox);
}

struct NamedTool(&'static str);

#[async_trait::async_trait]
impl superglue::tools::Tool for NamedTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.0, serde_json::json!({}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::Value::Null)
    }
}

#[tokio::test]
async fn a_child_runtime_does_not_receive_parent_client_mcp_tools() {
    let sandbox = std::env::temp_dir().join(format!("harn-mgr-mcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sandbox);
    let root = sandbox.join("sessions");
    let cwd = sandbox.join("workspace");
    std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("root: {error:?}"));
    std::fs::create_dir_all(&cwd).unwrap_or_else(|error| panic!("cwd: {error:?}"));
    let cwd_text = cwd.to_string_lossy().into_owned();
    let initial = super::session_handle(crate::plugins::sessions::Conversation::disk(
        &root, &cwd_text,
    ));
    let manager = super::ConversationManager::new(super::ConversationManagerConfig {
        root: root.clone(),
        cwd: cwd_text.clone(),
        completer: std::sync::Arc::new(NoopCompleter),
        plugins: Vec::new(),
        model: std::sync::Arc::new(std::sync::Mutex::new("test-model".to_string())),
        thinking: std::sync::Arc::new(std::sync::Mutex::new("none".to_string())),
        initial: Some(initial),
        approval_policy: std::sync::Arc::new(crate::turns::ApprovalPolicy::safe(&cwd)),
        agent_coordinator: None,
        max_tool_rounds: 8,
        tool_loop_rounds: 8,
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        context_windows: crate::turns::ContextWindows::default(),
        coordination: crate::config::CoordinationMode::Orchestrate,
        swarm: crate::config::SwarmLimits::default(),
        delegate_client: false,
    })
    .await
    .unwrap_or_else(|error| panic!("manager: {error:?}"));
    let parent = manager
        .create_with_client(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
            Some(cwd.clone()),
            crate::turns::ClientOffer::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("parent: {error:?}"));
    parent
        .tools
        .register(std::sync::Arc::new(NamedTool("mancer_services")))
        .await
        .unwrap_or_else(|error| panic!("parent tool: {error:?}"));
    let parent_names = parent
        .tools
        .list_specs()
        .await
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();
    assert!(
        parent_names.iter().any(|name| name == "mancer_services"),
        "{parent_names:?}"
    );
    let (_child_id, child) = manager
        .create_agent(
            &crate::plugins::coding::GENERIC,
            Some(cwd.clone()),
            Some(cwd.clone()),
        )
        .await
        .unwrap_or_else(|error| panic!("child: {error:?}"));
    let child_names = child
        .tools
        .list_specs()
        .await
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();
    assert!(
        !child_names.iter().any(|name| name == "mancer_services"),
        "{child_names:?}"
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&sandbox);
}
