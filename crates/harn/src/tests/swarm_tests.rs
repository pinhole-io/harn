use super::*;

#[tokio::test]
async fn core_config_route_persists_swarm_settings() {
    let mut state = match boot_state().await {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let directory = std::env::temp_dir().join(format!(
        "harn-core-swarm-route-{}-{}",
        std::process::id(),
        unique_test_suffix()
    ));
    let path = directory.join("config.toml");
    let store = match crate::config::ConfigFileStore::load(path.clone()) {
        Ok(store) => store,
        Err(error) => panic!("config store: {error}"),
    };
    state.config_store = Some(Arc::new(store));
    let app = router(state);

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    let view = match ConfigView::decode(body.as_slice()) {
        Ok(view) => view,
        Err(error) => panic!("decode config view: {error}"),
    };
    let core = view.core.unwrap_or_else(|| panic!("core settings"));
    assert_eq!(core.coordination.as_deref(), Some("single"));
    assert_eq!(core.max_parallel_agents, Some(3));
    assert_eq!(core.task_retries, Some(crate::config::DEFAULT_TASK_RETRIES));
    assert_eq!(core.max_tool_rounds, Some(50));
    assert_eq!(core.tool_loop_rounds, Some(250));
    assert_eq!(core.delegate_client_capabilities, Some(true));

    let update = CoreConfigUpdate {
        coordination: Some("orchestrate".to_string()),
        max_parallel_agents: Some(4),
        task_retries: Some(1),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("coordination = \"orchestrate\""));
    assert!(text.contains("max_parallel_agents = 4"));
    assert!(text.contains("task_retries = 1"));

    let accepted = CoreConfigUpdate {
        max_parallel_agents: Some(16),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            accepted.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read widened config: {error}"),
    };
    assert!(text.contains("max_parallel_agents = 16"));

    let rounds = CoreConfigUpdate {
        max_tool_rounds: Some(32),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rounds.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read tool-round config: {error}"),
    };
    assert!(text.contains("max_tool_rounds = 32"));

    let loop_rounds = CoreConfigUpdate {
        tool_loop_rounds: Some(16),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            loop_rounds.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read tool-loop config: {error}"),
    };
    assert!(text.contains("tool_loop_rounds = 16"));

    let delegation_off = CoreConfigUpdate {
        delegate_client_capabilities: Some(false),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            delegation_off.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read delegation config: {error}"),
    };
    assert!(text.contains("delegate_client_capabilities = false"));

    let delegation_on = CoreConfigUpdate {
        delegate_client_capabilities: Some(true),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            delegation_on.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read delegation config: {error}"),
    };
    assert!(!text.contains("delegate_client_capabilities"));

    let rejected = CoreConfigUpdate {
        max_parallel_agents: Some(0),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rejected.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let rejected_rounds = CoreConfigUpdate {
        max_tool_rounds: Some(0),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rejected_rounds.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let rejected_loop = CoreConfigUpdate {
        tool_loop_rounds: Some(0),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rejected_loop.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove core swarm route directory: {error}");
    }
}
