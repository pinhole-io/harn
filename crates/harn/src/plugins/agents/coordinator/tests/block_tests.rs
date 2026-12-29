use super::*;

#[tokio::test]
async fn a_finished_run_does_not_block_the_next_turn() {
    let root = std::env::temp_dir().join(format!(
        "harn-swarm-fresh-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    let parent = "parent";
    let mut old = new_run("old-run".to_string(), "old request");
    old.status = swarm::RunStatus::Stopped;
    save_run(&run_dir(&root, parent, "old-run"), &old)
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&root, parent, "old-run").unwrap_or_else(|error| panic!("current: {error:?}"));

    let summary = coordinator
        .begin_turn(parent, "turn-1", "review the crate")
        .await
        .unwrap_or_else(|error| panic!("begin: {error:?}"));
    assert!(summary.contains("Active"));
    let run_id = open_run_id(&root, parent).unwrap_or_else(|| panic!("open"));
    assert_ne!(run_id, "old-run");
    let run = load_run(&run_dir(&root, parent, &run_id)).unwrap_or_else(|| panic!("run"));
    assert_eq!(run.status, swarm::RunStatus::Active);
    assert_eq!(run.request, "review the crate");
    let old = load_run(&run_dir(&root, parent, "old-run")).unwrap_or_else(|| panic!("old"));
    assert_eq!(old.status, swarm::RunStatus::Stopped);

    let mut parked = run.clone();
    let mut blocker = new_task("not-ready".to_string(), explorer_brief("blocker"));
    blocker.status = TaskStatus::Running;
    parked.tasks.push(blocker);
    save_run(&run_dir(&root, parent, &run_id), &parked)
        .unwrap_or_else(|error| panic!("blocker: {error:?}"));
    let spawned = coordinator
        .enqueue(parent, vec![explorer_brief("look")])
        .await
        .unwrap_or_else(|error| panic!("spawn: {error:?}"));
    assert_eq!(spawned.len(), 1);

    let mut run = load_run(&run_dir(&root, parent, &run_id)).unwrap_or_else(|| panic!("run"));
    run.status = swarm::RunStatus::Stopped;
    run.report = "Stopped: run step cap.".to_string();
    save_run(&run_dir(&root, parent, &run_id), &run)
        .unwrap_or_else(|error| panic!("stop: {error:?}"));
    assert_eq!(
        coordinator
            .enqueue(parent, vec![explorer_brief("again")])
            .await,
        Err("swarm run is stopped: run step cap")
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_verified_run_accepts_the_next_wave() {
    let root = std::env::temp_dir().join(format!(
        "harn-swarm-next-wave-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    let parent = "parent";
    let mut run = new_run("run".to_string(), "commit and push");
    run.status = swarm::RunStatus::Done;
    run.report = "Verified.".to_string();
    // Keep the predecessor open so this manager-less enqueue stays pending.
    let mut task = new_task("not-ready".to_string(), explorer_brief("git"));
    task.status = swarm::TaskStatus::Running;
    run.tasks.push(task);
    save_run(&run_dir(&root, parent, "run"), &run)
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&root, parent, "run").unwrap_or_else(|error| panic!("current: {error:?}"));

    let spawned = coordinator
        .enqueue(parent, vec![explorer_brief("audit")])
        .await
        .unwrap_or_else(|error| panic!("next wave: {error:?}"));
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0]["label"], "audit");
    let run = load_run(&run_dir(&root, parent, "run")).unwrap_or_else(|| panic!("run"));
    assert_eq!(run.status, swarm::RunStatus::Active);
    assert_eq!(run.tasks.len(), 2);
    assert_eq!(run.tasks[1].brief.label, "audit");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_live_label_does_not_block_the_other_brief() {
    let root = std::env::temp_dir().join(format!(
        "harn-swarm-live-label-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    let parent = "parent";
    let mut run = new_run("run".to_string(), "commit and push");
    let mut live = new_task("verify".to_string(), explorer_brief("Verify suites"));
    live.status = swarm::TaskStatus::Running;
    let mut failed = new_task("review".to_string(), explorer_brief("Review diff"));
    failed.status = swarm::TaskStatus::Failed;
    run.tasks.push(live);
    run.tasks.push(failed);
    save_run(&run_dir(&root, parent, "run"), &run)
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&root, parent, "run").unwrap_or_else(|error| panic!("current: {error:?}"));

    let spawned = coordinator
        .enqueue(
            parent,
            vec![
                explorer_brief("Verify suites"),
                waiting_brief("Review diff", "verify"),
            ],
        )
        .await
        .unwrap_or_else(|error| panic!("replacement: {error:?}"));
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0]["label"], "Review diff");
    assert_eq!(spawned[0]["status"], "pending");
    let run = load_run(&run_dir(&root, parent, "run")).unwrap_or_else(|| panic!("run"));
    assert_eq!(run.tasks.len(), 3);
    assert_eq!(run.tasks[0].id, "verify");
    assert_eq!(run.tasks[0].status, swarm::TaskStatus::Running);
    assert_eq!(run.tasks[2].brief.label, "Review diff");
    assert_eq!(run.tasks[2].brief.depends_on, vec!["verify"]);
    assert_eq!(run.tasks[2].status, swarm::TaskStatus::Pending);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn new_does_not_interrupt_a_live_agent() {
    let root = std::env::temp_dir().join(format!(
        "harn-swarm-recover-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let parent = "aa11";
    let record = AgentRecord {
        id: "agent".to_string(),
        parent_id: parent.to_string(),
        child_id: "child".to_string(),
        label: "Verify suites".to_string(),
        profile: AgentProfile::Generic,
        state: AgentState::Running,
        run_number: 1,
        current_step: "running".to_string(),
        result: String::new(),
        error: String::new(),
        created_at: "0".to_string(),
        updated_at: "0".to_string(),
        delivered: false,
    };
    save_records(&root, parent, &[record]).unwrap_or_else(|error| panic!("save: {error:?}"));

    let coordinator = AgentCoordinator::new(root.clone());
    let kept = load_records(&root, parent);
    assert_eq!(kept[0].state, AgentState::Running);

    coordinator.recover_interrupted();
    let recovered = load_records(&root, parent);
    assert_eq!(recovered[0].state, AgentState::Interrupted);
    let _ = fs::remove_dir_all(&root);
}
