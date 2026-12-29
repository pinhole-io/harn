use super::session::{
    close_session, create_session, delete_session, list_sessions, load_session, resume_session,
    set_option,
};
use super::*;

/// Serve one ACP connection against `base_url`.
pub async fn serve(
    base_url: String,
    transport: impl ConnectTo<Agent>,
) -> Result<(), agent_client_protocol::Error> {
    let bridge = Arc::new(Bridge {
        base_url: base_url.clone(),
        client: Mutex::new(ClientCapabilities::default()),
        choices: Choices::new(base_url),
        turns: Turns::new(),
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
                                let _ = responder.respond_with_error(protocol_error(error));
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
                                let _ = responder.respond_with_error(protocol_error(error));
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
                        match list_sessions(&bridge, request).await {
                            Ok(response) => {
                                let _ = responder.respond(response);
                            }
                            Err(error) => {
                                log_acp(&error);
                                let _ = responder.respond_with_error(protocol_error(error));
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
                async move |request: PromptRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        let elicitation = bridge
                            .client
                            .lock()
                            .map(|caps| caps.elicitation.is_some())
                            .unwrap_or(false);
                        let session_id = request.session_id.0.to_string();
                        let cancel = bridge.turns.begin(&session_id);
                        let result = turn::run_prompt(
                            &task_cx,
                            &bridge.base_url,
                            &bridge.choices,
                            &session_id,
                            &request.prompt,
                            elicitation,
                            &cancel,
                        )
                        .await;
                        bridge.turns.end(&session_id, &cancel);
                        match result {
                            Ok(reason) => {
                                let _ = responder.respond(PromptResponse::new(reason));
                            }
                            Err(turn::TurnFault::Client(error)) => {
                                let error = AcpError::Client(error);
                                log_acp(&error);
                                let _ = responder.respond_with_error(protocol_error(error));
                            }
                            Err(turn::TurnFault::Detail(message)) => {
                                let _ =
                                    responder.respond_with_error(turn::prompt_failure(&message));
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
                        match crate::client::post_conversation_command(
                            &bridge.base_url,
                            request.session_id.0.as_ref(),
                            &command,
                        )
                        .await
                        {
                            Ok(ack) if ack.accepted => {
                                bridge
                                    .choices
                                    .store_mode(request.session_id.0.as_ref(), &mode);
                                let _ = task_cx.send_notification(SessionNotification::new(
                                    request.session_id.clone(),
                                    SessionUpdate::CurrentModeUpdate(
                                        agent_client_protocol::v1::schema::CurrentModeUpdate::new(
                                            mode,
                                        ),
                                    ),
                                ));
                                let _ = responder.respond(SetSessionModeResponse::new());
                            }
                            Ok(ack) => {
                                let error = ack_error("session mode was rejected", &ack.error);
                                log_acp(&error);
                                let _ = responder.respond_with_error(protocol_error(error));
                            }
                            Err(error) => {
                                let error = AcpError::Client(error);
                                log_acp(&error);
                                let _ = responder.respond_with_error(protocol_error(error));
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
                                let _ = responder.respond_with_error(protocol_error(error));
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
                                let _ = responder.respond_with_error(protocol_error(error));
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
                                let _ = responder.respond_with_error(protocol_error(error));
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
                                let _ = responder.respond_with_error(protocol_error(error));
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
                        bridge.turns.cancel(note.session_id.0.as_ref());
                        let command = command::cancel_command();
                        if let Err(error) = crate::client::post_conversation_command(
                            &bridge.base_url,
                            note.session_id.0.as_ref(),
                            &command,
                        )
                        .await
                        {
                            log_acp(&AcpError::Client(error));
                        }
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

pub(super) fn initialize_response(request: InitializeRequest) -> InitializeResponse {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LastCallUsage {
    pub(super) used: u64,
    pub(super) prompt: Option<u32>,
    pub(super) cached: Option<u32>,
}

pub(super) fn mcp_server(
    server: &agent_client_protocol::v1::schema::McpServer,
) -> Option<harn_protocol::v1::AcpMcpServer> {
    match server {
        agent_client_protocol::v1::schema::McpServer::Stdio(stdio) => {
            Some(harn_protocol::v1::AcpMcpServer {
                name: stdio.name.clone(),
                transport: harn_protocol::v1::McpTransportKind::Stdio as i32,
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
                transport: harn_protocol::v1::McpTransportKind::Http as i32,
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
