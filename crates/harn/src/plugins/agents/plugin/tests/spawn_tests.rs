use super::*;

#[tokio::test]
async fn a_closed_review_refuses_another_read_only_spawn() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-agents-review-closed-{stamp}"));
    let workspace = root.join("repo");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&workspace).unwrap_or_else(|error| panic!("repo: {error:?}"));
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workspace)
        .status()
        .unwrap_or_else(|error| panic!("git init: {error:?}"));
    assert!(git.success());
    let coordinator = AgentCoordinator::new(root.clone());
    coordinator
        .configure(
            crate::config::CoordinationMode::Orchestrate,
            crate::config::SwarmLimits::default(),
            workspace.clone(),
        )
        .await;
    let parent = "parent";
    let mut run = super::super::super::swarm::new_run("run-1".to_string(), "review");
    let brief =
        super::super::super::swarm::parse_brief(&review_brief("runtime-review", "reviewer"))
            .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut task = super::super::super::swarm::new_task("task-rev".to_string(), brief);
    task.status = super::super::super::swarm::TaskStatus::Verified;
    task.result = "found a defect\nverdict: reject".to_string();
    run.tasks.push(task);
    run.status = super::super::super::swarm::RunStatus::Done;
    let dir = super::super::super::swarm::run_dir(&root, parent, "run-1");
    super::super::super::swarm::save_run(&dir, &run)
        .unwrap_or_else(|error| panic!("save run: {error:?}"));
    super::super::super::swarm::set_open_run(&root, parent, "run-1")
        .unwrap_or_else(|error| panic!("set open run: {error:?}"));
    coordinator
        .close_review_wave(parent, &["task-rev".to_string()])
        .await;
    assert!(coordinator.review_closed(parent));

    let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
    let refused = tool
        .call(json!({
            "action": "spawn",
            "tasks": [review_brief("second-review", "reviewer")]
        }))
        .await
        .unwrap_or_else(|error| panic!("structured refusal: {error:?}"));
    assert_eq!(refused["ok"], false);
    assert_eq!(
        refused["error"],
        "The review wave is complete. Answer the user from the wave results."
    );

    let mut implementer = review_brief("fix-review", "implementer");
    implementer["dependency"] = json!("dependent");
    implementer["depends_on"] = json!(["task-held"]);
    let mut held = run.clone();
    let held_brief =
        super::super::super::swarm::parse_brief(&review_brief("held-write", "implementer"))
            .unwrap_or_else(|error| panic!("held brief: {error:?}"));
    let mut held_task = super::super::super::swarm::new_task("task-held".to_string(), held_brief);
    held_task.status = super::super::super::swarm::TaskStatus::AwaitingVerify;
    held.tasks.push(held_task);
    super::super::super::swarm::save_run(&dir, &held)
        .unwrap_or_else(|error| panic!("held run: {error:?}"));
    let spawned = tool
        .call(json!({
            "action": "spawn",
            "tasks": [implementer]
        }))
        .await
        .unwrap_or_else(|error| panic!("implementer spawn: {error:?}"));
    assert!(spawned["agents"].is_array(), "{spawned}");
    assert!(!coordinator.review_closed(parent));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn spawn_and_resume_reset_told_guard() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let workspace = std::env::temp_dir().join(format!("harn-agents-reset-ws-{stamp}"));
    let sessions = std::env::temp_dir().join(format!("harn-agents-reset-sess-{stamp}"));
    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&sessions);
    std::fs::create_dir_all(&workspace).unwrap_or_else(|error| panic!("ws: {error:?}"));
    std::fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|error| panic!("ws path: {error:?}"));

    let coordinator = AgentCoordinator::new(sessions.clone());
    coordinator
        .configure(
            crate::config::CoordinationMode::Single,
            crate::config::SwarmLimits::default(),
            workspace.clone(),
        )
        .await;
    let initial =
        crate::plugins::sessions::Conversation::disk(&sessions, &workspace.to_string_lossy());
    let manager = Arc::new(
        crate::turns::ConversationManager::new(crate::turns::ConversationManagerConfig {
            root: sessions.clone(),
            cwd: workspace.to_string_lossy().into_owned(),
            completer: Arc::new(QuietCompleter),
            plugins: Vec::new(),
            model: Arc::new(std::sync::Mutex::new(String::new())),
            thinking: Arc::new(std::sync::Mutex::new(String::new())),
            initial: Some(Arc::new(std::sync::Mutex::new(initial))),
            approval_policy: Arc::new(crate::turns::ApprovalPolicy::safe(&workspace)),
            agent_coordinator: Some(Arc::clone(&coordinator)),
            max_tool_rounds: 4,
            tool_loop_rounds: 4,
            host_bins: harn_sandbox::HostBins::none(),
            shell_host: false,
            context_windows: crate::turns::ContextWindows::new(),
            coordination: crate::config::CoordinationMode::Single,
            swarm: crate::config::SwarmLimits::default(),
            delegate_client: false,
        })
        .await
        .unwrap_or_else(|error| panic!("manager: {error:?}")),
    );
    coordinator.set_manager(Arc::downgrade(&manager)).await;
    let hub = manager
        .create_with_client(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
            Some(workspace.clone()),
            crate::turns::ClientOffer::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("parent: {error:?}"));
    let tool = AgentsTool::new(Arc::clone(&coordinator), hub.conversation_id());

    let first = tool
        .call(json!({
            "action": "spawn",
            "label": "first",
            "profile": "explorer",
            "prompt": "Check files."
        }))
        .await
        .unwrap_or_else(|error| panic!("spawn first: {error:?}"));
    let first_id = first["agents"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"))
        .to_string();

    let listed = tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list 1: {error:?}"));
    assert!(listed.is_array(), "{listed}");
    let repeat = tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list 2: {error:?}"));
    assert_eq!(repeat["finished"], true);

    tool.call(json!({
        "action": "spawn",
        "label": "second",
        "profile": "explorer",
        "prompt": "Check more."
    }))
    .await
    .unwrap_or_else(|error| panic!("spawn second: {error:?}"));
    assert!(!tool.told.load(Ordering::Acquire));
    let after_spawn = tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list after spawn: {error:?}"));
    assert!(after_spawn.is_array(), "{after_spawn}");

    let repeat_again = tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list repeat again: {error:?}"));
    assert_eq!(repeat_again["finished"], true);

    tool.call(json!({
        "action": "resume",
        "id": first_id,
        "prompt": "Check again."
    }))
    .await
    .unwrap_or_else(|error| panic!("resume: {error:?}"));
    assert!(!tool.told.load(Ordering::Acquire));
    let after_resume = tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list after resume: {error:?}"));
    assert!(after_resume.is_array(), "{after_resume}");

    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&sessions);
}
