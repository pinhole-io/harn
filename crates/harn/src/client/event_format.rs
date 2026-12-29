use super::post::stream_client;
use super::types::ReadStop;
use super::*;

/// Read one event with a sequence greater than `after`.
///
/// Returns `None` when Ctrl-C arrives before an event.
pub async fn consume_event(base_url: &str, after: u64) -> Result<Option<String>, ClientError> {
    tracing::debug!(path = "/v1/events", after, "client request");
    read_events(base_url, after, ReadStop::One)
        .await
        .inspect_err(|err| log_client_failure("/v1/events", err))
}

/// Read one event from an explicit conversation stream.
pub async fn consume_conversation_event(
    base_url: &str,
    conversation_id: &str,
    after: u64,
) -> Result<Option<String>, ClientError> {
    let mut live = EventStream::open_conversation(base_url, conversation_id, after).await?;
    loop {
        let Some(events) = live.next_batch().await? else {
            return Ok(None);
        };
        if let Some(event) = events.first() {
            return Ok(Some(format_envelope(event)));
        }
    }
}

/// Print events after `after`, then follow the live stream until Ctrl-C.
pub async fn follow_events(base_url: &str, after: u64) -> Result<(), ClientError> {
    tracing::debug!(path = "/v1/events", after, "client request");
    read_events(base_url, after, ReadStop::Follow)
        .await
        .inspect_err(|err| log_client_failure("/v1/events", err))?;
    Ok(())
}

pub(super) async fn read_events(
    base_url: &str,
    after: u64,
    stop: ReadStop,
) -> Result<Option<String>, ClientError> {
    let mut live = EventStream::open(base_url, after).await?;
    let mut ctrl_c = std::pin::pin!(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    loop {
        let batch = tokio::select! {
            _ = &mut ctrl_c => return Ok(None),
            batch = live.next_batch() => batch?,
        };
        let Some(events) = batch else {
            return Ok(None);
        };
        for event in events {
            let line = format_envelope(&event);
            match stop {
                ReadStop::One => return Ok(Some(line)),
                ReadStop::Follow => write_line(&line)?,
            }
        }
    }
}

impl EventStream {
    /// Subscribe to events with a sequence greater than `after`.
    pub(crate) async fn open(base_url: &str, after: u64) -> Result<Self, ClientError> {
        let url = endpoint(base_url, &format!("/v1/events?after={after}"))?;
        Self::open_url(url).await
    }

    /// Subscribe to one conversation's event stream.
    pub(crate) async fn open_conversation(
        base_url: &str,
        conversation_id: &str,
        after: u64,
    ) -> Result<Self, ClientError> {
        let url =
            conversation_endpoint(base_url, conversation_id, &format!("/events?after={after}"))?;
        Self::open_url(url).await
    }

    pub(super) async fn open_url(url: String) -> Result<Self, ClientError> {
        let response = stream_client()?
            .get(url)?
            .header("accept", EVENT_STREAM_CONTENT_TYPE)
            .send()
            .await
            .map_err(request_error)?;
        let status = response.status();
        if !status.is_success() {
            let (_status, bytes) = read_limited(response, 4096).await?;
            return Err(status_error(status.as_u16(), &bytes));
        }
        Ok(Self {
            stream: Box::pin(response.bytes_stream()),
            decoder: FrameDecoder::new(),
            idle_timeout: IDLE_EVENT_STREAM_TIMEOUT,
        })
    }

    /// Frames from the next HTTP chunk. `None` means the body ended.
    pub(crate) async fn next_batch(
        &mut self,
    ) -> Result<Option<Vec<AgentEventEnvelope>>, ClientError> {
        loop {
            let next = tokio::time::timeout(self.idle_timeout, self.stream.as_mut().next())
                .await
                .map_err(|_| ClientError::Timeout("idle event stream".to_string()))?;
            let Some(chunk) = next else {
                self.decoder.finish()?;
                return Ok(None);
            };
            let chunk = chunk.map_err(request_error)?;
            let mut events = Vec::new();
            for payload in self.decoder.push(&chunk)? {
                events.push(decode_message(&payload)?);
            }
            if !events.is_empty() {
                return Ok(Some(events));
            }
        }
    }
}

pub(super) fn format_info(info: &ServerInfo) -> String {
    format!(
        "server_id={} version={} last_event_seq={} sessions_enabled={} session_id={} leaf_id={}",
        one_line(&info.server_id),
        one_line(&info.version),
        info.last_event_seq,
        info.sessions_enabled,
        one_line(&info.session_id),
        one_line(&info.leaf_id)
    )
}

pub(super) fn format_ack(ack: &CommandAck) -> String {
    let mut line = format!(
        "command_id={} accepted={} event_seq={}",
        one_line(&ack.command_id),
        ack.accepted,
        ack.event_seq
    );
    if !ack.error.is_empty() {
        line.push_str(" error=");
        line.push_str(&one_line(&ack.error));
    }
    line
}

pub(super) fn format_envelope(envelope: &AgentEventEnvelope) -> String {
    let body = match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Ready(ready)) => format!(
            "ready server_id={} version={}",
            one_line(&ready.server_id),
            one_line(&ready.version)
        ),
        Some(v1::agent_event::Event::Hello(hello)) => format!(
            "hello client={} version={} command_id={}",
            one_line(&hello.client_name),
            one_line(&hello.client_version),
            one_line(&hello.command_id)
        ),
        Some(v1::agent_event::Event::Pong(pong)) => format!(
            "pong nonce={} command_id={}",
            one_line(&pong.nonce),
            one_line(&pong.command_id)
        ),
        Some(v1::agent_event::Event::Error(error)) => {
            format!("error message={}", one_line(&error.message))
        }
        Some(v1::agent_event::Event::UserPrompt(event)) => format!(
            "user text={} command_id={}",
            one_line(&event.text),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Delta(event)) => format!(
            "delta text={} command_id={}",
            one_line(&event.text),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Reasoning(event)) => format!(
            "reasoning bytes={} command_id={}",
            event.text.len(),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Assistant(event)) => format!(
            "assistant text={} command_id={}",
            one_line(&event.text),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Tool(event)) => format!(
            "tool phase={} name={} ok={} command_id={} error={} arguments={}",
            tool_phase(event.phase),
            one_line(&event.name),
            event.ok,
            one_line(&event.command_id),
            one_line(&event.error),
            one_line(&event.arguments)
        ),
        Some(v1::agent_event::Event::InputRequest(event)) => format!(
            "input request_id={} command_id={} prompt={}",
            one_line(&event.request_id),
            one_line(&event.command_id),
            one_line(&event.prompt)
        ),
        Some(v1::agent_event::Event::SessionChanged(event)) => format!(
            "session id={} reason={}",
            one_line(&event.session_id),
            event.reason
        ),
        Some(v1::agent_event::Event::PromptQueued(event)) => format!(
            "prompt queued command_id={} mode={}",
            one_line(&event.command_id),
            event.mode
        ),
        Some(v1::agent_event::Event::PromptStarted(event)) => format!(
            "prompt started command_id={} mode={}",
            one_line(&event.command_id),
            event.mode
        ),
        Some(v1::agent_event::Event::PromptCancelled(event)) => format!(
            "prompt cancelled command_id={}",
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::SubAgentUpdate(event)) => {
            let summary = event.summary.as_ref();
            format!(
                "sub-agent id={} state={} step={}",
                summary.map(|value| one_line(&value.id)).unwrap_or_default(),
                summary.map(|value| value.state).unwrap_or_default(),
                summary
                    .map(|value| one_line(&value.current_step))
                    .unwrap_or_default()
            )
        }
        Some(v1::agent_event::Event::ClientRequest(event)) => format!(
            "client request_id={} command_id={}",
            one_line(&event.request_id),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::User(event)) => {
            let mut line = format!(
                "event name={} command_id={}",
                one_line(&event.name),
                one_line(&event.command_id)
            );
            line.push_str(&format_meta(&event.meta));
            line
        }
        None => "error message=empty event".to_string(),
    };
    format!(
        "seq={} source={} {body}",
        envelope.event_seq,
        one_line(&envelope.source)
    )
}

pub(super) fn tool_phase(phase: i32) -> &'static str {
    match v1::ToolPhase::try_from(phase) {
        Ok(v1::ToolPhase::Call) => "call",
        Ok(v1::ToolPhase::Result) => "result",
        Ok(v1::ToolPhase::Blocked) => "blocked",
        _ => "unspecified",
    }
}

pub(super) fn format_meta(meta: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = meta.keys().collect();
    keys.sort();
    let mut line = String::new();
    for key in keys {
        let Some(value) = meta.get(key) else {
            continue;
        };
        line.push_str(" meta.");
        line.push_str(&one_line(key));
        line.push('=');
        line.push_str(&one_line(value));
    }
    line
}

pub(super) fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub(super) fn write_line(line: &str) -> Result<(), ClientError> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}").map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    out.flush()
        .map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    Ok(())
}
