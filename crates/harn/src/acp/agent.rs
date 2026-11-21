//! ACP method handlers. Long work runs off the dispatch loop.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, AuthenticateRequest, AuthenticateResponse, CancelNotification,
    ClientCapabilities, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, Implementation, InitializeRequest, InitializeResponse,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    LogoutRequest, LogoutResponse, McpCapabilities, NewSessionRequest, NewSessionResponse,
    PromptCapabilities, PromptRequest, PromptResponse, ResumeSessionRequest, ResumeSessionResponse,
    SessionCapabilities, SessionCloseCapabilities, SessionConfigOption, SessionDeleteCapabilities,
    SessionId, SessionInfo, SessionListCapabilities, SessionMode, SessionModeState,
    SessionNotification, SessionResumeCapabilities, SessionSystemPromptCapabilities, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse,
};
use agent_client_protocol::{Agent, Client, ConnectTo};

use super::command;
use super::options::Choices;
use super::replay;
use super::turn;

struct Bridge {
    base_url: String,
    client: Mutex<ClientCapabilities>,
    choices: Choices,
}

struct AcpError {
    reason: &'static str,
}

fn acp_error(reason: &'static str) -> AcpError {
    AcpError { reason }
}

fn log_acp(error: &AcpError) {
    tracing::warn!(reason = error.reason, "acp request failed");
}

/// Serve one ACP connection against `base_url`.
pub async fn serve(
    base_url: String,
    transport: impl ConnectTo<Agent>,
) -> Result<(), agent_client_protocol::Error> {
    let bridge = Arc::new(Bridge {
        base_url: base_url.clone(),
        client: Mutex::new(ClientCapabilities::default()),
        choices: Choices::new(base_url),
    });
    Agent
        .v1()
        .name("harn")
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: InitializeRequest, responder, _cx| {
                    if let Ok(mut caps) = bridge.client.lock() {
                        *caps = request.client_capabilities.clone();
                    }
                    responder.respond(initialize_response(request))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |_request: AuthenticateRequest, responder, _cx| {
                responder.respond(AuthenticateResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |_request: LogoutRequest, responder, _cx| {
                responder.respond(LogoutResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: NewSessionRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        match create_session(&bridge, &task_cx, request).await {
                            Ok(response) => {
                                let _ = responder.respond(response);
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params(),
                                );
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: LoadSessionRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        match load_session(&bridge, &task_cx, request).await {
                            Ok(response) => {
                                let _ = responder.respond(response);
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params(),
                                );
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: ListSessionsRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    cx.spawn(async move {
                        let response = list_sessions(&bridge, request).await;
                        let _ = responder.respond(response);
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: PromptRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        let elicitation = bridge
                            .client
                            .lock()
                            .map(|caps| caps.elicitation.is_some())
                            .unwrap_or(false);
                        match turn::run_prompt(
                            &task_cx,
                            &bridge.base_url,
                            &bridge.choices,
                            request.session_id.0.as_ref(),
                            &request.prompt,
                            elicitation,
                        )
                        .await
                        {
                            Ok(reason) => {
                                let _ = responder.respond(PromptResponse::new(reason));
                            }
                            Err(error) => {
                                let _ = responder.respond_with_error(turn::prompt_failure(&error));
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: SetSessionModeRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        let mode = request.mode_id.0.to_string();
                        let command = command::mode_command(&mode);
                        let accepted = crate::client::post_conversation_command(
                            &bridge.base_url,
                            request.session_id.0.as_ref(),
                            &command,
                        )
                        .await
                        .is_ok_and(|ack| ack.accepted);
                        if accepted {
                            let _ = task_cx.send_notification(SessionNotification::new(
                                request.session_id.clone(),
                                SessionUpdate::CurrentModeUpdate(
                                    agent_client_protocol::v1::schema::CurrentModeUpdate::new(mode),
                                ),
                            ));
                            let _ = responder.respond(SetSessionModeResponse::new());
                        } else {
                            log_acp(&acp_error("session mode was rejected"));
                            let _ = responder
                                .respond_with_error(agent_client_protocol::Error::invalid_params());
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: SetSessionConfigOptionRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    cx.spawn(async move {
                        match set_option(&bridge, &request).await {
                            Ok(options) => {
                                let _ =
                                    responder.respond(SetSessionConfigOptionResponse::new(options));
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params(),
                                );
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: ResumeSessionRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        match resume_session(&bridge, &task_cx, request).await {
                            Ok(response) => {
                                let _ = responder.respond(response);
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params(),
                                );
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: DeleteSessionRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    cx.spawn(async move {
                        match delete_session(&bridge, request).await {
                            Ok(response) => {
                                let _ = responder.respond(response);
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params(),
                                );
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = Arc::clone(&bridge);
                async move |request: CloseSessionRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    cx.spawn(async move {
                        match close_session(&bridge, request).await {
                            Ok(response) => {
                                let _ = responder.respond(response);
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params(),
                                );
                            }
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let bridge = Arc::clone(&bridge);
                async move |note: CancelNotification, cx| {
                    let bridge = Arc::clone(&bridge);
                    cx.spawn(async move {
                        let command = command::cancel_command();
                        let _ = crate::client::post_conversation_command(
                            &bridge.base_url,
                            note.session_id.0.as_ref(),
                            &command,
                        )
                        .await;
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(transport)
        .await
}

fn initialize_response(request: InitializeRequest) -> InitializeResponse {
    let version = if request.protocol_version == agent_client_protocol::schema::ProtocolVersion::V1
    {
        request.protocol_version
    } else {
        agent_client_protocol::schema::ProtocolVersion::V1
    };
    InitializeResponse::new(version)
        .agent_info(Implementation::new("harn", env!("CARGO_PKG_VERSION")).title("harn"))
        .agent_capabilities(
            AgentCapabilities::new()
                .load_session(true)
                .prompt_capabilities(PromptCapabilities::new().image(true).embedded_context(true))
                .mcp_capabilities(McpCapabilities::new().http(true))
                .session_capabilities(
                    SessionCapabilities::new()
                        .list(SessionListCapabilities::new())
                        .delete(SessionDeleteCapabilities::new())
                        .resume(SessionResumeCapabilities::new())
                        .close(SessionCloseCapabilities::new())
                        .system_prompt(SessionSystemPromptCapabilities::new()),
                ),
        )
}

async fn create_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: NewSessionRequest,
) -> Result<NewSessionResponse, AcpError> {
    let system = client_system_prompt(request.system_prompt.as_ref())?;
    let body = create_body(bridge, &request.cwd, &request.mcp_servers, system)?;
    let id = crate::client::create_conversation_body(&bridge.base_url, &body)
        .await
        .map_err(|_| acp_error("conversation was not created"))?;
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    let options = bridge.choices.session_options(&id).await;
    Ok(NewSessionResponse::new(SessionId::new(id))
        .modes(modes("ask"))
        .config_options(options))
}

async fn load_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: LoadSessionRequest,
) -> Result<LoadSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    let system = client_system_prompt(request.system_prompt.as_ref())?;
    let body = create_body(bridge, &request.cwd, &request.mcp_servers, system)?;
    crate::client::attach_conversation_client(&bridge.base_url, &id, &body)
        .await
        .map_err(|_| acp_error("conversation was not attached"))?;
    let snapshot = crate::client::fetch_conversation(&bridge.base_url, &id)
        .await
        .map_err(|_| acp_error("conversation was not loaded"))?;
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
        .map_err(|_| acp_error("session replay failed"))?;
    }
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    Ok(LoadSessionResponse::new()
        .modes(modes("ask"))
        .config_options(bridge.choices.session_options(&id).await))
}

async fn resume_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: ResumeSessionRequest,
) -> Result<ResumeSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    let system = client_system_prompt(request.system_prompt.as_ref())?;
    let body = create_body(bridge, &request.cwd, &request.mcp_servers, system)?;
    crate::client::attach_conversation_client(&bridge.base_url, &id, &body)
        .await
        .map_err(|_| acp_error("conversation was not attached"))?;
    if let Ok(snapshot) = crate::client::fetch_conversation(&bridge.base_url, &id).await
        && snapshot
            .summary
            .as_ref()
            .is_some_and(|summary| !summary.preview.is_empty())
    {
        bridge.choices.mark_titled(&id);
    }
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    Ok(ResumeSessionResponse::new()
        .modes(modes("ask"))
        .config_options(bridge.choices.session_options(&id).await))
}

async fn delete_session(
    bridge: &Bridge,
    request: DeleteSessionRequest,
) -> Result<DeleteSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    crate::client::delete_conversation(&bridge.base_url, &id)
        .await
        .map_err(|_| acp_error("session was not deleted"))?;
    bridge.choices.forget(&id);
    Ok(DeleteSessionResponse::new())
}

async fn close_session(
    bridge: &Bridge,
    request: CloseSessionRequest,
) -> Result<CloseSessionResponse, AcpError> {
    let id = request.session_id.0.to_string();
    let ack =
        crate::client::post_conversation_command(&bridge.base_url, &id, &command::cancel_command())
            .await
            .map_err(|_| acp_error("session close was rejected"))?;
    if !ack.accepted && ack.error != "no turn" {
        return Err(acp_error("session close was rejected"));
    }
    bridge.choices.forget(&id);
    Ok(CloseSessionResponse::new())
}

fn client_compacts(bridge: &Bridge) -> bool {
    bridge.client.lock().ok().is_some_and(|caps| {
        caps.session
            .as_ref()
            .is_some_and(|session| session.compaction.is_some())
    })
}

async fn list_sessions(bridge: &Bridge, request: ListSessionsRequest) -> ListSessionsResponse {
    let Ok(list) = crate::client::list_conversations(&bridge.base_url, false).await else {
        return ListSessionsResponse::new(Vec::new());
    };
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
    ListSessionsResponse::new(sessions)
}

async fn set_option(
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
    .map_err(|_| acp_error("config update was rejected"))?;
    if !ack.accepted {
        return Err(acp_error("config update was rejected"));
    }
    let session = request.session_id.0.as_ref();
    bridge.choices.store(session, config_id, value).await;
    Ok(bridge.choices.session_options(session).await)
}

fn client_system_prompt(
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

fn create_body(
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

fn mcp_server(
    server: &agent_client_protocol::v1::schema::McpServer,
) -> Option<harn_protocol::v1::AcpMcpServer> {
    match server {
        agent_client_protocol::v1::schema::McpServer::Stdio(stdio) => {
            Some(harn_protocol::v1::AcpMcpServer {
                name: stdio.name.clone(),
                transport: "stdio".to_string(),
                command: stdio.command.to_string_lossy().into_owned(),
                args: stdio.args.clone(),
                env: stdio
                    .env
                    .iter()
                    .map(|item| (item.name.clone(), item.value.clone()))
                    .collect(),
                url: String::new(),
                headers: Default::default(),
            })
        }
        agent_client_protocol::v1::schema::McpServer::Http(http) => {
            Some(harn_protocol::v1::AcpMcpServer {
                name: http.name.clone(),
                transport: "http".to_string(),
                command: String::new(),
                args: Vec::new(),
                env: Default::default(),
                url: http.url.clone(),
                headers: http
                    .headers
                    .iter()
                    .map(|item| (item.name.clone(), item.value.clone()))
                    .collect(),
            })
        }
        agent_client_protocol::v1::schema::McpServer::Sse(_) => None,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol::v1::schema::{
        ContentBlock, SystemPrompt, SystemPromptMode, TextContent,
    };

    use super::client_system_prompt;

    fn kept(prompt: Option<&SystemPrompt>) -> String {
        match client_system_prompt(prompt) {
            Ok(text) => text,
            Err(error) => panic!("{}", error.reason),
        }
    }

    #[test]
    fn an_append_prompt_is_kept_and_override_is_rejected() {
        assert_eq!(kept(None), "");
        let append = SystemPrompt::new(vec![ContentBlock::Text(TextContent::new(
            "Prefer small diffs.",
        ))])
        .mode(SystemPromptMode::Append);
        assert_eq!(kept(Some(&append)), "Prefer small diffs.");
        let joined = SystemPrompt::new(vec![
            ContentBlock::Text(TextContent::new("one")),
            ContentBlock::Text(TextContent::new("two")),
        ]);
        assert_eq!(kept(Some(&joined)), "one\n\ntwo");
        let override_mode = SystemPrompt::new(vec![ContentBlock::Text(TextContent::new("no"))])
            .mode(SystemPromptMode::Override);
        assert!(client_system_prompt(Some(&override_mode)).is_err());
        let empty = SystemPrompt::new(Vec::new());
        assert!(client_system_prompt(Some(&empty)).is_err());
    }
}

fn modes(current: &str) -> SessionModeState {
    SessionModeState::new(
        agent_client_protocol::v1::schema::SessionModeId::new(current),
        vec![
            SessionMode::new("ask", "Ask"),
            SessionMode::new("trusted", "Trusted"),
        ],
    )
}
