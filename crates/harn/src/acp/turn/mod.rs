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

mod command_update;

use command_update::{
    changed_session_ends_turn, emit, event_command, failure_message, post_compact, publish_title,
    submit_command,
};
pub(crate) use command_update::{prompt_failure, publish_commands};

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
                        let server_up = super::server::health(turn.base_url).await;
                        tracing::warn!(
                            conversation_id = turn.session_id,
                            error = %err,
                            server_up,
                            "event stream failed"
                        );
                        return Err(err.into());
                    }
                };
                let Some(batch) = batch else {
                    pending.abort_all();
                    let server_up = super::server::health(turn.base_url).await;
                    tracing::warn!(
                        conversation_id = turn.session_id,
                        server_up,
                        "event stream ended"
                    );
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

#[derive(Default)]
struct StreamState {
    seen_agents: HashSet<String>,
    streamed_text: String,
}

#[cfg(test)]
mod tests;
