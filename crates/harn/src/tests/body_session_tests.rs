use super::*;

#[tokio::test]
async fn http_health_bad_body_idempotent_ack_and_replay() {
    let app = app().await;

    let (status, body) = call(&app, get("/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, br#"{"ok":true}"#);

    let (status, info_body) = call(&app, get("/v1/info")).await;
    assert_eq!(status, StatusCode::OK);
    let info = must(ServerInfo::decode(info_body.as_slice()), "info");
    assert_eq!(info.last_event_seq, 1);

    let (status, _) = call(&app, post("/v1/command", "text/plain", vec![1, 2, 3])).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let (status, text) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            vec![0xff, 0xff, 0xff],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text, b"invalid protobuf");

    let unknown = UiCommand {
        command_id: "u1".to_string(),
        source: String::new(),
        conversation_id: String::new(),
        command: None,
    };
    let (status, ack_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            unknown.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(ack_body.as_slice()), "ack");
    assert!(!ack.accepted);
    assert_eq!(ack.error, "unknown command");
    assert_eq!(ack.event_seq, 1);

    let hello = hello_command("same", "harn", "0.1.0", "cli");
    let (status, first_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            hello.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let first = must(CommandAck::decode(first_body.as_slice()), "first");
    let (status, second_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            hello.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let second = must(CommandAck::decode(second_body.as_slice()), "second");
    assert_eq!(first, second);
    assert!(first.accepted);
    assert_eq!(first.event_seq, 2);

    let (status, info_body) = call(&app, get("/v1/info")).await;
    assert_eq!(status, StatusCode::OK);
    let info = must(ServerInfo::decode(info_body.as_slice()), "info after");
    assert_eq!(info.last_event_seq, 2);

    let response = match app.clone().oneshot(events("/v1/events?after=1")).await {
        Ok(response) => response,
        Err(err) => match err {},
    };
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let payload = read_payload(&mut body).await;
    let envelope = must(
        harn_protocol::v1::AgentEventEnvelope::decode(payload.as_slice()),
        "replay",
    );
    assert_eq!(envelope.event_seq, 2);
    assert_eq!(envelope.source, "cli");

    let _ = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            harn_protocol::ping_command("live", "1", "cli").encode_to_vec(),
        ),
    )
    .await;
    let payload = read_payload(&mut body).await;
    let envelope = must(
        harn_protocol::v1::AgentEventEnvelope::decode(payload.as_slice()),
        "live",
    );
    assert_eq!(envelope.event_seq, 3);
    assert_eq!(envelope.source, "cli");
}

#[tokio::test]
async fn events_require_accept_and_oversize_body_is_rejected() {
    let app = app().await;
    let (status, _) = call(&app, get("/v1/events")).await;
    assert_eq!(status, StatusCode::NOT_ACCEPTABLE);

    let huge = vec![0u8; harn_protocol::MAX_FRAME_LEN + 1];
    let (status, _) = call(
        &app,
        post("/v1/command", harn_protocol::PROTOBUF_CONTENT_TYPE, huge),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn submit_lands_in_the_session_snapshot() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        Arc::clone(&model),
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    let app = router(state);
    let mut command = submit_command("c1", "note", "cli");
    let Some(harn_protocol::v1::ui_command::Command::Submit(submit)) = command.command.as_mut()
    else {
        panic!("submit command missing");
    };
    submit.images.push(harn_protocol::v1::ImageAttachment {
        data: match base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
        ) {
            Ok(data) => data,
            Err(err) => panic!("test image: {err}"),
        },
        media_type: "image/png".to_string(),
        filename: "test.png".to_string(),
    });
    let (status, ack_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            command.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(ack_body.as_slice()), "ack");
    assert!(ack.accepted, "{}", ack.error);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let (status, body) = call(&app, get("/v1/session")).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = must(SessionSnapshot::decode(body.as_slice()), "session");
        let texts: Vec<&str> = snapshot
            .entries
            .iter()
            .filter_map(|entry| match entry.body.as_ref() {
                Some(harn_protocol::v1::session_entry::Body::User(user)) => {
                    Some(user.text.as_str())
                }
                Some(harn_protocol::v1::session_entry::Body::Assistant(reply)) => {
                    Some(reply.text.as_str())
                }
                _ => None,
            })
            .collect();
        let has_image = snapshot.entries.iter().any(|entry| {
            matches!(
                entry.body.as_ref(),
                Some(harn_protocol::v1::session_entry::Body::User(user))
                    if user.images.len() == 1
                        && user.images[0].filename == "test.png"
            )
        });
        if texts == ["note", "hello"] && has_image {
            return;
        }
        if tokio::time::Instant::now() > deadline {
            panic!("session entries: {texts:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn conversation_focus_notifies_the_previous_runtime() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let focus_losses = Arc::new(AtomicUsize::new(0));
    let state = match boot_with(
        Arc::new(Echo),
        vec![
            Arc::new(Sessions::memory("test")),
            Arc::new(FocusCounter(Arc::clone(&focus_losses))),
        ],
        model,
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    let app = router(state);

    let mut ids = Vec::new();
    for _ in 0..2 {
        let (status, body) = call(
            &app,
            post(
                "/v1/conversations",
                harn_protocol::PROTOBUF_CONTENT_TYPE,
                harn_protocol::v1::CreateConversation {
                    visibility: harn_protocol::v1::ConversationVisibility::User as i32,
                    ..Default::default()
                }
                .encode_to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        ids.push(
            must(
                harn_protocol::v1::ConversationRef::decode(body.as_slice()),
                "user conversation",
            )
            .id,
        );
    }

    let first = format!("/v1/conversations/{}/focus", ids[0]);
    let second = format!("/v1/conversations/{}/focus", ids[1]);
    let (status, _) = call(&app, put(&first, "application/octet-stream", Vec::new())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(focus_losses.load(Ordering::SeqCst), 0);

    let (status, _) = call(&app, put(&second, "application/octet-stream", Vec::new())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(focus_losses.load(Ordering::SeqCst), 1);

    let (status, _) = call(&app, put(&second, "application/octet-stream", Vec::new())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(focus_losses.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn selected_model_becomes_the_default_for_new_conversations() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        model,
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let first = match state
        .conversations
        .create(crate::plugins::sessions::ConversationVisibility::User)
        .await
    {
        Ok(runtime) => runtime,
        Err(error) => panic!("create first conversation: {error:?}"),
    };
    let (first_id, _) = first.session_ids().await;
    let outcome = match state
        .conversations
        .handle(
            &first_id,
            set_model_command("model-1", "openrouter:deepseek/test", "tui"),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => panic!("set model: {error:?}"),
    };
    match outcome {
        CommandOutcome::Ack(ack) => assert!(ack.accepted, "{}", ack.error),
        CommandOutcome::BadRequest(error) => panic!("set model: {error}"),
    }
    assert_eq!(
        state.conversations.default_model(),
        "openrouter:deepseek/test"
    );

    let second = match state
        .conversations
        .create(crate::plugins::sessions::ConversationVisibility::User)
        .await
    {
        Ok(runtime) => runtime,
        Err(error) => panic!("create second conversation: {error:?}"),
    };
    assert_eq!(second.current_model(), "openrouter:deepseek/test");
}

#[tokio::test]
async fn info_reports_sessions_enabled_when_sessions_plugin_is_active() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        model,
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let app = router(state);
    let (status, info_body) = call(&app, get("/v1/info")).await;
    assert_eq!(status, StatusCode::OK);
    let info = must(ServerInfo::decode(info_body.as_slice()), "info");
    assert!(info.sessions_enabled);
    assert!(!info.session_id.is_empty());
}
