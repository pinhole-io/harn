use super::core_event::{client_prompt, event_stream};
use super::frame::{error_frame_for, parse_include_internal};
use super::*;

pub(super) async fn conversations(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Response {
    let include_internal = match parse_include_internal(query.as_deref()) {
        Ok(value) => value,
        Err(()) => return text(StatusCode::BAD_REQUEST, "invalid include_internal"),
    };
    match state.conversations.list(include_internal).await {
        Ok(list) => protobuf(list.encode_to_vec()),
        Err(err) => conversation_error(err),
    }
}

pub(super) async fn create_conversation(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = if body.is_empty() {
        v1::CreateConversation {
            visibility: v1::ConversationVisibility::User as i32,
            ..Default::default()
        }
    } else {
        match decode_message::<v1::CreateConversation>(&body) {
            Ok(request) => request,
            Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
        }
    };
    let visibility = match request.visibility {
        value if value == v1::ConversationVisibility::Internal as i32 => {
            crate::plugins::sessions::ConversationVisibility::Internal
        }
        value if value == v1::ConversationVisibility::User as i32 || value == 0 => {
            crate::plugins::sessions::ConversationVisibility::User
        }
        _ => return text(StatusCode::BAD_REQUEST, "invalid visibility"),
    };
    let workspace = if request.workspace.is_empty() {
        None
    } else {
        let raw = request.workspace.clone();
        match tokio::task::spawn_blocking(move || crate::turns::validate_workspace(&raw)).await {
            Ok(Ok(path)) => Some(path),
            Ok(Err(reason)) => return text(StatusCode::BAD_REQUEST, reason),
            Err(_) => return text(StatusCode::BAD_REQUEST, "invalid workspace"),
        }
    };
    let mcp = match crate::plugins::mcp::parse_servers(&request.mcp_servers) {
        Ok(servers) => servers,
        Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
    };
    let caps = request.client_capabilities.unwrap_or_default();
    let offer = crate::turns::ClientOffer {
        fs_read: caps.fs_read,
        fs_write: caps.fs_write,
        terminal: caps.terminal,
        elicitation: caps.elicitation,
        mcp,
        external_host: request.client_capabilities.is_some(),
        system_prompt: match client_prompt(&request.system_prompt) {
            Ok(text) => text,
            Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
        },
    };
    let runtime = match state
        .conversations
        .create_with_client(
            visibility,
            crate::plugins::sessions::ConversationOrigin::User,
            workspace,
            offer,
        )
        .await
    {
        Ok(runtime) => runtime,
        Err(err) => return conversation_error(err),
    };
    let Some(snapshot) = runtime.snapshot().await else {
        return text(
            StatusCode::INTERNAL_SERVER_ERROR,
            "conversation unavailable",
        );
    };
    protobuf(
        v1::ConversationRef {
            id: snapshot.id,
            visibility: if snapshot.visibility == v1::ConversationVisibility::Internal as i32 {
                v1::ConversationVisibility::Internal as i32
            } else {
                v1::ConversationVisibility::User as i32
            },
            origin: v1::ConversationOrigin::User as i32,
        }
        .encode_to_vec(),
    )
}

pub(super) async fn attach_client(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::CreateConversation>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let mcp = match crate::plugins::mcp::parse_servers(&request.mcp_servers) {
        Ok(servers) => servers,
        Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
    };
    let caps = request.client_capabilities.unwrap_or_default();
    let offer = crate::turns::ClientOffer {
        fs_read: caps.fs_read,
        fs_write: caps.fs_write,
        terminal: caps.terminal,
        elicitation: caps.elicitation,
        mcp,
        external_host: request.client_capabilities.is_some(),
        system_prompt: match client_prompt(&request.system_prompt) {
            Ok(text) => text,
            Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
        },
    };
    match state
        .conversations
        .open_with_client(&conversation_id, offer)
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

pub(super) async fn clear_conversations(State(state): State<AppState>) -> Response {
    match state.conversations.clear_user().await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

pub(super) async fn delete_conversation(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.conversations.delete(&conversation_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

pub(super) async fn conversation_view(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.conversations.snapshot(&conversation_id).await {
        Ok(snapshot) => protobuf(snapshot.encode_to_vec()),
        Err(err) => conversation_error(err),
    }
}

pub(super) async fn focus_conversation(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.conversations.focus(&conversation_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

pub(super) async fn conversation_events(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if !header_matches(&headers, header::ACCEPT, EVENT_STREAM_CONTENT_TYPE) {
        return text(StatusCode::NOT_ACCEPTABLE, ACCEPT_REQUIRED);
    }
    let Ok(after) = parse_after(query.as_deref()) else {
        return text(StatusCode::BAD_REQUEST, INVALID_AFTER);
    };
    let Some(permit) = SubscriberPermit::acquire(&state.subscribers) else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "too many streams");
    };
    let subscription = match state.conversations.subscribe(&conversation_id, after).await {
        Ok(subscription) => subscription,
        Err(err) => return conversation_error(err),
    };
    let gap = if subscription.gap {
        match error_frame_for(EVENT_GAP, &conversation_id) {
            Ok(frame) => Some(frame),
            Err(()) => return text(StatusCode::INTERNAL_SERVER_ERROR, ENCODE_FAILED),
        }
    } else {
        None
    };
    let body = Body::from_stream(event_stream(
        subscription,
        gap,
        after,
        state.shutdown.clone(),
        conversation_id,
        permit,
    ));
    ([(header::CONTENT_TYPE, EVENT_STREAM_CONTENT_TYPE)], body).into_response()
}

pub(super) async fn conversation_command(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let mut command = match decode_message::<UiCommand>(&body) {
        Ok(command) => command,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    if !crate::turns::valid_conversation_id(&conversation_id) {
        return text(StatusCode::BAD_REQUEST, "invalid conversation id");
    }
    command.conversation_id = conversation_id.clone();
    if let Some(v1::ui_command::Command::Fork(fork)) = &command.command {
        if !crate::server::log::valid_command_id(&command.command_id)
            || !crate::server::log::valid_token(&command.source)
            || (!fork.entry_id.is_empty() && !crate::server::log::valid_token(&fork.entry_id))
        {
            return text(StatusCode::BAD_REQUEST, INVALID_FIELD);
        }
        if fork.entry_id.len() > 128 {
            return text(StatusCode::BAD_REQUEST, "invalid entry id");
        }
        let target = (!fork.entry_id.is_empty()).then_some(fork.entry_id.as_str());
        return match state
            .conversations
            .fork(&conversation_id, target, &command.command_id)
            .await
        {
            Ok(ack) => protobuf(ack.encode_to_vec()),
            Err(err) => conversation_error(err),
        };
    }
    match state.conversations.handle(&conversation_id, command).await {
        Ok(CommandOutcome::Ack(mut ack)) => {
            ack.conversation_id = conversation_id;
            protobuf(ack.encode_to_vec())
        }
        Ok(CommandOutcome::BadRequest(reason)) => text(StatusCode::BAD_REQUEST, reason),
        Err(err) => conversation_error(err),
    }
}

pub(super) fn conversation_error(error: crate::turns::ConversationManagerError) -> Response {
    let status = match error {
        crate::turns::ConversationManagerError::Disabled => StatusCode::NOT_FOUND,
        crate::turns::ConversationManagerError::NotFound => StatusCode::NOT_FOUND,
        crate::turns::ConversationManagerError::Capacity => StatusCode::SERVICE_UNAVAILABLE,
        crate::turns::ConversationManagerError::Busy => StatusCode::CONFLICT,
        crate::turns::ConversationManagerError::Build => StatusCode::SERVICE_UNAVAILABLE,
        crate::turns::ConversationManagerError::Invalid => StatusCode::BAD_REQUEST,
    };
    text(status, error.message())
}
