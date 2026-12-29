use super::*;

#[tokio::test]
async fn lead_graph_wait_returns_handoff_without_blocking() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-agents-handoff-{stamp}"));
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
    let mut running = completed_record(parent, "agent-run", "Implement");
    running.state = super::super::super::coordinator::AgentState::Running;
    running.result.clear();
    super::super::super::coordinator::seed_records_for_test(&root, parent, &[running])
        .unwrap_or_else(|error| panic!("seed: {error:?}"));
    let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());

    let guard = coordinator.enter_lead_graph(parent);
    let waited = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        tool.call(json!({"action": "wait", "id": "agent-run"})),
    )
    .await
    .unwrap_or_else(|error| panic!("wait must not block: {error:?}"))
    .unwrap_or_else(|error| panic!("wait: {error:?}"));
    assert_eq!(waited["handoff"], true);
    assert_eq!(waited["ok"], true);
    let listed = tool
        .call(json!({"action": "list"}))
        .await
        .unwrap_or_else(|error| panic!("list: {error:?}"));
    assert!(listed.is_array(), "{listed}");
    assert_eq!(listed[0]["id"], "agent-run");
    let status = tool
        .call(json!({"action": "status", "id": "agent-run"}))
        .await
        .unwrap_or_else(|error| panic!("status: {error:?}"));
    assert_eq!(status["id"], "agent-run");
    drop(guard);

    super::super::super::coordinator::seed_records_for_test(
        &root,
        parent,
        &[completed_record(parent, "agent-run", "Implement")],
    )
    .unwrap_or_else(|error| panic!("seed done: {error:?}"));
    let finished = tool
        .call(json!({"action": "wait", "id": "agent-run"}))
        .await
        .unwrap_or_else(|error| panic!("blocking wait: {error:?}"));
    assert_eq!(finished["id"], "agent-run");
    assert!(finished.get("handoff").is_none(), "{finished}");
    let _ = std::fs::remove_dir_all(&root);
}
