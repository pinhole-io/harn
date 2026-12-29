use super::*;

#[test]
fn a_task_without_worktree_uses_the_top_level_worktree() {
    let task = json!({
        "label": "api",
        "role": "implementer",
        "objective": "Add the route.",
        "context": "The route is missing.",
        "scope": ["src"],
        "output_format": "Markdown",
        "definition_of_done": "The route exists.",
        "dependency": "independent",
        "depends_on": []
    });
    let briefs = swarm_briefs(
        &json!({"action": "spawn", "worktree": "auth", "tasks": [task.clone()]}),
        16,
        &harn_lua::PolicySpec::default(),
    )
    .unwrap_or_else(|error| panic!("inherited worktree: {error:?}"));
    assert_eq!(
        briefs[0].worktree,
        crate::plugins::agents::swarm::WorktreeMode::Named("auth".to_string())
    );
    let mut own = task;
    own["worktree"] = json!("isolated");
    let briefs = swarm_briefs(
        &json!({"action": "spawn", "worktree": "auth", "tasks": [own]}),
        16,
        &harn_lua::PolicySpec::default(),
    )
    .unwrap_or_else(|error| panic!("task worktree: {error:?}"));
    assert_eq!(
        briefs[0].worktree,
        crate::plugins::agents::swarm::WorktreeMode::Isolated
    );
    let description = agents_description(16, true);
    assert!(description.contains("A task that omits `worktree` uses the top-level `worktree`."));
}

#[tokio::test]
async fn orchestrate_wait_status_and_list_include_task_status_branch_and_merged() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-agents-status-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    coordinator
        .configure(
            crate::config::CoordinationMode::Orchestrate,
            crate::config::SwarmLimits::default(),
            root.clone(),
        )
        .await;

    let parent = "parent";
    let mut run = super::super::super::swarm::new_run("run-1".to_string(), "fix it");
    let impl_brief = super::super::super::swarm::parse_brief(&json!({
        "label": "Implement fixes",
        "role": "implementer",
        "objective": "Fix it.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Diff",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("impl brief: {error:?}"));
    let mut impl_task = super::super::super::swarm::new_task("task-impl".to_string(), impl_brief);
    impl_task.status = super::super::super::swarm::TaskStatus::AwaitingVerify;
    impl_task.agent_id = "agent-impl".to_string();
    impl_task.branch = "harn/task-impl".to_string();

    let rev_brief = super::super::super::swarm::parse_brief(&json!({
        "label": "Review fixes",
        "role": "reviewer",
        "objective": "Review it.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Verdict",
        "definition_of_done": "Verdict posted"
    }))
    .unwrap_or_else(|error| panic!("rev brief: {error:?}"));
    let mut rev_task = super::super::super::swarm::new_task("task-rev".to_string(), rev_brief);
    rev_task.status = super::super::super::swarm::TaskStatus::Verified;
    rev_task.agent_id = "agent-rev".to_string();

    run.tasks.push(impl_task);
    run.tasks.push(rev_task);
    let dir = super::super::super::swarm::run_dir(&root, parent, "run-1");
    super::super::super::swarm::save_run(&dir, &run)
        .unwrap_or_else(|error| panic!("save run: {error:?}"));
    super::super::super::swarm::set_open_run(&root, parent, "run-1")
        .unwrap_or_else(|error| panic!("set open run: {error:?}"));
    super::super::super::coordinator::seed_records_for_test(
        &root,
        parent,
        &[
            completed_record(parent, "agent-impl", "Implement fixes"),
            completed_record(parent, "agent-rev", "Review fixes"),
        ],
    )
    .unwrap_or_else(|error| panic!("seed records: {error:?}"));

    let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
    let waited = tool
        .call(json!({"action": "wait", "id": "agent-impl"}))
        .await
        .unwrap_or_else(|error| panic!("wait: {error:?}"));
    assert_eq!(waited["task_status"], "awaiting_verify");
    assert_eq!(waited["branch"], "harn/task-impl");
    assert_eq!(waited["merged"], false);

    let rev_status = tool
        .call(json!({"action": "status", "id": "agent-rev"}))
        .await
        .unwrap_or_else(|error| panic!("status rev: {error:?}"));
    assert!(rev_status.get("finished").is_none(), "{rev_status}");
    assert_eq!(rev_status["task_status"], "verified");
    assert_eq!(rev_status["branch"], "");
    assert_eq!(rev_status["merged"], false);

    let impl_status = tool
        .call(json!({"action": "status", "id": "agent-impl"}))
        .await
        .unwrap_or_else(|error| panic!("status impl: {error:?}"));
    assert!(impl_status.get("finished").is_none(), "{impl_status}");
    assert_eq!(impl_status["task_status"], "awaiting_verify");
    assert_eq!(impl_status["branch"], "harn/task-impl");
    assert_eq!(impl_status["merged"], false);

    let repeat_status = tool
        .call(json!({"action": "status", "id": "agent-impl"}))
        .await
        .unwrap_or_else(|error| panic!("repeat status: {error:?}"));
    assert_eq!(repeat_status["finished"], true);

    run.merged.push("harn/task-impl".to_string());
    super::super::super::swarm::save_run(&dir, &run)
        .unwrap_or_else(|error| panic!("save merged: {error:?}"));

    let list_tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
    let listed = list_tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list: {error:?}"));
    let items = listed.as_array().unwrap_or_else(|| panic!("list array"));
    assert_eq!(items.len(), 2);
    let listed_impl = items
        .iter()
        .find(|item| item["id"] == "agent-impl")
        .unwrap_or_else(|| panic!("listed impl"));
    assert_eq!(listed_impl["task_status"], "awaiting_verify");
    assert_eq!(listed_impl["branch"], "harn/task-impl");
    assert_eq!(listed_impl["merged"], true);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn status_reports_a_task_that_has_not_started() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-agents-pending-status-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root.clone());
    coordinator
        .configure(
            crate::config::CoordinationMode::Orchestrate,
            crate::config::SwarmLimits::default(),
            root.clone(),
        )
        .await;
    let parent = "parent";
    let mut run = super::super::super::swarm::new_run("run-1".to_string(), "review");
    let brief = super::super::super::swarm::parse_brief(&review_brief("queued-review", "reviewer"))
        .unwrap_or_else(|error| panic!("brief: {error:?}"));
    run.tasks.push(super::super::super::swarm::new_task(
        "task-q".to_string(),
        brief,
    ));
    super::super::super::swarm::save_run(
        &super::super::super::swarm::run_dir(&root, parent, "run-1"),
        &run,
    )
    .unwrap_or_else(|error| panic!("save run: {error:?}"));
    super::super::super::swarm::set_open_run(&root, parent, "run-1")
        .unwrap_or_else(|error| panic!("set open run: {error:?}"));
    let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
    for id in ["task-q", "queued-review"] {
        let status = tool
            .call(json!({"action": "status", "id": id}))
            .await
            .unwrap_or_else(|error| panic!("status {id}: {error:?}"));
        assert_eq!(status["task_id"], "task-q", "{status}");
        assert_eq!(status["task_status"], "pending", "{status}");
    }
    assert!(
        tool.call(json!({"action": "status", "id": "nobody"}))
            .await
            .is_err()
    );
    let _ = std::fs::remove_dir_all(&root);
}
