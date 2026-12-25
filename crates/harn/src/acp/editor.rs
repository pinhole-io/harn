//! Editor permission, elicitation, and client filesystem calls.

use std::path::PathBuf;

use agent_client_protocol::Client;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, CreateTerminalRequest, ElicitationAction, ElicitationContentValue,
    ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, KillTerminalRequest,
    PermissionOption, ReadTextFileRequest, ReleaseTerminalRequest, RequestPermissionOutcome,
    RequestPermissionRequest, SelectedPermissionOutcome, TerminalOutputRequest, ToolCallStatus,
    WaitForTerminalExitRequest, WriteTextFileRequest,
};
use harn_protocol::v1;
use tokio_util::sync::CancellationToken;

use super::command::{self, sid, tid};
use super::mapping;
use super::turn::{TURN_CANCELLED, TurnFault};

type Conn = ConnectionTo<Client>;

pub(super) async fn answer_input(
    cx: &Conn,
    base_url: &str,
    session_id: &str,
    request: &v1::InputRequest,
    elicitation: bool,
    cancel: &CancellationToken,
) -> Result<(), TurnFault> {
    let command = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(TurnFault::Detail(TURN_CANCELLED.to_string())),
        command = command_for_input(cx, session_id, request, elicitation) => {
            command.map_err(TurnFault::Detail)?
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(TurnFault::Detail(TURN_CANCELLED.to_string())),
        result = post_answer(base_url, session_id, &command) => result,
    }
}

async fn command_for_input(
    cx: &Conn,
    session_id: &str,
    request: &v1::InputRequest,
    elicitation: bool,
) -> Result<v1::UiCommand, String> {
    let command = match request.question.as_ref() {
        Some(v1::input_request::Question::Approval(_)) => {
            approval_answer(cx, session_id, request).await?
        }
        Some(v1::input_request::Question::Boolean(_)) => {
            choice_answer(cx, session_id, request, &[("true", "Yes"), ("false", "No")]).await?
        }
        Some(v1::input_request::Question::Select(select)) => {
            let options = select
                .options
                .iter()
                .map(|option| {
                    let label = if option.label.trim().is_empty() {
                        option.value.as_str()
                    } else {
                        option.label.as_str()
                    };
                    (option.value.as_str(), label)
                })
                .collect::<Vec<_>>();
            choice_answer(cx, session_id, request, &options).await?
        }
        Some(v1::input_request::Question::Text(_)) if elicitation => {
            text_answer(cx, session_id, request).await?
        }
        _ => command::ui(
            &command::next_id(),
            v1::ui_command::Command::AnswerInput(v1::AnswerInput {
                request_id: request.request_id.clone(),
                answer: Some(v1::answer_input::Answer::Cancelled(true)),
                agent_id: request.agent_id.clone(),
            }),
        ),
    };
    Ok(command)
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
    Ok(command::ui(
        &command::next_id(),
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
    choices: &[(&str, &str)],
) -> Result<v1::UiCommand, String> {
    let options = choices
        .iter()
        .map(|(value, label)| {
            PermissionOption::new(
                (*value).to_string(),
                (*label).to_string(),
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
    Ok(command::ui(
        &command::next_id(),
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
    Ok(command::ui(
        &command::next_id(),
        v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request.request_id.clone(),
            answer,
            agent_id: request.agent_id.clone(),
        }),
    ))
}

pub(super) async fn answer_client(
    cx: &Conn,
    base_url: &str,
    session_id: &str,
    request: &v1::ClientRequest,
    cancel: &CancellationToken,
) -> Result<(), TurnFault> {
    let response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(TurnFault::Detail(TURN_CANCELLED.to_string())),
        response = client_response(cx, session_id, request) => response,
    };
    let command = command::ui(
        &command::next_id(),
        v1::ui_command::Command::ClientResponse(response),
    );
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(TurnFault::Detail(TURN_CANCELLED.to_string())),
        result = post_answer(base_url, session_id, &command) => result,
    }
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
) -> Result<(), TurnFault> {
    let ack = crate::client::post_conversation_command(base_url, session_id, command).await?;
    if ack.accepted {
        Ok(())
    } else if ack.error.is_empty() {
        Err(TurnFault::Detail("editor answer was rejected".to_string()))
    } else {
        Err(TurnFault::Detail(crate::fault::sanitize(&ack.error)))
    }
}
