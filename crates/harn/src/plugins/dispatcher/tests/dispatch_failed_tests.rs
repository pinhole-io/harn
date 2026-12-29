use super::*;

#[tokio::test]
async fn immediate_dispatch_creates_a_visible_conversation() {
    let root = temp_root("immediate");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let calls = Arc::new(AtomicUsize::new(0));
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::clone(&calls),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }

    let mut immediate = request("immediate");
    immediate.wake_at_ms = None;
    let view = match coordinator.dispatch(immediate).await {
        Ok(view) => view,
        Err(error) => panic!("dispatch: {}", error.message()),
    };
    assert_eq!(view.status, JobStatus::Completed);
    assert_eq!(view.reply.as_deref(), Some("done"));
    let conversation_id = view.last_conversation_id.clone().unwrap_or_default();
    assert!(!conversation_id.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let conversations = match state.conversations.list(false).await {
        Ok(conversations) => conversations,
        Err(error) => panic!("list conversations: {}", error.message()),
    };
    let conversation = match conversations
        .conversations
        .iter()
        .find(|conversation| conversation.id == conversation_id)
    {
        Some(conversation) => conversation,
        None => panic!("dispatcher conversation is missing"),
    };
    assert_eq!(
        conversation.origin,
        harn_protocol::v1::ConversationOrigin::Dispatcher as i32
    );

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_route_accepts_json_and_starts_work() {
    let root = temp_root("route");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }
    let app = super::super::route::router(Arc::clone(&coordinator)).with_state(state.clone());
    let request = match Request::builder()
        .method("POST")
        .uri("/v1/dispatch")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({
                "id": "route",
                "prompt": "Run from HTTP."
            })
            .to_string(),
        )) {
        Ok(request) => request,
        Err(error) => panic!("request: {error}"),
    };
    let response = match app.oneshot(request).await {
        Ok(response) => response,
        Err(error) => match error {},
    };
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = match response.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) => panic!("response body: {error}"),
    };
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => panic!("response JSON: {error}"),
    };
    assert_eq!(
        value.get("id").and_then(serde_json::Value::as_str),
        Some("route")
    );
    let _ = wait_for_completion(&coordinator, "route").await;

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn failed_start_leaves_the_coordinator_unavailable() {
    let root = temp_root("start-fail");
    let store = root.join(".dispatcher");
    if let Err(error) = fs::create_dir_all(&store) {
        panic!("store directory: {error}");
    }
    if let Err(error) = fs::write(store.join("jobs.json"), b"{") {
        panic!("store file: {error}");
    }
    let coordinator = DispatcherCoordinator::new(root.clone());
    assert!(matches!(
        coordinator.start(std::sync::Weak::new()).await,
        Err(DispatchError::Store)
    ));
    assert!(matches!(
        coordinator.dispatch(request("after-fail")).await,
        Err(DispatchError::Unavailable)
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn dispatcher_origin_is_detected_from_the_session_store() {
    let root = temp_root("origin");
    let mut session = crate::plugins::sessions::Session::disk_with_origin(
        &root,
        "/work",
        crate::plugins::sessions::ConversationVisibility::User,
        crate::plugins::sessions::ConversationOrigin::Dispatcher,
    );
    if let Err(error) = session.persist_header() {
        panic!("persist header: {error}");
    }
    let coordinator = DispatcherCoordinator::new(root.clone());
    assert!(coordinator.conversation_is_dispatcher(session.id()));
    assert!(!coordinator.conversation_is_dispatcher("missing"));
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_failed_one_shot_is_stored_on_the_child_session() {
    let root = temp_root("failed-shot");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(FailReply),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }
    let mut immediate = request("failed-shot");
    immediate.wake_at_ms = None;
    let view = match coordinator.dispatch(immediate).await {
        Ok(view) => view,
        Err(error) => panic!("dispatch: {}", error.message()),
    };
    assert_eq!(view.status, JobStatus::Failed);
    assert_eq!(view.last_error.as_deref(), Some("model down"));
    let conversation_id = view.last_conversation_id.clone().unwrap_or_default();
    let runtime = match state.conversations.runtime(&conversation_id).await {
        Ok(runtime) => runtime,
        Err(_) => panic!("child runtime"),
    };
    let snapshot = runtime.snapshot().await.unwrap_or_default();
    let stored = snapshot.entries.iter().any(|entry| {
        matches!(
            &entry.body,
            Some(harn_protocol::v1::session_entry::Body::Failure(failure))
                if failure.text == "model down"
        )
    });
    assert!(stored);

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}
