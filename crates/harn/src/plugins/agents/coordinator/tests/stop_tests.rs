use super::*;

#[tokio::test]
async fn wait_until_settled_stops_when_only_blocked_dependent_implementer_is_pending() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-stage-settle-{stamp}"));
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));

    let coordinator = AgentCoordinator::new(sessions.clone());
    let parent = "parent-stage";
    let run_id = "run-stage";
    let dir = run_dir(&sessions, parent, run_id);

    let a_brief = swarm::parse_brief(&serde_json::json!({
        "label": "a",
        "role": "implementer",
        "objective": "Task a",
        "context": "Use the known task facts.",
        "scope": ["a"],
        "output_format": "Diff",
        "definition_of_done": "Done"
    }))
    .unwrap_or_else(|error| panic!("a: {error:?}"));
    let b_brief = swarm::parse_brief(&serde_json::json!({
        "label": "b",
        "role": "implementer",
        "objective": "Task b",
        "context": "Use the known task facts.",
        "scope": ["b"],
        "output_format": "Diff",
        "definition_of_done": "Done"
    }))
    .unwrap_or_else(|error| panic!("b: {error:?}"));
    let c_brief = swarm::parse_brief(&serde_json::json!({
        "label": "c",
        "role": "implementer",
        "objective": "Task c",
        "context": "Use the known task facts.",
        "scope": ["c"],
        "output_format": "Diff",
        "definition_of_done": "Done",
        "dependency": "dependent",
        "depends_on": ["a", "b"]
    }))
    .unwrap_or_else(|error| panic!("c: {error:?}"));
    let mut run = new_run(run_id.to_string(), "fanin");
    let mut a = new_task("a".to_string(), a_brief);
    a.status = TaskStatus::AwaitingVerify;
    a.branch = "harn/a".to_string();
    a.worktree = "/tmp/wt-a".to_string();
    let mut b = new_task("b".to_string(), b_brief);
    b.status = TaskStatus::Verified;
    b.branch = "harn/b".to_string();
    b.worktree = "/tmp/wt-b".to_string();
    let c = new_task("c".to_string(), c_brief);
    run.tasks.push(a);
    run.tasks.push(b);
    run.tasks.push(c);

    assert!(inherited_worktree(&run, Role::Implementer, &["a".to_string()]).is_none());
    assert_eq!(
        inherited_worktree(&run, Role::Tester, &["a".to_string()]),
        Some((PathBuf::from("/tmp/wt-a"), "harn/a".to_string()))
    );
    assert_eq!(
        dep_branches(&run, &run.tasks[2]),
        vec!["harn/a".to_string(), "harn/b".to_string()]
    );

    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let wait_cancel = CancellationToken::new();
    let settled = tokio::time::timeout(
        Duration::from_secs(2),
        coordinator.wait_until_settled(
            parent,
            &["a".to_string(), "b".to_string(), "c".to_string()],
            &wait_cancel,
        ),
    )
    .await
    .unwrap_or_else(|error| {
        panic!("stage should settle without waiting on blocked dependent: {error:?}")
    })
    .unwrap_or_else(|error| panic!("ok: {error:?}"));
    assert!(settled.is_some());

    let _ = fs::remove_dir_all(&root);
}
