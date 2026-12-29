use super::*;

#[tokio::test]
async fn enqueue_rejects_an_unknown_dependency() {
    let root = scratch_root("unknown-dep");
    let coordinator = AgentCoordinator::new(root.clone());
    let spawned = coordinator
        .enqueue("parent", vec![waiting_brief("look", "missing")])
        .await;
    assert_eq!(spawned, Err(dependencies::UNKNOWN_DEPENDENCY));
    let run = coordinator.wave_snapshot("parent").await;
    assert!(run.is_none_or(|run| run.tasks.is_empty()));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn enqueue_rejects_a_dependency_cycle() {
    let root = scratch_root("cycle-dep");
    let coordinator = AgentCoordinator::new(root.clone());
    let spawned = coordinator
        .enqueue(
            "parent",
            vec![
                waiting_brief("left", "right"),
                waiting_brief("right", "left"),
            ],
        )
        .await;
    assert_eq!(spawned, Err(dependencies::DEPENDENCY_CYCLE));
    let spawned = coordinator
        .enqueue("parent", vec![waiting_brief("loop", "loop")])
        .await;
    assert_eq!(spawned, Err(dependencies::DEPENDENCY_CYCLE));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn enqueue_stores_the_dependency_task_id() {
    let root = scratch_root("pin-dep");
    let coordinator = AgentCoordinator::new(root.clone());
    seed_blocker(&root, "parent");
    coordinator
        .enqueue("parent", vec![waiting_brief("look", "blocker")])
        .await
        .unwrap_or_else(|error| panic!("spawn: {error:?}"));
    let run = load_run(&run_dir(&root, "parent", "run")).unwrap_or_else(|| panic!("run"));
    assert_eq!(run.tasks[1].brief.depends_on, vec!["not-ready"]);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn graph_text_reads_the_open_run() {
    let root = std::env::temp_dir().join(format!(
        "harn-swarm-graph-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    assert_eq!(coordinator.graph_text("parent").await, "flowchart TD");
    let mut run = new_run("run".to_string(), "compare");
    run.tasks
        .push(new_task("a".to_string(), explorer_brief("look")));
    save_run(&run_dir(&root, "parent", "run"), &run)
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&root, "parent", "run").unwrap_or_else(|error| panic!("current: {error:?}"));
    let chart = coordinator.graph_text("parent").await;
    assert!(chart.contains("n0(\"a · explorer · pending\")"));
    assert!(!chart.contains("Read the crate."));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn finish_keeps_the_last_step() {
    let root = std::env::temp_dir().join(format!(
        "harn-agent-step-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let parent = "parent";
    let record = AgentRecord {
        id: "agent".to_string(),
        parent_id: parent.to_string(),
        child_id: "child".to_string(),
        label: "Read settings".to_string(),
        profile: AgentProfile::Explorer,
        state: AgentState::Running,
        run_number: 1,
        current_step: "running".to_string(),
        result: String::new(),
        error: String::new(),
        created_at: "0".to_string(),
        updated_at: "0".to_string(),
        delivered: false,
    };
    let mut stored = record.clone();
    stored.current_step = "tool: read".to_string();
    save_records(&root, parent, &[stored]).unwrap_or_else(|error| panic!("save: {error:?}"));
    let coordinator = AgentCoordinator::new(root.clone());
    coordinator
        .finish(&record, AgentState::Completed, "done", "")
        .await;
    let saved = load_records(&root, parent);
    assert_eq!(saved[0].current_step, "tool: read");
    assert_eq!(saved[0].state, AgentState::Completed);
    assert_eq!(saved[0].result, "done");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn short_tool_step_does_not_slice_shell_urls_as_paths() {
    let tool = v1::ToolEvent {
        command_id: "child".to_string(),
        name: "shell".to_string(),
        phase: v1::ToolPhase::Call as i32,
        ok: true,
        error: String::new(),
        arguments: r#"{"command":"cargo --config 'patch.\"https://github.com/pinhole-io/superglue\"' clippy --offline --locked --all-targets -- -D warnings"}"#.to_string(),
        call_id: "call-4".to_string(),
        result: String::new(),
        owner: String::new(),
    };
    let step = short_tool_step(&tool);
    assert_eq!(step, "shell cargo clippy");
    assert!(!step.contains("superglue"));
}

#[test]
fn fail_unstarted_preserves_specific_git_error_on_task() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sessions = std::env::temp_dir().join(format!("harn-fail-unstarted-{stamp}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let coordinator = AgentCoordinator::new(sessions.clone());
    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "implementer",
        "role": "implementer",
        "objective": "Fix it.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Diff",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run("run-1".to_string(), "fix");
    run.tasks.push(new_task("t1".to_string(), brief));
    let detail = "git worktree add failed: fatal: already exists";
    let err = coordinator
        .fail_unstarted("p1", "run-1", &mut run, &["t1".to_string()], detail)
        .map_or_else(|error| error, |_| panic!("fails"));
    assert_eq!(err, "git worktree add failed");
    assert_eq!(run.tasks[0].failure, detail);
    let _ = fs::remove_dir_all(&sessions);
}

#[test]
fn fail_unstarted_returns_repository_has_no_commits() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sessions = std::env::temp_dir().join(format!("harn-fail-unborn-{stamp}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let coordinator = AgentCoordinator::new(sessions.clone());
    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "implementer",
        "role": "implementer",
        "objective": "Fix it.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Diff",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run("run-1".to_string(), "fix");
    run.tasks.push(new_task("t1".to_string(), brief));
    let err = coordinator
        .fail_unstarted(
            "p1",
            "run-1",
            &mut run,
            &["t1".to_string()],
            "repository has no commits",
        )
        .map_or_else(|error| error, |_| panic!("fails"));
    assert_eq!(err, "repository has no commits");
    assert_eq!(run.tasks[0].failure, "repository has no commits");
    let _ = fs::remove_dir_all(&sessions);
}
