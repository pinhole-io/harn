use super::*;

#[tokio::test]
async fn config_route_lists_and_persists_registered_plugin_settings() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let plugin: Arc<dyn TurnPlugin> = Arc::new(Configurable);
    let mut state =
        match boot_with(Arc::new(Echo), vec![plugin], Arc::clone(&model), thinking).await {
            Ok(state) => state,
            Err(error) => panic!("boot configurable plugin: {error}"),
        };
    let directory = std::env::temp_dir().join(format!(
        "harn-config-route-{}-{}",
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
    assert_eq!(view.plugins.len(), 1);
    assert_eq!(view.plugins[0].id, "configurable");
    assert_eq!(view.plugins[0].settings.len(), 1);

    let update = PluginSettingUpdate {
        plugin_id: "configurable".to_string(),
        key: "enabled".to_string(),
        value: Some(PluginSettingValue {
            value: Some(v1::plugin_setting_value::Value::Boolean(true)),
        }),
    };
    let (status, body) = call(
        &app,
        put(
            "/v1/config",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = match ConfigUpdateResult::decode(body.as_slice()) {
        Ok(result) => result,
        Err(error) => panic!("decode config result: {error}"),
    };
    assert!(result.saved);
    assert!(result.restart_required);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("[plugin_settings.configurable]"));
    assert!(text.contains("enabled = true"));

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    let view = match ConfigView::decode(body.as_slice()) {
        Ok(view) => view,
        Err(error) => panic!("decode updated config view: {error}"),
    };
    assert_eq!(
        view.plugins[0].settings[0].source,
        v1::PluginSettingSource::File as i32
    );

    let invalid = PluginSettingUpdate {
        plugin_id: "configurable".to_string(),
        key: "unknown".to_string(),
        value: Some(PluginSettingValue {
            value: Some(v1::plugin_setting_value::Value::Boolean(true)),
        }),
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            invalid.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove config route directory: {error}");
    }
}

#[tokio::test]
async fn plugin_enable_route_rejects_an_unknown_id() {
    let mut state = match boot_state().await {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let mut registry = crate::turns::PluginRegistry::new();
    if let Err(error) = registry.register(Arc::new(ListedPlugin)) {
        panic!("register skills: {}", error.message);
    }
    state.plugin_registry = Arc::new(registry);
    let directory = std::env::temp_dir().join(format!(
        "harn-plugin-enable-route-{}-{}",
        std::process::id(),
        unique_test_suffix()
    ));
    if let Err(error) = std::fs::create_dir_all(&directory) {
        panic!("create plugin enable directory: {error}");
    }
    let path = directory.join("config.toml");
    let store = match crate::config::ConfigFileStore::load(path.clone()) {
        Ok(store) => store,
        Err(error) => panic!("config store: {error}"),
    };
    state.config_store = Some(Arc::new(store));
    let app = router(state);

    let unknown = PluginEnableUpdate {
        plugin_id: "missing".to_string(),
        enabled: true,
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/plugins",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            unknown.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let update = PluginEnableUpdate {
        plugin_id: "skills".to_string(),
        enabled: true,
    };
    let (status, body) = call(
        &app,
        put(
            "/v1/config/plugins",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    if std::env::var("HARN_PLUGINS")
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
    {
        assert_eq!(status, StatusCode::CONFLICT);
    } else {
        assert_eq!(status, StatusCode::OK);
        let result = match ConfigUpdateResult::decode(body.as_slice()) {
            Ok(result) => result,
            Err(error) => panic!("decode config result: {error}"),
        };
        assert!(result.saved);
        assert!(result.restart_required);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read persisted config: {error}"),
        };
        assert!(text.contains("skills"));
        let (status, body) = call(&app, get("/v1/config")).await;
        assert_eq!(status, StatusCode::OK);
        let view = match ConfigView::decode(body.as_slice()) {
            Ok(view) => view,
            Err(error) => panic!("decode config view: {error}"),
        };
        assert_eq!(view.plugins.len(), 1);
        assert!(view.plugins[0].enabled);
    }

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove plugin enable directory: {error}");
    }
}

#[tokio::test]
async fn core_config_route_persists_skip_approvals() {
    let mut state = match boot_state().await {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let directory = std::env::temp_dir().join(format!(
        "harn-core-config-route-{}-{}",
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

    let core = |body: Vec<u8>| match ConfigView::decode(body.as_slice()) {
        Ok(view) => view.core.map(|core| (core.skip_approvals, core.shell_host)),
        Err(error) => panic!("decode config view: {error}"),
    };
    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(core(body), Some((false, false)));

    let update = CoreConfigUpdate {
        skip_approvals: Some(true),
        shell_host: None,
        ..Default::default()
    };
    let (status, body) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = match ConfigUpdateResult::decode(body.as_slice()) {
        Ok(result) => result,
        Err(error) => panic!("decode config result: {error}"),
    };
    assert!(result.saved);
    assert!(result.restart_required);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("skip_approvals = true"));
    assert!(!text.contains("shell_host"));

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(core(body), Some((true, false)));

    let update = CoreConfigUpdate {
        skip_approvals: None,
        shell_host: Some(true),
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
    assert!(text.contains("skip_approvals = true"));
    assert!(text.contains("shell_host = true"));

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(core(body), Some((true, true)));

    let (status, _) = call(
        &app,
        put("/v1/config/core", "application/json", b"{}".to_vec()),
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove core config route directory: {error}");
    }
}
