use super::serve_server::{LastCallUsage, mcp_server};
use super::*;

pub(super) async fn create_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: NewSessionRequest,
) -> Result<NewSessionResponse, AcpError> {
    let system = client_system_prompt(request.system_prompt.as_ref())?;
    let body = create_body(bridge, &request.cwd, &request.mcp_servers, system)?;
    let id = crate::client::create_conversation_body(&bridge.base_url, &body)
        .await
        .map_err(AcpError::Client)?;
    bridge.choices.store_mode(&id, "ask");
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    let options = bridge.choices.session_options(&id).await;
    publish_usage(bridge, cx, &id, LastCallUsage::default()).await;
    Ok(NewSessionResponse::new(SessionId::new(id.clone()))
        .modes(modes(bridge.choices.mode_name(&id)))
        .config_options(options))
}

pub(super) async fn load_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: LoadSessionRequest,
) -> Result<LoadSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    let system = client_system_prompt(request.system_prompt.as_ref())?;
    let body = create_body(bridge, &request.cwd, &request.mcp_servers, system)?;
    crate::client::attach_conversation_client(&bridge.base_url, &id, &body)
        .await
        .map_err(AcpError::Client)?;
    let snapshot = crate::client::fetch_conversation(&bridge.base_url, &id)
        .await
        .map_err(AcpError::Client)?;
    let entries = snapshot
        .transcript
        .as_ref()
        .map(|transcript| transcript.entries.as_slice())
        .unwrap_or(&[]);
    if snapshot
        .summary
        .as_ref()
        .is_some_and(|summary| !summary.preview.is_empty())
    {
        bridge.choices.mark_titled(&id);
    }
    for update in replay::replay(entries, client_compacts(bridge)) {
        cx.send_notification(SessionNotification::new(
            SessionId::new(id.as_str()),
            update,
        ))
        .map_err(AcpError::Protocol)?;
    }
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    let leaf_id = snapshot
        .transcript
        .as_ref()
        .map(|transcript| transcript.leaf_id.as_str())
        .unwrap_or("");
    bridge.choices.restore(&id, entries, leaf_id).await;
    let options = bridge.choices.session_options(&id).await;
    publish_usage(bridge, cx, &id, last_call_usage(entries)).await;
    Ok(LoadSessionResponse::new()
        .modes(modes(bridge.choices.mode_name(&id)))
        .config_options(options))
}

pub(super) async fn resume_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: ResumeSessionRequest,
) -> Result<ResumeSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    let system = client_system_prompt(request.system_prompt.as_ref())?;
    let body = create_body(bridge, &request.cwd, &request.mcp_servers, system)?;
    crate::client::attach_conversation_client(&bridge.base_url, &id, &body)
        .await
        .map_err(AcpError::Client)?;
    let mut last = LastCallUsage::default();
    if let Ok(snapshot) = crate::client::fetch_conversation(&bridge.base_url, &id).await {
        if snapshot
            .summary
            .as_ref()
            .is_some_and(|summary| !summary.preview.is_empty())
        {
            bridge.choices.mark_titled(&id);
        }
        if let Some(transcript) = snapshot.transcript.as_ref() {
            last = last_call_usage(&transcript.entries);
            bridge
                .choices
                .restore(&id, &transcript.entries, &transcript.leaf_id)
                .await;
        }
    }
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    let options = bridge.choices.session_options(&id).await;
    publish_usage(bridge, cx, &id, last).await;
    Ok(ResumeSessionResponse::new()
        .modes(modes(bridge.choices.mode_name(&id)))
        .config_options(options))
}

pub(super) async fn publish_usage(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    session_id: &str,
    last: LastCallUsage,
) {
    let Some(size) = bridge.choices.context_window(session_id).await else {
        return;
    };
    if size == 0 {
        return;
    }
    let _ = cx.send_notification(SessionNotification::new(
        SessionId::new(session_id),
        SessionUpdate::UsageUpdate(super::super::mapping::usage_update(
            last.used,
            size,
            last.prompt,
            last.cached,
        )),
    ));
}

pub(super) fn last_call_usage(entries: &[v1::SessionEntry]) -> LastCallUsage {
    entries
        .iter()
        .rev()
        .find_map(|entry| match entry.body.as_ref() {
            Some(Body::Assistant(assistant)) => {
                assistant.prompt_tokens.map(|prompt| LastCallUsage {
                    used: u64::from(prompt),
                    prompt: Some(prompt),
                    cached: assistant.cached_tokens,
                })
            }
            _ => None,
        })
        .unwrap_or_default()
}

pub(super) async fn delete_session(
    bridge: &Bridge,
    request: DeleteSessionRequest,
) -> Result<DeleteSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    crate::client::delete_conversation(&bridge.base_url, &id)
        .await
        .map_err(AcpError::Client)?;
    bridge.choices.forget(&id);
    Ok(DeleteSessionResponse::new())
}

pub(super) async fn close_session(
    bridge: &Bridge,
    request: CloseSessionRequest,
) -> Result<CloseSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    let ack =
        crate::client::post_conversation_command(&bridge.base_url, &id, &command::cancel_command())
            .await
            .map_err(AcpError::Client)?;
    if !ack.accepted && ack.error != "no turn" {
        return Err(ack_error("session close was rejected", &ack.error));
    }
    bridge.choices.forget(&id);
    Ok(CloseSessionResponse::new())
}

pub(super) fn client_compacts(bridge: &Bridge) -> bool {
    bridge.client.lock().ok().is_some_and(|caps| {
        caps.session
            .as_ref()
            .is_some_and(|session| session.compaction.is_some())
    })
}

pub(super) async fn list_sessions(
    bridge: &Bridge,
    request: ListSessionsRequest,
) -> Result<ListSessionsResponse, AcpError> {
    let list = crate::client::list_conversations(&bridge.base_url, false)
        .await
        .map_err(AcpError::Client)?;
    let cwd = request.cwd.map(|path| path.to_string_lossy().into_owned());
    let sessions = list
        .conversations
        .into_iter()
        .filter(|summary| cwd.as_ref().is_none_or(|cwd| summary.cwd == *cwd))
        .map(|summary| {
            SessionInfo::new(SessionId::new(summary.id), PathBuf::from(summary.cwd))
                .title(if summary.preview.is_empty() {
                    None
                } else {
                    Some(summary.preview)
                })
                .updated_at(if summary.updated_at.is_empty() {
                    None
                } else {
                    Some(summary.updated_at)
                })
        })
        .collect();
    Ok(ListSessionsResponse::new(sessions))
}

pub(super) async fn set_option(
    bridge: &Bridge,
    request: &SetSessionConfigOptionRequest,
) -> Result<Vec<SessionConfigOption>, AcpError> {
    let value = request
        .value
        .as_value_id()
        .map(|id| id.0.to_string())
        .ok_or_else(|| acp_error("config value is invalid"))?;
    let config_id = request.config_id.0.as_ref();
    let command = if config_id == "model" {
        command::model_command(&value)
    } else if config_id == "thinking" {
        command::thinking_command(&value)
    } else {
        return Err(acp_error("config option is unknown"));
    };
    let ack = crate::client::post_conversation_command(
        &bridge.base_url,
        request.session_id.0.as_ref(),
        &command,
    )
    .await
    .map_err(AcpError::Client)?;
    if !ack.accepted {
        return Err(ack_error("config update was rejected", &ack.error));
    }
    let session = request.session_id.0.as_ref();
    bridge.choices.store(session, config_id, value).await;
    Ok(bridge.choices.session_options(session).await)
}

pub(super) fn client_system_prompt(
    prompt: Option<&agent_client_protocol::v1::schema::SystemPrompt>,
) -> Result<String, AcpError> {
    let Some(prompt) = prompt else {
        return Ok(String::new());
    };
    if !matches!(
        prompt.mode,
        agent_client_protocol::v1::schema::SystemPromptMode::Append
    ) {
        return Err(acp_error("system prompt mode is unsupported"));
    }
    if prompt.content.is_empty() {
        return Err(acp_error("system prompt is empty"));
    }
    let mut parts = Vec::new();
    for block in &prompt.content {
        let agent_client_protocol::v1::schema::ContentBlock::Text(text) = block else {
            return Err(acp_error("system prompt block is not text"));
        };
        parts.push(text.text.as_str());
    }
    Ok(parts.join("\n\n"))
}

pub(super) fn create_body(
    bridge: &Bridge,
    cwd: &std::path::Path,
    servers: &[agent_client_protocol::v1::schema::McpServer],
    system_prompt: String,
) -> Result<harn_protocol::v1::CreateConversation, AcpError> {
    let caps = bridge
        .client
        .lock()
        .map_err(|_| acp_error("client capabilities are unavailable"))?;
    Ok(harn_protocol::v1::CreateConversation {
        visibility: harn_protocol::v1::ConversationVisibility::User as i32,
        workspace: cwd.to_string_lossy().into_owned(),
        client_capabilities: Some(harn_protocol::v1::AcpClientCapabilities {
            fs_read: caps.fs.read_text_file,
            fs_write: caps.fs.write_text_file,
            terminal: caps.terminal,
            elicitation: caps.elicitation.is_some(),
        }),
        mcp_servers: servers.iter().filter_map(mcp_server).collect(),
        system_prompt,
    })
}

pub(super) fn modes(current: &str) -> SessionModeState {
    SessionModeState::new(
        agent_client_protocol::v1::schema::SessionModeId::new(current),
        vec![
            SessionMode::new("ask", "Ask"),
            SessionMode::new("trusted", "Trusted"),
        ],
    )
}
