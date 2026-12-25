//! ACP method handlers. Long work runs off the dispatch loop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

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
use harn_protocol::v1::{self, session_entry::Body};

use super::command;
use super::options::Choices;
use super::replay;
use super::turn;

struct Bridge {
    base_url: String,
    client: Mutex<ClientCapabilities>,
    choices: Choices,
    turns: Turns,
}

struct Turns {
    active: Mutex<HashMap<String, CancellationToken>>,
}

impl Turns {
    fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
        }
    }

    fn begin(&self, session: &str) -> CancellationToken {
        let token = CancellationToken::new();
        let Ok(mut active) = self.active.lock() else {
            return token;
        };
        if active.len() >= 128
            && !active.contains_key(session)
            && let Some(key) = active.keys().next().cloned()
            && let Some(old) = active.remove(&key)
        {
            old.cancel();
        }
        if let Some(old) = active.insert(session.to_string(), token.clone()) {
            old.cancel();
        }
        token
    }

    fn end(&self, session: &str, token: &CancellationToken) {
        let Ok(mut active) = self.active.lock() else {
            return;
        };
        if active.get(session).is_some_and(|current| current == token) {
            active.remove(session);
        }
    }

    fn cancel(&self, session: &str) {
        let token = self
            .active
            .lock()
            .ok()
            .and_then(|active| active.get(session).cloned());
        if let Some(token) = token {
            token.cancel();
        }
    }
}

enum AcpError {
    Message(&'static str),
    Detail(String),
    Client(crate::client::ClientError),
    Protocol(agent_client_protocol::Error),
}

fn acp_error(reason: &'static str) -> AcpError {
    AcpError::Message(reason)
}

fn ack_error(fallback: &'static str, error: &str) -> AcpError {
    if error.is_empty() {
        AcpError::Message(fallback)
    } else {
        AcpError::Detail(crate::fault::sanitize(error))
    }
}

fn log_acp(error: &AcpError) {
    match error {
        AcpError::Message(reason) => tracing::warn!(reason, "acp request failed"),
        AcpError::Detail(reason) => tracing::warn!(reason, "acp request failed"),
        AcpError::Client(err) => tracing::warn!(error = %err, "acp request failed"),
        AcpError::Protocol(err) => tracing::warn!(error = %err, "acp request failed"),
    }
}

fn protocol_error(error: AcpError) -> agent_client_protocol::Error {
    match error {
        AcpError::Message(reason) => agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INVALID_PARAMS,
            reason,
        ),
        AcpError::Detail(reason) => agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INVALID_PARAMS,
            reason,
        ),
        AcpError::Protocol(error) => error,
        AcpError::Client(error) => client_protocol_error(error),
    }
}

fn client_protocol_error(error: crate::client::ClientError) -> agent_client_protocol::Error {
    use crate::client::ClientError;

    let code = match &error {
        ClientError::Status {
            status: 400 | 409 | 422,
            ..
        }
        | ClientError::Url
        | ClientError::Meta => agent_client_protocol::ErrorCode::INVALID_PARAMS,
        ClientError::Status {
            status: 401 | 403, ..
        } => agent_client_protocol::ErrorCode::AUTH_REQUIRED,
        ClientError::Status { status: 404, .. } => {
            agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
        }
        _ => agent_client_protocol::ErrorCode::INTERNAL_ERROR,
    };
    agent_client_protocol::Error::new(code, crate::fault::safe_error(&error))
}

impl AcpError {
    #[cfg(test)]
    fn text(&self) -> String {
        match self {
            AcpError::Message(reason) => (*reason).to_string(),
            AcpError::Detail(reason) => reason.clone(),
            AcpError::Client(error) => error.to_string(),
            AcpError::Protocol(error) => error.message.clone(),
        }
    }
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
        .map_err(AcpError::Client)?;
    bridge.choices.store_mode(&id, "ask");
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    let options = bridge.choices.session_options(&id).await;
    publish_usage(bridge, cx, &id, LastCallUsage::default()).await;
    Ok(NewSessionResponse::new(SessionId::new(id.clone()))
        .modes(modes(bridge.choices.mode_name(&id)))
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

async fn publish_usage(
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
        SessionUpdate::UsageUpdate(super::mapping::usage_update(
            last.used,
            size,
            last.prompt,
            last.cached,
        )),
    ));
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LastCallUsage {
    used: u64,
    prompt: Option<u32>,
    cached: Option<u32>,
}

fn last_call_usage(entries: &[v1::SessionEntry]) -> LastCallUsage {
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

async fn delete_session(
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

async fn close_session(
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

fn client_compacts(bridge: &Bridge) -> bool {
    bridge.client.lock().ok().is_some_and(|caps| {
        caps.session
            .as_ref()
            .is_some_and(|session| session.compaction.is_some())
    })
}

async fn list_sessions(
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
    .map_err(AcpError::Client)?;
    if !ack.accepted {
        return Err(ack_error("config update was rejected", &ack.error));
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

fn modes(current: &str) -> SessionModeState {
    SessionModeState::new(
        agent_client_protocol::v1::schema::SessionModeId::new(current),
        vec![
            SessionMode::new("ask", "Ask"),
            SessionMode::new("trusted", "Trusted"),
        ],
    )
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
            Err(error) => panic!("{}", error.text()),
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

    #[test]
    fn a_client_error_keeps_its_status_and_message() {
        let error = super::client_protocol_error(crate::client::ClientError::Status {
            status: 404,
            detail: ": missing".to_string(),
        });
        assert_eq!(
            error.code,
            agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
        );
        let text = error.to_string();
        assert!(text.contains("404"));
        assert!(text.contains("missing"));
    }

    #[test]
    fn last_call_usage_returns_newest_assistant_usage() {
        assert_eq!(super::last_call_usage(&[]), super::LastCallUsage::default());
        let entries = vec![
            harn_protocol::v1::SessionEntry {
                id: "1".to_string(),
                parent_id: String::new(),
                timestamp: String::new(),
                body: Some(harn_protocol::v1::session_entry::Body::Assistant(
                    harn_protocol::v1::SessionAssistant {
                        text: "first".to_string(),
                        prompt_tokens: Some(1_200),
                        cached_tokens: Some(800),
                        ..Default::default()
                    },
                )),
            },
            harn_protocol::v1::SessionEntry {
                id: "2".to_string(),
                parent_id: "1".to_string(),
                timestamp: String::new(),
                body: Some(harn_protocol::v1::session_entry::Body::Assistant(
                    harn_protocol::v1::SessionAssistant {
                        text: "second".to_string(),
                        prompt_tokens: Some(6_400),
                        cached_tokens: Some(5_100),
                        ..Default::default()
                    },
                )),
            },
        ];
        assert_eq!(
            super::last_call_usage(&entries),
            super::LastCallUsage {
                used: 6_400,
                prompt: Some(6_400),
                cached: Some(5_100),
            }
        );
    }
}
