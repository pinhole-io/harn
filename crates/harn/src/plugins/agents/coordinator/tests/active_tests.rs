use super::*;

#[tokio::test]
async fn a_finished_active_run_opens_a_new_run() {
    let root = std::env::temp_dir().join(format!(
        "harn-swarm-terminal-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    let parent = "parent";
    let mut old = new_run("old-run".to_string(), "old request");
    old.tasks
        .push(new_task("task".to_string(), explorer_brief("look")));
    old.tasks[0].status = swarm::TaskStatus::Failed;
    save_run(&run_dir(&root, parent, "old-run"), &old)
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&root, parent, "old-run").unwrap_or_else(|error| panic!("current: {error:?}"));

    coordinator
        .begin_turn(parent, "turn-2", "review again")
        .await
        .unwrap_or_else(|error| panic!("begin: {error:?}"));
    let run_id = open_run_id(&root, parent).unwrap_or_else(|| panic!("open"));
    assert_ne!(run_id, "old-run");
    let run = load_run(&run_dir(&root, parent, &run_id)).unwrap_or_else(|| panic!("run"));
    assert_eq!(run.status, swarm::RunStatus::Active);
    assert!(run.tasks.is_empty());
    let old = load_run(&run_dir(&root, parent, "old-run")).unwrap_or_else(|| panic!("old"));
    assert_eq!(old.tasks[0].status, swarm::TaskStatus::Failed);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wait_until_settled_cancels_and_drains_active_children_on_stop() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-stop-drain-{stamp}"));
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    let parent = "parent-stop";
    let run_id = "run-stop";
    let dir = run_dir(&sessions, parent, run_id);

    let now = timestamp();
    let record = AgentRecord {
        id: "agent-sibling".to_string(),
        parent_id: parent.to_string(),
        child_id: "child-sibling".to_string(),
        label: "Verify engine".to_string(),
        profile: AgentProfile::Generic,
        state: AgentState::Running,
        run_number: 1,
        current_step: "running tests".to_string(),
        result: String::new(),
        error: String::new(),
        created_at: now.clone(),
        updated_at: now,
        delivered: false,
    };
    save_records(&sessions, parent, std::slice::from_ref(&record))
        .unwrap_or_else(|error| panic!("records: {error:?}"));

    let cancel_token = CancellationToken::new();
    coordinator.active.lock().await.insert(
        record.id.clone(),
        AgentHandle {
            cancel: cancel_token.clone(),
        },
    );

    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "Verify engine",
        "role": "tester",
        "objective": "Run tests",
        "context": "Use the known task facts.",
        "scope": ["tests"],
        "output_format": "Report",
        "definition_of_done": "Exit 0"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run(run_id.to_string(), "test");
    let mut task = new_task("t-sib".to_string(), brief);
    task.status = TaskStatus::Running;
    task.agent_id = record.id.clone();
    run.tasks.push(task);

    let impl_brief = swarm::parse_brief(&serde_json::json!({
        "label": "Engineering core",
        "role": "implementer",
        "objective": "Implement",
        "context": "Use the known task facts.",
        "scope": ["src"],
        "output_format": "Diff",
        "definition_of_done": "Done"
    }))
    .unwrap_or_else(|error| panic!("impl brief: {error:?}"));
    let done_rec = AgentRecord {
        id: "agent-already-returned".to_string(),
        state: AgentState::Running,
        ..record.clone()
    };
    save_records(&sessions, parent, &[record.clone(), done_rec.clone()])
        .unwrap_or_else(|error| panic!("records: {error:?}"));
    let mut done_task = new_task("t-done".to_string(), impl_brief);
    done_task.status = TaskStatus::AwaitingVerify;
    done_task.agent_id = done_rec.id.clone();
    run.tasks.push(done_task);

    run.status = swarm::RunStatus::Stopped;
    run.report = "Stopped: retry cap.".to_string();
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save run: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open run: {error:?}"));

    assert_eq!(
        coordinator.active_run_agent_ids(parent, &run),
        vec![record.id.clone()]
    );

    let coord_bg = Arc::clone(&coordinator);
    let rec_bg = record.clone();
    let token_bg = cancel_token.clone();
    let finisher = tokio::spawn(async move {
        token_bg.cancelled().await;
        coord_bg
            .finish(&rec_bg, AgentState::Cancelled, "", "cancelled")
            .await;
    });

    let wait_cancel = CancellationToken::new();
    let settled = coordinator
        .wait_until_settled(parent, &["t-sib".to_string()], &wait_cancel)
        .await
        .unwrap_or_else(|error| panic!("settled: {error:?}"));
    assert!(settled.is_some());
    assert!(cancel_token.is_cancelled());
    finisher
        .await
        .unwrap_or_else(|error| panic!("finisher: {error:?}"));
    let saved = load_records(&sessions, parent);
    assert_eq!(saved[0].state, AgentState::Cancelled);
    assert_eq!(saved[1].state, AgentState::Running);

    let _ = fs::remove_dir_all(&root);
}
