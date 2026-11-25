use super::Processes;
use crate::turns::TurnPlugin;

#[test]
fn process_plugin_exposes_lifecycle_tools() {
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => panic!("cwd: {error}"),
    };
    let plugin = Processes::with_host_bins(root, harn_sandbox::HostBins::docker());
    let mut names: Vec<String> = plugin.tools().iter().map(|tool| tool.spec().name).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "process_list",
            "process_restart",
            "process_start",
            "process_status",
            "process_stop"
        ]
    );
}

#[tokio::test]
async fn unknown_process_returns_a_bounded_error() {
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => panic!("cwd: {error}"),
    };
    let plugin = Processes::with_host_bins(root, harn_sandbox::HostBins::docker());
    let Some(tool) = plugin
        .tools()
        .into_iter()
        .find(|tool| tool.spec().name == "process_status")
    else {
        panic!("status tool");
    };
    let result = match tool
        .call(serde_json::json!({"process_id": "p-unknown"}))
        .await
    {
        Ok(result) => result,
        Err(error) => panic!("tool result: {error}"),
    };
    assert_eq!(
        result,
        serde_json::json!({"ok": false, "error": "unknown process"})
    );
}

#[tokio::test]
async fn process_list_returns_the_conversation_registry() {
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => panic!("cwd: {error}"),
    };
    let plugin = Processes::with_host_bins(root, harn_sandbox::HostBins::docker());
    let Some(tool) = plugin
        .tools()
        .into_iter()
        .find(|tool| tool.spec().name == "process_list")
    else {
        panic!("list tool");
    };
    let result = match tool.call(serde_json::json!({})).await {
        Ok(result) => result,
        Err(error) => panic!("tool result: {error}"),
    };
    assert_eq!(result, serde_json::json!({"ok": true, "processes": []}));
}

#[tokio::test]
async fn registries_are_isolated_and_lifecycle_calls_are_serialized() {
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => panic!("cwd: {error}"),
    };
    let left = super::registry::ProcessRegistry::new(harn_sandbox::HostBins::docker());
    let right = super::registry::ProcessRegistry::new(harn_sandbox::HostBins::docker());
    let left_id = match left.start(&root, "sleep 30").await {
        Ok((id, _)) => id,
        Err(error) if error == "sandbox unavailable" => return,
        Err(error) => panic!("start left process: {error}"),
    };
    let right_id = match right.start(&root, "sleep 30").await {
        Ok((id, _)) => id,
        Err(error) => panic!("start right process: {error}"),
    };
    assert_eq!(left_id, "p-1");
    assert_eq!(right_id, "p-1");
    let listed = left.list().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, left_id);
    assert_eq!(listed[0].1.status, harn_sandbox::ProcessStatus::Running);

    let (left_stop, left_stop_again) = tokio::join!(left.stop(&left_id), left.stop(&left_id));
    assert_stopped(left_stop, "stop left");
    assert_stopped(left_stop_again, "stop left again");
    assert_stopped(right.stop(&right_id).await, "stop right");

    let restarted = match left.restart(&root, &left_id).await {
        Ok(snapshot) => snapshot,
        Err(error) => panic!("restart left: {error}"),
    };
    assert_eq!(restarted.status, harn_sandbox::ProcessStatus::Running);
    assert_stopped(left.stop(&left_id).await, "stop restarted");
}

#[tokio::test]
async fn registry_enforces_the_process_limit() {
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => panic!("cwd: {error}"),
    };
    let registry = super::registry::ProcessRegistry::new(harn_sandbox::HostBins::docker());
    let mut ids = Vec::new();
    for _ in 0..super::registry::MAX_PROCESSES {
        match registry.start(&root, "sleep 30").await {
            Ok((id, _)) => ids.push(id),
            Err(error) if error == "sandbox unavailable" => return,
            Err(error) => panic!("start process: {error}"),
        }
    }
    assert_eq!(
        registry.start(&root, "sleep 30").await.err().as_deref(),
        Some("process limit reached")
    );
    assert_stopped(registry.stop(&ids[0]).await, "stop one");
    match registry.start(&root, "sleep 30").await {
        Ok((id, _)) => ids.push(id),
        Err(error) => panic!("start after a stopped process: {error}"),
    }
    registry.shutdown().await;
    for id in &ids {
        assert_eq!(
            registry.status(id).await,
            Err("unknown process".to_string())
        );
    }
}

fn assert_stopped(result: Result<harn_sandbox::ProcessSnapshot, String>, label: &str) {
    let snapshot = match result {
        Ok(snapshot) => snapshot,
        Err(error) => panic!("{label}: {error}"),
    };
    assert_eq!(snapshot.status, harn_sandbox::ProcessStatus::Stopped);
}
