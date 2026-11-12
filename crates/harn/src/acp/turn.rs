//! One ACP prompt, including editor calls that the turn makes.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_client_protocol::Client;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, ContentChunk, CreateElicitationRequest,
    CreateTerminalRequest, ElicitationAction, ElicitationContentValue, ElicitationFormMode,
    ElicitationSchema, ElicitationSessionScope, KillTerminalRequest, PermissionOption,
    ReadTextFileRequest, ReleaseTerminalRequest, RequestPermissionOutcome,
    RequestPermissionRequest, SelectedPermissionOutcome, SessionId, SessionNotification,
    SessionUpdate, StopReason, TerminalId, TerminalOutputRequest, ToolCall, ToolCallStatus,
    ToolKind, WaitForTerminalExitRequest, WriteTextFileRequest,
};
use harn_protocol::v1::{self, agent_event::Event};

use super::mapping::{self, SOURCE, ToolUpdate};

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
    let command_id = next_id();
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
        return Ok(ui(command_id, command));
    }
    let skills = crate::client::fetch_skill_list(base_url)
        .await
        .map_err(|_| "skills are unavailable".to_string())?;
    if skills.skills.iter().any(|skill| skill.id == name) {
        return Ok(ui(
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
                    answer_input(cx, base_url, session_id, request, elicitation).await?;
                }
                Some(Event::ClientRequest(request)) => {
                    answer_client(cx, base_url, session_id, request).await?;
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

async fn answer_input(
    cx: &Conn,
    base_url: &str,
    session_id: &str,
    request: &v1::InputRequest,
    elicitation: bool,
) -> Result<(), String> {
    let command = match request.question.as_ref() {
        Some(v1::input_request::Question::Approval(_)) => {
            approval_answer(cx, session_id, request).await?
        }
        Some(v1::input_request::Question::Boolean(_)) => {
            choice_answer(cx, session_id, request, &["true", "false"]).await?
        }
        Some(v1::input_request::Question::Select(select)) => {
            let values = select
                .options
                .iter()
                .map(|option| option.value.as_str())
                .collect::<Vec<_>>();
            choice_answer(cx, session_id, request, &values).await?
        }
        Some(v1::input_request::Question::Text(_)) if elicitation => {
            text_answer(cx, session_id, request).await?
        }
        _ => ui(
            &next_id(),
            v1::ui_command::Command::AnswerInput(v1::AnswerInput {
                request_id: request.request_id.clone(),
                answer: Some(v1::answer_input::Answer::Cancelled(true)),
                agent_id: request.agent_id.clone(),
            }),
        ),
    };
    post_answer(base_url, session_id, &command).await
}

async fn approval_answer(
    cx: &Conn,
    session_id: &str,
    request: &v1::InputRequest,
) -> Result<v1::UiCommand, String> {
    let response = cx
        .send_request(RequestPermissionRequest::new(
            sid(session_id),
            agent_client_protocol::v1::schema::ToolCallUpdate::new(
                request.request_id.clone(),
                agent_client_protocol::v1::schema::ToolCallUpdateFields::new()
                    .title(request.prompt.clone())
                    .status(ToolCallStatus::Pending),
            ),
            mapping::approval_options(),
        ))
        .block_task()
        .await
        .map_err(|_| "permission request failed".to_string())?;
    let answer = match response.outcome {
        RequestPermissionOutcome::Cancelled => Some(v1::answer_input::Answer::Cancelled(true)),
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome { option_id, .. }) => {
            mapping::approval_from_option(option_id.0.as_ref())
                .map(v1::answer_input::Answer::Approval)
        }
        _ => Some(v1::answer_input::Answer::Cancelled(true)),
    };
    Ok(ui(
        &next_id(),
        v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request.request_id.clone(),
            answer,
            agent_id: request.agent_id.clone(),
        }),
    ))
}

async fn choice_answer(
    cx: &Conn,
    session_id: &str,
    request: &v1::InputRequest,
    values: &[&str],
) -> Result<v1::UiCommand, String> {
    let options = values
        .iter()
        .map(|value| {
            PermissionOption::new(
                (*value).to_string(),
                (*value).to_string(),
                agent_client_protocol::v1::schema::PermissionOptionKind::AllowOnce,
            )
        })
        .collect();
    let response = cx
        .send_request(RequestPermissionRequest::new(
            sid(session_id),
            agent_client_protocol::v1::schema::ToolCallUpdate::new(
                request.request_id.clone(),
                agent_client_protocol::v1::schema::ToolCallUpdateFields::new()
                    .title(request.prompt.clone()),
            ),
            options,
        ))
        .block_task()
        .await
        .map_err(|_| "permission request failed".to_string())?;
    let selected = match response.outcome {
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome { option_id, .. }) => {
            Some(option_id.0.to_string())
        }
        RequestPermissionOutcome::Cancelled => None,
        _ => None,
    };
    let answer = match (&request.question, selected) {
        (_, None) => Some(v1::answer_input::Answer::Cancelled(true)),
        (Some(v1::input_request::Question::Boolean(_)), Some(value)) => {
            Some(v1::answer_input::Answer::Boolean(value == "true"))
        }
        (Some(v1::input_request::Question::Select(_)), Some(value)) => {
            Some(v1::answer_input::Answer::Select(value))
        }
        _ => Some(v1::answer_input::Answer::Cancelled(true)),
    };
    Ok(ui(
        &next_id(),
        v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request.request_id.clone(),
            answer,
            agent_id: request.agent_id.clone(),
        }),
    ))
}

async fn text_answer(
    cx: &Conn,
    session_id: &str,
    request: &v1::InputRequest,
) -> Result<v1::UiCommand, String> {
    let response = cx
        .send_request(CreateElicitationRequest::new(
            ElicitationFormMode::new(
                ElicitationSessionScope::new(sid(session_id)),
                ElicitationSchema::new().string("answer", true),
            ),
            request.prompt.clone(),
        ))
        .block_task()
        .await
        .map_err(|_| "elicitation failed".to_string())?;
    let text = match response.action {
        ElicitationAction::Accept(action) => action.content.and_then(|content| {
            content.get("answer").and_then(|value| match value {
                ElicitationContentValue::String(text) => Some(text.clone()),
                _ => None,
            })
        }),
        _ => None,
    };
    let answer = match text {
        Some(text) => Some(v1::answer_input::Answer::Text(text)),
        None => Some(v1::answer_input::Answer::Cancelled(true)),
    };
    Ok(ui(
        &next_id(),
        v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request.request_id.clone(),
            answer,
            agent_id: request.agent_id.clone(),
        }),
    ))
}

async fn answer_client(
    cx: &Conn,
    base_url: &str,
    session_id: &str,
    request: &v1::ClientRequest,
) -> Result<(), String> {
    let response = client_response(cx, session_id, request).await;
    let command = ui(
        &next_id(),
        v1::ui_command::Command::ClientResponse(response),
    );
    post_answer(base_url, session_id, &command).await
}

async fn client_response(
    cx: &Conn,
    session_id: &str,
    request: &v1::ClientRequest,
) -> v1::ClientResponse {
    let failed = |error: &str| v1::ClientResponse {
        request_id: request.request_id.clone(),
        ok: false,
        error: error.to_string(),
        text: String::new(),
        terminal_id: String::new(),
        exit_code: 0,
        exited: false,
    };
    match request.request.as_ref() {
        Some(v1::client_request::Request::FsRead(read)) => {
            match cx
                .send_request(
                    ReadTextFileRequest::new(sid(session_id), PathBuf::from(&read.path))
                        .line(if read.line == 0 {
                            None
                        } else {
                            Some(read.line)
                        })
                        .limit(if read.limit == 0 {
                            None
                        } else {
                            Some(read.limit)
                        }),
                )
                .block_task()
                .await
            {
                Ok(response) => v1::ClientResponse {
                    request_id: request.request_id.clone(),
                    ok: true,
                    text: response.content,
                    ..failed("")
                },
                Err(_) => failed("editor read failed"),
            }
        }
        Some(v1::client_request::Request::FsWrite(write)) => {
            match cx
                .send_request(WriteTextFileRequest::new(
                    sid(session_id),
                    PathBuf::from(&write.path),
                    write.content.clone(),
                ))
                .block_task()
                .await
            {
                Ok(_) => v1::ClientResponse {
                    request_id: request.request_id.clone(),
                    ok: true,
                    ..failed("")
                },
                Err(_) => failed("editor write failed"),
            }
        }
        Some(v1::client_request::Request::TerminalCreate(create)) => {
            match cx
                .send_request(
                    CreateTerminalRequest::new(sid(session_id), create.command.clone())
                        .args(create.args.clone())
                        .cwd(if create.cwd.is_empty() {
                            None
                        } else {
                            Some(PathBuf::from(&create.cwd))
                        }),
                )
                .block_task()
                .await
            {
                Ok(response) => v1::ClientResponse {
                    request_id: request.request_id.clone(),
                    ok: true,
                    terminal_id: response.terminal_id.0.to_string(),
                    ..failed("")
                },
                Err(_) => failed("editor terminal failed"),
            }
        }
        Some(v1::client_request::Request::TerminalOutput(terminal)) => {
            match cx
                .send_request(TerminalOutputRequest::new(
                    sid(session_id),
                    tid(&terminal.terminal_id),
                ))
                .block_task()
                .await
            {
                Ok(response) => v1::ClientResponse {
                    request_id: request.request_id.clone(),
                    ok: true,
                    text: response.output,
                    ..failed("")
                },
                Err(_) => failed("editor terminal failed"),
            }
        }
        Some(v1::client_request::Request::TerminalWait(terminal)) => {
            match cx
                .send_request(WaitForTerminalExitRequest::new(
                    sid(session_id),
                    tid(&terminal.terminal_id),
                ))
                .block_task()
                .await
            {
                Ok(response) => v1::ClientResponse {
                    request_id: request.request_id.clone(),
                    ok: true,
                    exit_code: response.exit_status.exit_code.unwrap_or(0) as i32,
                    exited: true,
                    ..failed("")
                },
                Err(_) => failed("editor terminal failed"),
            }
        }
        Some(v1::client_request::Request::TerminalKill(terminal)) => {
            let _ = cx
                .send_request(KillTerminalRequest::new(
                    sid(session_id),
                    tid(&terminal.terminal_id),
                ))
                .block_task()
                .await;
            v1::ClientResponse {
                request_id: request.request_id.clone(),
                ok: true,
                ..failed("")
            }
        }
        Some(v1::client_request::Request::TerminalRelease(terminal)) => {
            let _ = cx
                .send_request(ReleaseTerminalRequest::new(
                    sid(session_id),
                    tid(&terminal.terminal_id),
                ))
                .block_task()
                .await;
            v1::ClientResponse {
                request_id: request.request_id.clone(),
                ok: true,
                ..failed("")
            }
        }
        None => failed("editor request failed"),
    }
}

async fn post_answer(
    base_url: &str,
    session_id: &str,
    command: &v1::UiCommand,
) -> Result<(), String> {
    crate::client::post_conversation_command(base_url, session_id, command)
        .await
        .map(|_| ())
        .map_err(|_| "editor answer was rejected".to_string())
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
    ui(
        command_id,
        v1::ui_command::Command::Submit(v1::Submit {
            text: text.to_string(),
            unattended: false,
            images,
        }),
    )
}

fn ui(command_id: &str, command: v1::ui_command::Command) -> v1::UiCommand {
    v1::UiCommand {
        command_id: command_id.to_string(),
        source: SOURCE.to_string(),
        conversation_id: String::new(),
        command: Some(command),
    }
}

fn sid(id: &str) -> SessionId {
    SessionId::new(id)
}

fn tid(id: &str) -> TerminalId {
    TerminalId::new(id)
}

fn next_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "acp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) fn mode_command(mode: &str) -> v1::UiCommand {
    ui(
        &next_id(),
        v1::ui_command::Command::SetSessionMode(v1::SetSessionMode {
            mode: mode.to_string(),
        }),
    )
}

pub(crate) fn model_command(model: &str) -> v1::UiCommand {
    ui(
        &next_id(),
        v1::ui_command::Command::SetModel(v1::SetModel {
            model: model.to_string(),
        }),
    )
}

pub(crate) fn thinking_command(level: &str) -> v1::UiCommand {
    ui(
        &next_id(),
        v1::ui_command::Command::SetThinking(v1::SetThinking {
            level: level.to_string(),
        }),
    )
}

pub(crate) fn cancel_command() -> v1::UiCommand {
    ui(&next_id(), v1::ui_command::Command::Cancel(v1::Cancel {}))
}
