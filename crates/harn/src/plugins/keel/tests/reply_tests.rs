use super::*;

#[tokio::test]
async fn an_unverified_reply_names_the_failed_sentence() {
    let plugin = KeelPlugin::ready(Arc::new(Gate { down: false }));
    let mut done = TurnDone {
        user_text: "hi".to_string(),
        assistant_text: "The sky is clear. The count is 17.".to_string(),
    };
    match plugin.on(Hook::AfterModel(&mut done)).await {
        Ok(()) => {}
        Err(err) => panic!("reply was dropped: {}", err.message),
    }
    assert!(
        done.assistant_text
            .starts_with("The sky is clear. The count is 17.")
    );
    assert!(
        done.assistant_text
            .contains("raw_quantity: The count is 17.")
    );
    assert!(!done.assistant_text.contains("Not verified."));
    assert!(!done.assistant_text.contains("raw_quantity: The sky"));
}

#[tokio::test]
async fn a_store_error_blocks_the_reply() {
    let plugin = KeelPlugin::ready(Arc::new(Gate { down: true }));
    let mut done = TurnDone {
        user_text: "hi".to_string(),
        assistant_text: "unverified".to_string(),
    };
    let err = match plugin.on(Hook::AfterModel(&mut done)).await {
        Err(err) => err,
        Ok(()) => panic!("store error was ignored"),
    };
    assert_eq!(err.message, "keel is unavailable");
    assert_eq!(done.assistant_text, "unverified");
}

#[tokio::test]
async fn a_tool_source_is_passed_to_the_reply() {
    let capture = Arc::new(Capture {
        seen: Mutex::new(Vec::new()),
        bodies: Mutex::new(Vec::new()),
    });
    let plugin = KeelPlugin::ready(Arc::clone(&capture) as Arc<dyn Verifier>);
    let args = serde_json::json!({});
    let body = serde_json::json!({"text": "ok"});
    let notice = crate::turns::ToolNotice {
        command_id: "c",
        name: "read",
        point: crate::turns::ToolPoint::Result,
        ok: true,
        error: "",
        arguments: &args,
        result: Some(&body),
    };
    match plugin.on(Hook::Tool(&notice)).await {
        Ok(()) => {}
        Err(err) => panic!("{}", err.message),
    }
    let mut done = TurnDone {
        user_text: "hi".to_string(),
        assistant_text: "The file is present.".to_string(),
    };
    match plugin.on(Hook::AfterModel(&mut done)).await {
        Ok(()) => {}
        Err(err) => panic!("{}", err.message),
    }
    let seen = match capture.seen.lock() {
        Ok(guard) => guard.clone(),
        Err(err) => err.into_inner().clone(),
    };
    assert_eq!(seen, vec!["src_tool".to_string()]);
    let bodies = match capture.bodies.lock() {
        Ok(guard) => guard.clone(),
        Err(err) => err.into_inner().clone(),
    };
    assert_eq!(bodies, vec![serde_json::json!({"text": "ok"})]);
}

#[tokio::test]
async fn a_read_result_keeps_the_path_argument() {
    let capture = Arc::new(Capture {
        seen: Mutex::new(Vec::new()),
        bodies: Mutex::new(Vec::new()),
    });
    let plugin = KeelPlugin::ready(Arc::clone(&capture) as Arc<dyn Verifier>);
    let args = serde_json::json!({"path": "crates/harn/src/turns/hub.rs"});
    let body = serde_json::json!({"ok": true, "text": "fn hub() {}", "start": 400, "lines": 20});
    let notice = crate::turns::ToolNotice {
        command_id: "c",
        name: "read",
        point: crate::turns::ToolPoint::Result,
        ok: true,
        error: "",
        arguments: &args,
        result: Some(&body),
    };
    match plugin.on(Hook::Tool(&notice)).await {
        Ok(()) => {}
        Err(err) => panic!("{}", err.message),
    }
    let bodies = match capture.bodies.lock() {
        Ok(guard) => guard.clone(),
        Err(err) => err.into_inner().clone(),
    };
    assert_eq!(
        bodies[0]["path"],
        serde_json::json!("crates/harn/src/turns/hub.rs")
    );
}

#[tokio::test]
async fn a_verified_child_receipt_reaches_the_parent() {
    let dir = std::env::temp_dir().join(format!(
        "keel-carry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(dir.join(".agents").join("parent"))
        .unwrap_or_else(|error| panic!("dir: {error:?}"));
    std::fs::write(
        dir.join(".agents").join("parent").join("records.json"),
        r#"[{"id":"rec1","parent_id":"parent","child_id":"childconv","label":"scout","profile":"explorer","state":"completed","run_number":1,"current_step":"","result":"done","error":"","created_at":"0","updated_at":"0","delivered":false}]"#,
    )
    .unwrap_or_else(|error| panic!("records: {error:?}"));
    let coordinator = crate::plugins::agents::AgentCoordinator::new(dir);
    let carry = Arc::new(Carry {
        inputs: Mutex::new(Vec::new()),
    });
    let mut root = KeelPlugin::ready(Arc::clone(&carry) as Arc<dyn Verifier>);
    root.agents = Some(coordinator);
    let child = root.bound("childconv");
    let parent = root.bound("parent");
    finish(&child, "child-ok").await;

    let args = serde_json::json!({});
    let body = serde_json::json!({"agents": [{"id": "rec1"}]});
    let notice = crate::turns::ToolNotice {
        command_id: "c",
        name: "agents",
        point: crate::turns::ToolPoint::Result,
        ok: true,
        error: "",
        arguments: &args,
        result: Some(&body),
    };
    match parent.on(Hook::Tool(&notice)).await {
        Ok(()) => {}
        Err(err) => panic!("{}", err.message),
    }
    finish(&parent, "The finding stands.").await;
    assert_eq!(inputs_of(&carry), vec!["src_v_child".to_string()]);

    let later = root.bound("parent");
    let returned = crate::turns::ChildReturnNotice {
        parent_id: "parent",
        child_text: "results",
        child_ids: vec!["childconv".to_string()],
    };
    match later.on(Hook::BeforeSubagentReturn(&returned)).await {
        Ok(()) => {}
        Err(err) => panic!("{}", err.message),
    }
    finish(&later, "The finding still stands.").await;
    assert_eq!(
        inputs_of(&carry),
        vec!["src_v_child".to_string(), "src_v_child".to_string()]
    );

    finish(&child, "reject").await;
    let skipped = root.bound("parent");
    match skipped.on(Hook::BeforeSubagentReturn(&returned)).await {
        Ok(()) => {}
        Err(err) => panic!("missing receipt wedged the turn: {}", err.message),
    }
    finish(&skipped, "No receipt here.").await;
    assert_eq!(inputs_of(&carry).len(), 2);
}

#[tokio::test]
async fn a_model_decider_accepts_a_known_option() {
    let decider = SuperGlueDecider {
        completer: Arc::new(FixedReply {
            text: "{\"option_id\":\"version\"}".to_string(),
        }),
        model: "test-model".to_string(),
    };
    let answer = match decider.choose(&choice()).await {
        Ok(answer) => answer,
        Err(err) => panic!("{err}"),
    };
    assert_eq!(answer.option_id, "version");
    assert_eq!(answer.model_id, "test-model");
}

#[tokio::test]
async fn a_model_decider_fails_closed() {
    let garbage = SuperGlueDecider {
        completer: Arc::new(FixedReply {
            text: "not json".to_string(),
        }),
        model: "test-model".to_string(),
    };
    match garbage.choose(&choice()).await {
        Err(keel::DecideError::Failed) => {}
        Ok(_) => panic!("garbage was accepted"),
        Err(err) => panic!("{err}"),
    }
    let unknown = SuperGlueDecider {
        completer: Arc::new(FixedReply {
            text: "{\"option_id\":\"maybe\"}".to_string(),
        }),
        model: "test-model".to_string(),
    };
    match unknown.choose(&choice()).await {
        Err(keel::DecideError::UnknownOption) => {}
        Ok(_) => panic!("unknown option was accepted"),
        Err(err) => panic!("{err}"),
    }
}

#[test]
fn a_metadata_catalog_does_not_open_keel() {
    let context = crate::turns::PluginContext::from_environment();
    assert!(context.keel.is_idle());
}
