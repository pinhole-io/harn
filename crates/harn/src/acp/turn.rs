//! One ACP prompt. Editor calls live in `editor`.

use std::collections::HashSet;

use agent_client_protocol::Client;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, ContentChunk, SessionNotification, SessionUpdate,
    StopReason, ToolCall, ToolCallStatus, ToolKind,
};
use harn_protocol::v1::{self, agent_event::Event};

use super::command::{self, sid};
use super::editor;
use super::mapping::{self, ToolUpdate};

type Conn = ConnectionTo<Client>;

/// Run one prompt until the turn ends.
pub(crate) async fn run_prompt(
    cx: &Conn,
    base_url: &str,
    session_id: &str,
    blocks: &[agent_client_protocol::v1::schema::ContentBlock],
    elicitation: bool,
) -> Result<StopReason, String> {
    let (text, images) = mapping::prompt_parts(blocks);
    let command_id = command::next_id();
    let command = if images.is_empty()
        && let Some((name, args)) = mapping::slash_command(text.trim())
    {
        slash_command(&command_id, name, args, base_url).await?
    } else {
        submit_command(&command_id, &text, images)
    };
    let ack = crate::client::post_conversation_command(base_url, session_id, &command)
        .await
        .map_err(|_| "prompt was rejected".to_string())?;
    if !ack.accepted {
        return Err(if ack.error.is_empty() {
            "prompt was rejected".to_string()
        } else {
            ack.error
        });
    }
    follow(
        cx,
        base_url,
        session_id,
        &command_id,
        ack.event_seq,
        elicitation,
    )
    .await
}

async fn slash_command(
    command_id: &str,
    name: &str,
    args: &str,
    base_url: &str,
) -> Result<v1::UiCommand, String> {
    let built_in = match name {
        "compact" => Some(v1::ui_command::Command::Compact(v1::Compact {
            instructions: args.to_string(),
        })),
        "fork" => Some(v1::ui_command::Command::Fork(v1::Fork {
            entry_id: args.to_string(),
        })),
        "branch" => Some(v1::ui_command::Command::Branch(v1::Branch {
            entry_id: args.to_string(),
            summarize: false,
        })),
        "new" => Some(v1::ui_command::Command::NewSession(v1::NewSession {})),
        _ => None,
    };
    if let Some(command) = built_in {
        return Ok(command::ui(command_id, command));
    }
    let skills = crate::client::fetch_skill_list(base_url)
        .await
        .map_err(|_| "skills are unavailable".to_string())?;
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
    cx: &Conn,
    base_url: &str,
    session_id: &str,
    command_id: &str,
    after: u64,
    elicitation: bool,
) -> Result<StopReason, String> {
    let mut stream = crate::client::EventStream::open_conversation(base_url, session_id, after)
        .await
        .map_err(|_| "event stream failed".to_string())?;
    let mut seen_agents = HashSet::new();
    loop {
        let Some(batch) = stream
            .next_batch()
            .await
            .map_err(|_| "event stream failed".to_string())?
        else {
            return Err("event stream ended".to_string());
        };
        for envelope in batch {
            let Some(event) = envelope.event else {
                continue;
            };
            if let Some(reason) = mapping::stop_reason(&event)
                && event_command(&event).is_none_or(|id| id == command_id)
            {
                emit(cx, session_id, &event, &mut seen_agents).await?;
                return Ok(reason);
            }
            if matches!(event.event, Some(Event::SessionChanged(_))) {
                return Ok(StopReason::EndTurn);
            }
            if event_command(&event).is_some_and(|id| id != command_id) {
                continue;
            }
            match event.event.as_ref() {
                Some(Event::InputRequest(request)) => {
                    editor::answer_input(cx, base_url, session_id, request, elicitation).await?;
                }
                Some(Event::ClientRequest(request)) => {
                    editor::answer_client(cx, base_url, session_id, request).await?;
                }
                _ => emit(cx, session_id, &event, &mut seen_agents).await?,
            }
        }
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

async fn emit(
    cx: &Conn,
    session_id: &str,
    event: &v1::AgentEvent,
    seen_agents: &mut HashSet<String>,
) -> Result<(), String> {
    let updates = match event.event.as_ref() {
        Some(Event::Delta(delta)) => vec![chunk(SessionUpdate::AgentMessageChunk, &delta.text)],
        Some(Event::Reasoning(reasoning)) => {
            vec![chunk(SessionUpdate::AgentThoughtChunk, &reasoning.text)]
        }
        Some(Event::Tool(tool)) => tool_updates(tool),
        Some(Event::SubAgentUpdate(update)) => subagent_update(update, seen_agents),
        _ => Vec::new(),
    };
    for update in updates {
        cx.send_notification(SessionNotification::new(sid(session_id), update))
            .map_err(|_| "session update failed".to_string())?;
    }
    Ok(())
}

fn chunk(kind: fn(ContentChunk) -> SessionUpdate, text: &str) -> SessionUpdate {
    kind(ContentChunk::new(mapping::text_block(text)))
}

fn tool_updates(tool: &v1::ToolEvent) -> Vec<SessionUpdate> {
    let mut updates = Vec::new();
    match mapping::tool_update(tool) {
        ToolUpdate::Call(call) => updates.push(SessionUpdate::ToolCall(call)),
        ToolUpdate::Update(update) => updates.push(SessionUpdate::ToolCallUpdate(update)),
    }
    if let Some(plan) = mapping::plan_from_result(&tool.name, &tool.arguments, tool.ok) {
        updates.push(SessionUpdate::Plan(plan));
    }
    updates
}

fn subagent_update(update: &v1::SubAgentUpdate, seen: &mut HashSet<String>) -> Vec<SessionUpdate> {
    let Some(summary) = update.summary.as_ref() else {
        return Vec::new();
    };
    let id = format!("agent-{}", summary.id);
    let status = match v1::SubAgentState::try_from(summary.state) {
        Ok(v1::SubAgentState::Running | v1::SubAgentState::WaitingForApproval) => {
            ToolCallStatus::InProgress
        }
        Ok(v1::SubAgentState::Completed) => ToolCallStatus::Completed,
        Ok(
            v1::SubAgentState::Failed
            | v1::SubAgentState::Cancelled
            | v1::SubAgentState::Interrupted,
        ) => ToolCallStatus::Failed,
        _ => ToolCallStatus::Pending,
    };
    let title = if summary.current_step.is_empty() {
        summary.label.clone()
    } else {
        summary.current_step.clone()
    };
    if seen.insert(id.clone()) {
        vec![SessionUpdate::ToolCall(
            ToolCall::new(id, title)
                .kind(ToolKind::Think)
                .status(status),
        )]
    } else {
        vec![SessionUpdate::ToolCallUpdate(
            agent_client_protocol::v1::schema::ToolCallUpdate::new(
                id,
                agent_client_protocol::v1::schema::ToolCallUpdateFields::new()
                    .status(status)
                    .title(title),
            ),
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
