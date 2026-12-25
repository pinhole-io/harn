//! One ACP prompt. Editor calls live in `editor`.

use std::collections::HashSet;
use std::time::Duration;

use agent_client_protocol::Client;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, ContentChunk, MessageId, SessionInfoUpdate,
    SessionNotification, SessionUpdate, StopReason, ToolCall, ToolKind,
};
use harn_protocol::v1::{self, agent_event::Event};
use prost::Message;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::command::{self, sid};
use super::editor;
use super::mapping::{self, ToolUpdate};
use super::options::Choices;

type Conn = ConnectionTo<Client>;

/// Editor work returns this when `CancelNotification` wins the wait.
pub(super) const TURN_CANCELLED: &str = "turn cancelled";

/// A prompt failure. `Client` keeps the HTTP status. `Detail` is already safe text.
pub(super) enum TurnFault {
    Client(crate::client::ClientError),
    Detail(String),
}

impl From<crate::client::ClientError> for TurnFault {
    fn from(error: crate::client::ClientError) -> Self {
        Self::Client(error)
    }
}

fn detail(message: impl Into<String>) -> TurnFault {
    TurnFault::Detail(message.into())
}

const COMPACT_TIMEOUT: Duration = Duration::from_secs(120);

/// Run one prompt until the turn ends.
pub(crate) async fn run_prompt(
    cx: &Conn,
    base_url: &str,
    choices: &Choices,
    session_id: &str,
    blocks: &[agent_client_protocol::v1::schema::ContentBlock],
    elicitation: bool,
    cancel: &CancellationToken,
) -> Result<StopReason, TurnFault> {
    let (text, images) = mapping::prompt_parts(blocks);
    publish_title(cx, choices, session_id, &text).await;
    let command_id = command::next_id();
    let slash = if images.is_empty() {
        mapping::slash_command(text.trim())
    } else {
        None
    };
    if let Some((name, args)) = slash
        && let Some(command) = builtin_command(&command_id, name, args)
    {
        return finish_builtin(base_url, session_id, name, &command).await;
    }
    let command = if let Some((name, args)) = slash {
        skill_or_submit(&command_id, name, args, base_url).await?
    } else {
        submit_command(&command_id, &text, images)
    };
    // Subscribe before submit. Live deltas are not stored, so a later cursor misses them.
    let after = event_cursor(base_url, session_id).await?;
    let stream = crate::client::EventStream::open_conversation(base_url, session_id, after).await?;
    let ack = crate::client::post_conversation_command(base_url, session_id, &command).await?;
    if !ack.accepted {
        return Err(detail(rejected(&ack.error)));
    }
    follow(
        Follow {
            cx,
            base_url,
            choices,
            session_id,
            command_id: &command_id,
            elicitation,
            cancel,
        },
        stream,
    )
    .await
}

struct Follow<'a> {
    cx: &'a Conn,
    base_url: &'a str,
    choices: &'a Choices,
    session_id: &'a str,
    command_id: &'a str,
    elicitation: bool,
    cancel: &'a CancellationToken,
}

async fn finish_builtin(
    base_url: &str,
    session_id: &str,
    name: &str,
    command: &v1::UiCommand,
) -> Result<StopReason, TurnFault> {
    // Compact, branch, new, and fork finish inside the ack. Their session
    // event is already at `ack.event_seq`, so a later subscribe never sees it.
    let ack = if name == "compact" {
        post_compact(base_url, session_id, command)
            .await
            .map_err(TurnFault::Detail)?
    } else {
        crate::client::post_conversation_command(base_url, session_id, command).await?
    };
    if !ack.accepted {
        return Err(detail(rejected(&ack.error)));
    }
    Ok(StopReason::EndTurn)
}

fn fault_is_cancel(error: &TurnFault) -> bool {
    matches!(error, TurnFault::Detail(text) if text == TURN_CANCELLED)
}

fn rejected(error: &str) -> String {
    if error.is_empty() {
        "prompt was rejected".to_string()
    } else {
        crate::fault::sanitize(error)
    }
}

async fn event_cursor(base_url: &str, session_id: &str) -> Result<u64, TurnFault> {
    let snapshot = crate::client::fetch_conversation(base_url, session_id).await?;
    Ok(snapshot.last_event_seq)
}

fn builtin_command(command_id: &str, name: &str, args: &str) -> Option<v1::UiCommand> {
    let command = match name {
        "compact" => v1::ui_command::Command::Compact(v1::Compact {
            instructions: args.to_string(),
        }),
        "fork" => v1::ui_command::Command::Fork(v1::Fork {
            entry_id: args.to_string(),
        }),
        "branch" => v1::ui_command::Command::Branch(v1::Branch {
            entry_id: args.to_string(),
            summarize: false,
        }),
        "new" => v1::ui_command::Command::NewSession(v1::NewSession {}),
        _ => return None,
    };
    Some(command::ui(command_id, command))
}

async fn skill_or_submit(
    command_id: &str,
    name: &str,
    args: &str,
    base_url: &str,
) -> Result<v1::UiCommand, TurnFault> {
    let skills = crate::client::fetch_skill_list(base_url).await?;
    if skills.skills.iter().any(|skill| skill.id == name) {
        return Ok(command::ui(
            command_id,
            v1::ui_command::Command::InvokeSkill(v1::InvokeSkill {
                id: name.to_string(),
                args: args.to_string(),
            }),
        ));
    }
    Ok(submit_command(
        command_id,
        &format!("/{name} {args}"),
        Vec::new(),
    ))
}

async fn follow(
    turn: Follow<'_>,
    mut stream: crate::client::EventStream,
) -> Result<StopReason, TurnFault> {
    let mut stream_state = StreamState::default();
    let mut pending: JoinSet<Result<(), TurnFault>> = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = turn.cancel.cancelled() => {
                pending.abort_all();
                return Ok(StopReason::Cancelled);
            }
            joined = pending.join_next(), if !pending.is_empty() => {
                match joined {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(err))) if fault_is_cancel(&err) || turn.cancel.is_cancelled() => {
                        pending.abort_all();
                        return Ok(StopReason::Cancelled);
                    }
                    Some(Ok(Err(err))) => {
                        pending.abort_all();
                        return Err(err);
                    }
                    Some(Err(err)) if err.is_cancelled() => {}
                    Some(Err(_)) => {
                        pending.abort_all();
                        return Err(detail("editor answer failed"));
                    }
                    None => {}
                }
            }
            batch = stream.next_batch() => {
                let batch = match batch {
                    Ok(batch) => batch,
                    Err(err) => {
                        pending.abort_all();
                        return Err(err.into());
                    }
                };
                let Some(batch) = batch else {
                    pending.abort_all();
                    return Err(detail("event stream ended"));
                };
                let applied = apply_batch(
                    &turn,
                    &mut stream_state,
                    &mut pending,
                    batch,
                )
                .await;
                let reason = match applied {
                    Ok(reason) => reason,
                    Err(err) => {
                        pending.abort_all();
                        return Err(err);
                    }
                };
                if let Some(reason) = reason {
                    pending.abort_all();
                    return Ok(reason);
                }
            }
        }
    }
}

async fn apply_batch(
    turn: &Follow<'_>,
    stream_state: &mut StreamState,
    pending: &mut JoinSet<Result<(), TurnFault>>,
    batch: Vec<v1::AgentEventEnvelope>,
) -> Result<Option<StopReason>, TurnFault> {
    for envelope in batch {
        let Some(event) = envelope.event else {
            continue;
        };
        if let Some(fault) = stream_fault(&event) {
            return Err(detail(fault));
        }
        if let Some(Event::SessionChanged(changed)) = event.event.as_ref() {
            if changed_session_ends_turn(&envelope.conversation_id, changed, turn.session_id) {
                return Ok(Some(StopReason::EndTurn));
            }
            continue;
        }
        if let Some(reason) = mapping::stop_reason(&event)
            && event_command(&event).is_none_or(|id| id == turn.command_id)
        {
            if let Some(message) = failure_message(&event) {
                return Err(detail(message));
            }
            emit(turn.cx, turn.choices, turn.session_id, &event, stream_state).await?;
            return Ok(Some(reason));
        }
        if event_command(&event).is_some_and(|id| id != turn.command_id) {
            continue;
        }
        match event.event.as_ref() {
            Some(Event::InputRequest(request)) => {
                let request = request.clone();
                let cx = turn.cx.clone();
                let base_url = turn.base_url.to_string();
                let session_id = turn.session_id.to_string();
                let cancel = turn.cancel.clone();
                let elicitation = turn.elicitation;
                pending.spawn(async move {
                    editor::answer_input(
                        &cx,
                        &base_url,
                        &session_id,
                        &request,
                        elicitation,
                        &cancel,
                    )
                    .await
                });
            }
            Some(Event::ClientRequest(request)) => {
                let request = request.clone();
                let cx = turn.cx.clone();
                let base_url = turn.base_url.to_string();
                let session_id = turn.session_id.to_string();
                let cancel = turn.cancel.clone();
                pending.spawn(async move {
                    editor::answer_client(&cx, &base_url, &session_id, &request, &cancel).await
                });
            }
            _ => emit(turn.cx, turn.choices, turn.session_id, &event, stream_state).await?,
        }
    }
    Ok(None)
}

/// Gap and lag frames use an empty `command_id`. `code` is `ErrorCode`.
fn stream_fault(event: &v1::AgentEvent) -> Option<&'static str> {
    let Event::Error(error) = event.event.as_ref()? else {
        return None;
    };
    match v1::ErrorCode::try_from(error.code) {
        Ok(v1::ErrorCode::EventGap) => return Some("event log gap"),
        Ok(v1::ErrorCode::EventLagged) => return Some("event stream lagged"),
        _ => {}
    }
    if !error.command_id.is_empty() {
        return None;
    }
    match error.message.as_str() {
        "event log gap" => Some("event log gap"),
        "event stream lagged" => Some("event stream lagged"),
        _ => None,
    }
}

/// A session change ends this turn only for the conversation that changed.
fn changed_session_ends_turn(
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

async fn post_compact(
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

fn conversation_command_url(base_url: &str, conversation_id: &str) -> Result<String, String> {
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
    if !super::server::url_host_is_loopback(host) {
        return Err("prompt was rejected".to_string());
    }
    Ok(format!("{base}/v1/conversations/{conversation_id}/command"))
}

async fn read_capped(response: reqwest::Response) -> Result<Vec<u8>, String> {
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

fn failure_message(event: &v1::AgentEvent) -> Option<String> {
    let reason = mapping::stop_reason(event)?;
    if reason == StopReason::Cancelled {
        return None;
    }
    match event.event.as_ref()? {
        Event::Error(error) => Some(crate::utilities::fault::sanitize(&error.message)),
        _ => None,
    }
}

fn event_command(event: &v1::AgentEvent) -> Option<&str> {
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

const MAX_STREAMED_TAIL: usize = 256 * 1024;

#[derive(Default)]
struct StreamState {
    seen_agents: HashSet<String>,
    streamed_text: String,
}

impl StreamState {
    fn record_delta(&mut self, text: &str) {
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

    fn record_tool(&mut self, tool: &v1::ToolEvent) {
        if tool.owner.is_empty() && !tool.call_id.starts_with("agent-") {
            self.streamed_text.clear();
        }
    }

    fn missing_assistant_text<'a>(&self, assistant: &'a v1::Assistant) -> Option<&'a str> {
        let trimmed = assistant.text.trim();
        if trimmed.is_empty() || self.streamed_text.trim_end().ends_with(trimmed) {
            return None;
        }
        Some(&assistant.text)
    }
}

async fn emit(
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

fn chunk(kind: fn(ContentChunk) -> SessionUpdate, text: &str, message_id: &str) -> SessionUpdate {
    let mut chunk = ContentChunk::new(mapping::text_block(text));
    if !message_id.is_empty() {
        chunk = chunk.message_id(MessageId::new(message_id.to_string()));
    }
    kind(chunk)
}

async fn usage_updates(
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

async fn publish_title(cx: &Conn, choices: &Choices, session_id: &str, text: &str) {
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

fn first_line(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    let title: String = line.trim().chars().take(80).collect();
    if title.is_empty() { None } else { Some(title) }
}

fn tool_updates(tool: &v1::ToolEvent) -> Vec<SessionUpdate> {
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

fn subagent_update(update: &v1::SubAgentUpdate, seen: &mut HashSet<String>) -> Vec<SessionUpdate> {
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

fn submit_command(command_id: &str, text: &str, images: Vec<v1::ImageAttachment>) -> v1::UiCommand {
    command::ui(
        command_id,
        v1::ui_command::Command::Submit(v1::Submit {
            text: text.to_string(),
            unattended: false,
            images,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::failure_message;
    use harn_protocol::v1;

    #[test]
    fn a_failed_turn_keeps_its_reason() {
        let error = super::prompt_failure("tool handler failed: tool denied by user");
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INTERNAL_ERROR);
        assert_eq!(
            error.to_string(),
            "tool handler failed: tool denied by user"
        );
        let empty = super::prompt_failure("  ");
        assert_eq!(empty.to_string(), "the turn failed");
    }

    #[test]
    fn a_model_error_is_not_a_successful_stop() {
        let failed = v1::AgentEvent {
            event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
                message: "missing API key for provider openai".to_string(),
                command_id: "c".to_string(),
                code: 0,
            })),
        };
        let message = failure_message(&failed).unwrap_or_else(|| panic!("model error"));
        assert!(message.contains("provider openai"));
        assert!(!message.contains("sk-"));
        let cancelled = v1::AgentEvent {
            event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
                message: "turn cancelled".to_string(),
                command_id: "c".to_string(),
                code: 0,
            })),
        };
        assert!(failure_message(&cancelled).is_none());
    }

    #[test]
    fn gap_frames_count_when_the_command_id_is_empty() {
        let gap = error_event(v1::ErrorCode::EventGap as i32, "", "ignored");
        assert_eq!(super::stream_fault(&gap), Some("event log gap"));
        let lagged = error_event(v1::ErrorCode::EventLagged as i32, "", "");
        assert_eq!(super::stream_fault(&lagged), Some("event stream lagged"));
        let legacy = error_event(v1::ErrorCode::Unspecified as i32, "", "event stream lagged");
        assert_eq!(super::stream_fault(&legacy), Some("event stream lagged"));
        let owned = error_event(v1::ErrorCode::Unspecified as i32, "cmd", "event log gap");
        assert_eq!(super::stream_fault(&owned), None);
    }

    #[test]
    fn session_changed_ends_only_the_conversation_that_changed() {
        let ours = v1::SessionChanged {
            session_id: "conv".to_string(),
            reason: v1::SessionChangeReason::Compact as i32,
        };
        assert!(super::changed_session_ends_turn("conv", &ours, "conv"));
        let other = v1::SessionChanged {
            session_id: "other".to_string(),
            reason: v1::SessionChangeReason::New as i32,
        };
        assert!(!super::changed_session_ends_turn("other", &other, "conv"));
        let unnamed = v1::SessionChanged {
            session_id: String::new(),
            reason: v1::SessionChangeReason::Branch as i32,
        };
        assert!(super::changed_session_ends_turn("", &unnamed, "conv"));
        let unknown = v1::SessionChanged {
            session_id: "conv".to_string(),
            reason: 99,
        };
        assert!(!super::changed_session_ends_turn("conv", &unknown, "conv"));
    }

    #[test]
    fn non_streamed_final_assistant_text_is_emitted_without_duplicating_deltas() {
        let assistant = |text: &str| v1::Assistant {
            text: text.to_string(),
            command_id: "cmd".to_string(),
            prompt_tokens: None,
            cached_tokens: None,
        };
        let tool = |call_id: &str, owner: &str| v1::ToolEvent {
            call_id: call_id.to_string(),
            owner: owner.to_string(),
            ..Default::default()
        };

        // Synthesized final report with no deltas is emitted.
        let mut state = super::StreamState::default();
        assert_eq!(
            state.missing_assistant_text(&assistant("Swarm run unavailable.")),
            Some("Swarm run unavailable.")
        );

        // Streamed deltas across child tool events match the final assistant text -> no duplicate.
        state.record_delta("Wave two is launched");
        state.record_tool(&tool("agent-1-call-2", "swarm-readme"));
        state.record_delta(" — three chunks.\n");
        assert_eq!(
            state.missing_assistant_text(&assistant("Wave two is launched — three chunks.")),
            None
        );

        // A synthesized stop report after earlier streamed deltas is still emitted.
        assert_eq!(
            state.missing_assistant_text(&assistant("Stopped: retry cap reached.")),
            Some("Stopped: retry cap reached.")
        );

        // A parent tool call resets streamed text for the next model turn.
        state.record_tool(&tool("call-9", ""));
        assert_eq!(
            state.missing_assistant_text(&assistant("Wave two is launched — three chunks.")),
            Some("Wave two is launched — three chunks.")
        );

        // Blank assistant text emits nothing.
        assert_eq!(state.missing_assistant_text(&assistant("   \n")), None);
    }

    fn error_event(code: i32, command_id: &str, message: &str) -> v1::AgentEvent {
        v1::AgentEvent {
            event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
                message: message.to_string(),
                command_id: command_id.to_string(),
                code,
            })),
        }
    }
}
