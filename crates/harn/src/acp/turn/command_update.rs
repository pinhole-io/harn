use super::*;

/// A session change ends this turn only for the conversation that changed.
pub(super) fn changed_session_ends_turn(
    conversation_id: &str,
    changed: &v1::SessionChanged,
    session_id: &str,
) -> bool {
    if !conversation_id.is_empty() && conversation_id != session_id {
        return false;
    }
    if conversation_id.is_empty()
        && !changed.session_id.is_empty()
        && changed.session_id != session_id
    {
        return false;
    }
    v1::SessionChangeReason::try_from(changed.reason).is_ok()
}

pub(super) async fn post_compact(
    base_url: &str,
    conversation_id: &str,
    command: &v1::UiCommand,
) -> Result<v1::CommandAck, String> {
    let url = conversation_command_url(base_url, conversation_id)?;
    let token = crate::server::auth::read_bearer().map_err(|err| err.to_string())?;
    let client = reqwest::Client::builder()
        .timeout(COMPACT_TIMEOUT)
        .connect_timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| crate::fault::safe_error(&err))?;
    let response = client
        .post(url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            reqwest::header::CONTENT_TYPE,
            harn_protocol::PROTOBUF_CONTENT_TYPE,
        )
        .body(command.encode_to_vec())
        .send()
        .await
        .map_err(|err| crate::fault::safe_error(&err))?;
    let status = response.status();
    let bytes = read_capped(response).await?;
    if !status.is_success() {
        return Err(rejected(&String::from_utf8_lossy(&bytes)));
    }
    harn_protocol::decode_message::<v1::CommandAck>(&bytes)
        .map_err(|_| "prompt was rejected".to_string())
}

pub(super) fn conversation_command_url(
    base_url: &str,
    conversation_id: &str,
) -> Result<String, String> {
    if conversation_id.is_empty()
        || conversation_id.len() > 128
        || !conversation_id.chars().all(|ch| ch.is_ascii_hexdigit())
    {
        return Err("prompt was rejected".to_string());
    }
    let base = base_url.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://"))
        || base.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("prompt was rejected".to_string());
    }
    let url = reqwest::Url::parse(base).map_err(|_| "prompt was rejected".to_string())?;
    let host = url.host_str().unwrap_or("");
    if !super::super::server::url_host_is_loopback(host) {
        return Err("prompt was rejected".to_string());
    }
    Ok(format!("{base}/v1/conversations/{conversation_id}/command"))
}

pub(super) async fn read_capped(response: reqwest::Response) -> Result<Vec<u8>, String> {
    use futures_util::StreamExt;

    let limit = harn_protocol::MAX_FRAME_LEN;
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err("prompt was rejected".to_string());
    }
    let mut stream = response.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| crate::fault::safe_error(&err))?;
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err("prompt was rejected".to_string());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// A failed turn keeps its reason. `invalid_params` hides that reason on the desk.
pub(crate) fn prompt_failure(message: &str) -> agent_client_protocol::Error {
    let message = message.trim();
    let message = if message.is_empty() {
        "the turn failed"
    } else {
        message
    };
    agent_client_protocol::Error::new(agent_client_protocol::ErrorCode::INTERNAL_ERROR, message)
}

pub(super) fn failure_message(event: &v1::AgentEvent) -> Option<String> {
    let reason = mapping::stop_reason(event)?;
    if reason == StopReason::Cancelled {
        return None;
    }
    match event.event.as_ref()? {
        Event::Error(error) => Some(crate::utilities::fault::sanitize(&error.message)),
        _ => None,
    }
}

pub(super) fn event_command(event: &v1::AgentEvent) -> Option<&str> {
    match event.event.as_ref()? {
        Event::Assistant(value) => Some(value.command_id.as_str()),
        Event::PromptCancelled(value) => Some(value.command_id.as_str()),
        Event::Delta(value) => Some(value.command_id.as_str()),
        Event::Reasoning(value) => Some(value.command_id.as_str()),
        Event::Tool(value) => Some(value.command_id.as_str()),
        Event::InputRequest(value) => Some(value.command_id.as_str()),
        Event::ClientRequest(value) => Some(value.command_id.as_str()),
        Event::Error(value) => Some(value.command_id.as_str()),
        _ => None,
    }
}

pub(super) const MAX_STREAMED_TAIL: usize = 256 * 1024;

impl StreamState {
    pub(super) fn record_delta(&mut self, text: &str) {
        self.streamed_text.push_str(text);
        if self.streamed_text.len() > MAX_STREAMED_TAIL {
            let mut boundary = self.streamed_text.len() - MAX_STREAMED_TAIL;
            while boundary < self.streamed_text.len()
                && !self.streamed_text.is_char_boundary(boundary)
            {
                boundary += 1;
            }
            self.streamed_text.drain(..boundary);
        }
    }

    pub(super) fn record_tool(&mut self, tool: &v1::ToolEvent) {
        if tool.owner.is_empty() && !tool.call_id.starts_with("agent-") {
            self.streamed_text.clear();
        }
    }

    pub(super) fn missing_assistant_text<'a>(
        &self,
        assistant: &'a v1::Assistant,
    ) -> Option<&'a str> {
        let trimmed = assistant.text.trim();
        if trimmed.is_empty() || self.streamed_text.trim_end().ends_with(trimmed) {
            return None;
        }
        Some(&assistant.text)
    }
}

pub(super) async fn emit(
    cx: &Conn,
    choices: &Choices,
    session_id: &str,
    event: &v1::AgentEvent,
    stream_state: &mut StreamState,
) -> Result<(), TurnFault> {
    let updates = match event.event.as_ref() {
        Some(Event::Delta(delta)) => {
            stream_state.record_delta(&delta.text);
            vec![chunk(
                SessionUpdate::AgentMessageChunk,
                &delta.text,
                &delta.command_id,
            )]
        }
        Some(Event::Reasoning(reasoning)) => {
            vec![chunk(
                SessionUpdate::AgentThoughtChunk,
                &reasoning.text,
                &reasoning.command_id,
            )]
        }
        Some(Event::Assistant(assistant)) => {
            let mut updates = Vec::new();
            if let Some(text) = stream_state.missing_assistant_text(assistant) {
                updates.push(chunk(
                    SessionUpdate::AgentMessageChunk,
                    text,
                    &assistant.command_id,
                ));
            }
            updates.extend(usage_updates(choices, session_id, assistant).await);
            updates
        }
        Some(Event::Tool(tool)) => {
            stream_state.record_tool(tool);
            tool_updates(tool)
        }
        Some(Event::SubAgentUpdate(update)) => {
            subagent_update(update, &mut stream_state.seen_agents)
        }
        _ => Vec::new(),
    };
    for update in updates {
        cx.send_notification(SessionNotification::new(sid(session_id), update))
            .map_err(|_| detail("session update failed"))?;
    }
    Ok(())
}

pub(super) fn chunk(
    kind: fn(ContentChunk) -> SessionUpdate,
    text: &str,
    message_id: &str,
) -> SessionUpdate {
    let mut chunk = ContentChunk::new(mapping::text_block(text));
    if !message_id.is_empty() {
        chunk = chunk.message_id(MessageId::new(message_id.to_string()));
    }
    kind(chunk)
}

pub(super) async fn usage_updates(
    choices: &Choices,
    session_id: &str,
    assistant: &v1::Assistant,
) -> Vec<SessionUpdate> {
    let Some(used) = assistant.prompt_tokens else {
        return Vec::new();
    };
    let Some(size) = choices.context_window(session_id).await else {
        return Vec::new();
    };
    vec![SessionUpdate::UsageUpdate(mapping::usage_update(
        u64::from(used),
        size,
        Some(used),
        assistant.cached_tokens,
    ))]
}

pub(super) async fn publish_title(cx: &Conn, choices: &Choices, session_id: &str, text: &str) {
    if choices.has_title(session_id) {
        return;
    }
    let Some(title) = first_line(text) else {
        return;
    };
    let sent = cx.send_notification(SessionNotification::new(
        sid(session_id),
        SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().title(title)),
    ));
    if sent.is_ok() {
        choices.mark_titled(session_id);
    }
}

pub(super) fn first_line(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    let title: String = line.trim().chars().take(80).collect();
    if title.is_empty() { None } else { Some(title) }
}

pub(super) fn tool_updates(tool: &v1::ToolEvent) -> Vec<SessionUpdate> {
    let mut updates = Vec::new();
    match mapping::tool_update(tool) {
        ToolUpdate::Call(call) => updates.push(SessionUpdate::ToolCall(call)),
        ToolUpdate::Update(update) => updates.push(SessionUpdate::ToolCallUpdate(update)),
    }
    if let Some(plan) = mapping::plan_from_result(
        &tool.name,
        &tool.arguments,
        &tool.result,
        tool.ok,
        tool.phase,
    ) {
        updates.push(SessionUpdate::Plan(plan));
    }
    updates
}

pub(super) fn subagent_update(
    update: &v1::SubAgentUpdate,
    seen: &mut HashSet<String>,
) -> Vec<SessionUpdate> {
    let Some(summary) = update.summary.as_ref() else {
        return Vec::new();
    };
    let id = format!("agent-{}", summary.id);
    let card = mapping::subagent_card(summary);
    if seen.insert(id.clone()) {
        let mut call = ToolCall::new(id, card.title)
            .kind(ToolKind::Other)
            .status(card.status);
        if !card.content.is_empty() {
            call = call.content(card.content);
        }
        vec![SessionUpdate::ToolCall(call)]
    } else {
        let mut fields = agent_client_protocol::v1::schema::ToolCallUpdateFields::new()
            .status(card.status)
            .title(card.title);
        if !card.content.is_empty() {
            fields = fields.content(card.content);
        }
        vec![SessionUpdate::ToolCallUpdate(
            agent_client_protocol::v1::schema::ToolCallUpdate::new(id, fields),
        )]
    }
}

pub(crate) async fn publish_commands(cx: &Conn, base_url: &str, session_id: &str) {
    let mut commands = vec![
        AvailableCommand::new("compact", "Summarize this conversation"),
        AvailableCommand::new("fork", "Fork this conversation"),
        AvailableCommand::new("branch", "Branch this conversation"),
        AvailableCommand::new("new", "Start an empty conversation"),
    ];
    if let Ok(skills) = crate::client::fetch_skill_list(base_url).await {
        for skill in skills.skills {
            commands.push(AvailableCommand::new(skill.id, skill.description));
        }
    }
    let _ = cx.send_notification(SessionNotification::new(
        sid(session_id),
        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
    ));
}

pub(super) fn submit_command(
    command_id: &str,
    text: &str,
    images: Vec<v1::ImageAttachment>,
) -> v1::UiCommand {
    command::ui(
        command_id,
        v1::ui_command::Command::Submit(v1::Submit {
            text: text.to_string(),
            unattended: false,
            images,
        }),
    )
}
