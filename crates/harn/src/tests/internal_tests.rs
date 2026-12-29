use super::*;

#[tokio::test]
async fn conversation_routes_isolate_internal_work_and_events() {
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

    let (status, _) = call(&app, get("/v1/conversations/not-valid")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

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
    let user = must(
        harn_protocol::v1::ConversationRef::decode(body.as_slice()),
        "user conversation",
    );

    let (status, body) = call(
        &app,
        post(
            "/v1/conversations",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            harn_protocol::v1::CreateConversation {
                visibility: harn_protocol::v1::ConversationVisibility::Internal as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let internal = must(
        harn_protocol::v1::ConversationRef::decode(body.as_slice()),
        "internal conversation",
    );
    assert_ne!(user.id, internal.id);

    let (status, body) = call(&app, get("/v1/conversations")).await;
    assert_eq!(status, StatusCode::OK);
    let visible = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "conversation list",
    );
    assert!(visible.conversations.iter().any(|item| item.id == user.id));
    assert!(
        !visible
            .conversations
            .iter()
            .any(|item| item.id == internal.id)
    );

    let (status, body) = call(&app, get("/v1/conversations?include_internal=true")).await;
    assert_eq!(status, StatusCode::OK);
    let all = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "all conversations",
    );
    assert!(all.conversations.iter().any(|item| item.id == internal.id));

    let event_path = format!("/v1/conversations/{}/events?after=0", user.id);
    let response = match app.clone().oneshot(events(&event_path)).await {
        Ok(response) => response,
        Err(err) => match err {},
    };
    assert_eq!(response.status(), StatusCode::OK);
    let mut event_body = response.into_body();
    let command_path = format!("/v1/conversations/{}/command", user.id);
    let (status, ack_body) = call(
        &app,
        post(
            &command_path,
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            submit_command("conversation-submit", "internal route", "tui").encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(ack_body.as_slice()), "conversation ack");
    assert!(ack.accepted, "{}", ack.error);
    assert_eq!(ack.conversation_id, user.id);

    let payload = read_payload(&mut event_body).await;
    let envelope = must(
        harn_protocol::v1::AgentEventEnvelope::decode(payload.as_slice()),
        "conversation event",
    );
    assert_eq!(envelope.conversation_id, user.id);

    let snapshot_path = format!("/v1/conversations/{}", user.id);
    let mut source_entry = None;
    for _ in 0..100 {
        let (status, body) = call(&app, get(&snapshot_path)).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = must(
            harn_protocol::v1::ConversationSnapshot::decode(body.as_slice()),
            "conversation snapshot",
        );
        assert!(snapshot.last_event_seq > 0);
        assert_eq!(
            snapshot
                .summary
                .as_ref()
                .map(|summary| summary.preview.as_str()),
            Some("internal route")
        );
        if let Some(entry) = snapshot
            .transcript
            .as_ref()
            .and_then(|transcript| transcript.entries.first())
        {
            source_entry = Some(entry.id.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let source_entry = match source_entry {
        Some(entry) => entry,
        None => panic!("conversation did not commit"),
    };
    let fork_command_path = format!("/v1/conversations/{}/command", user.id);
    let (status, body) = call(
        &app,
        post(
            &fork_command_path,
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            fork_command("fork-1", &source_entry, "tui").encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fork_ack = must(CommandAck::decode(body.as_slice()), "fork ack");
    assert!(fork_ack.accepted, "{}", fork_ack.error);
    assert_ne!(fork_ack.conversation_id, user.id);
    let fork_snapshot_path = format!("/v1/conversations/{}", fork_ack.conversation_id);
    let (status, body) = call(&app, get(&fork_snapshot_path)).await;
    assert_eq!(status, StatusCode::OK);
    let forked = must(
        harn_protocol::v1::ConversationSnapshot::decode(body.as_slice()),
        "forked snapshot",
    );
    assert_eq!(
        forked
            .transcript
            .as_ref()
            .map(|transcript| transcript.entries.len()),
        Some(1)
    );

    for _ in 0..100 {
        let (status, body) = call(&app, get(&snapshot_path)).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = must(
            harn_protocol::v1::ConversationSnapshot::decode(body.as_slice()),
            "conversation state",
        );
        if snapshot.turn_state == harn_protocol::v1::ConversationTurnState::Idle as i32 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let (status, _) = call(&app, delete("/v1/conversations")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(&app, get("/v1/conversations")).await;
    assert_eq!(status, StatusCode::OK);
    let visible = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "cleared conversation list",
    );
    assert!(visible.conversations.is_empty());
    let (status, body) = call(&app, get("/v1/conversations?include_internal=true")).await;
    assert_eq!(status, StatusCode::OK);
    let all = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "internal conversation list",
    );
    assert!(all.conversations.iter().any(|item| item.id == internal.id));
}

#[tokio::test]
async fn disabled_sessions_have_no_route_and_reject_commands() {
    let app = app().await;
    let (status, _) = call(&app, get("/v1/session")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, get("/v1/conversations")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let command = new_session_command("new-1", "cli");
    let (status, body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            command.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(body.as_slice()), "ack");
    assert!(!ack.accepted);
    assert_eq!(ack.error, "sessions plugin is disabled");
}
