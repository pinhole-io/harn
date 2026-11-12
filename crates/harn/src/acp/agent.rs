//! ACP method handlers. Long work runs off the dispatch loop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, AuthenticateRequest, AuthenticateResponse, CancelNotification,
    ClientCapabilities, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, LogoutRequest, LogoutResponse,
    McpCapabilities, NewSessionRequest, NewSessionResponse, PromptCapabilities, PromptRequest,
    PromptResponse, SessionCapabilities, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOption, SessionId, SessionInfo, SessionListCapabilities, SessionMode,
    SessionModeState, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse,
};
use agent_client_protocol::{Agent, Client, ConnectTo};

use super::replay;
use super::turn;

struct Bridge {
    base_url: String,
    client: Mutex<ClientCapabilities>,
    choices: Mutex<HashMap<String, Choice>>,
}

#[derive(Clone)]
struct Choice {
    model: String,
    thinking: String,
}

/// Serve one ACP connection against `base_url`.
pub async fn serve(
    base_url: String,
    transport: impl ConnectTo<Agent>,
) -> Result<(), agent_client_protocol::Error> {
    let bridge = Arc::new(Bridge {
        base_url,
        client: Mutex::new(ClientCapabilities::default()),
        choices: Mutex::new(HashMap::new()),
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
                            Err(()) => {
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
                            Err(()) => {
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
                            request.session_id.0.as_ref(),
                            &request.prompt,
                            elicitation,
                        )
                        .await
                        {
                            Ok(reason) => {
                                let _ = responder.respond(PromptResponse::new(reason));
                            }
                            Err(_) => {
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
                async move |request: SetSessionModeRequest, responder, cx| {
                    let bridge = Arc::clone(&bridge);
                    let task_cx = cx.clone();
                    cx.spawn(async move {
                        let mode = request.mode_id.0.to_string();
                        let command = turn::mode_command(&mode);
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
                            Err(()) => {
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
                        let command = turn::cancel_command();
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
                    SessionCapabilities::new().list(SessionListCapabilities::new()),
                ),
        )
}

async fn create_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: NewSessionRequest,
) -> Result<NewSessionResponse, ()> {
    let body = create_body(bridge, &request.cwd, &request.mcp_servers)?;
    let id = crate::client::create_conversation_body(&bridge.base_url, &body)
        .await
        .map_err(|_| ())?;
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    let options = session_options(bridge, &id).await;
    Ok(NewSessionResponse::new(SessionId::new(id))
        .modes(modes("ask"))
        .config_options(options))
}

async fn load_session(
    bridge: &Bridge,
    cx: &ConnectionTo<Client>,
    request: LoadSessionRequest,
) -> Result<LoadSessionResponse, ()> {
    let id = request.session_id.0.to_string();
    let body = create_body(bridge, &request.cwd, &request.mcp_servers)?;
    crate::client::attach_conversation_client(&bridge.base_url, &id, &body)
        .await
        .map_err(|_| ())?;
    let snapshot = crate::client::fetch_conversation(&bridge.base_url, &id)
        .await
        .map_err(|_| ())?;
    let entries = snapshot
        .transcript
        .as_ref()
        .map(|transcript| transcript.entries.as_slice())
        .unwrap_or(&[]);
    for update in replay::replay(entries) {
        cx.send_notification(SessionNotification::new(
            SessionId::new(id.as_str()),
            update,
        ))
        .map_err(|_| ())?;
    }
    turn::publish_commands(cx, &bridge.base_url, &id).await;
    Ok(LoadSessionResponse::new()
        .modes(modes("ask"))
        .config_options(session_options(bridge, &id).await))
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
) -> Result<Vec<SessionConfigOption>, ()> {
    let value = request
        .value
        .as_value_id()
        .map(|id| id.0.to_string())
        .ok_or(())?;
    let command = if request.config_id.0.as_ref() == "model" {
        turn::model_command(&value)
    } else if request.config_id.0.as_ref() == "thinking" {
        turn::thinking_command(&value)
    } else {
        return Err(());
    };
    let ack = crate::client::post_conversation_command(
        &bridge.base_url,
        request.session_id.0.as_ref(),
        &command,
    )
    .await
    .map_err(|_| ())?;
    if !ack.accepted {
        return Err(());
    }
    let session = request.session_id.0.as_ref();
    let mut choice = match remembered(bridge, session) {
        Some(choice) => choice,
        None => server_choice(&bridge.base_url).await,
    };
    if request.config_id.0.as_ref() == "model" {
        choice.model = value;
    } else {
        choice.thinking = value;
    }
    remember(bridge, session, choice);
    Ok(session_options(bridge, session).await)
}

fn create_body(
    bridge: &Bridge,
    cwd: &std::path::Path,
    servers: &[agent_client_protocol::v1::schema::McpServer],
) -> Result<harn_protocol::v1::CreateConversation, ()> {
    let caps = bridge.client.lock().map_err(|_| ())?;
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

fn modes(current: &str) -> SessionModeState {
    SessionModeState::new(
        agent_client_protocol::v1::schema::SessionModeId::new(current),
        vec![
            SessionMode::new("ask", "Ask"),
            SessionMode::new("trusted", "Trusted"),
        ],
    )
}

async fn session_options(bridge: &Bridge, session: &str) -> Vec<SessionConfigOption> {
    let preferred = match remembered(bridge, session) {
        Some(choice) => choice,
        None => server_choice(&bridge.base_url).await,
    };
    let Ok(list) = crate::client::fetch_model_list(&bridge.base_url).await else {
        return Vec::new();
    };
    let advertised = advertise(&list, &preferred);
    remember(bridge, session, advertised.choice);
    advertised.options
}

async fn server_choice(base_url: &str) -> Choice {
    match crate::client::fetch_server_info(base_url).await {
        Ok(info) => Choice {
            model: info.model,
            thinking: info.thinking,
        },
        Err(_) => Choice {
            model: String::new(),
            thinking: String::new(),
        },
    }
}

fn remembered(bridge: &Bridge, session: &str) -> Option<Choice> {
    bridge
        .choices
        .lock()
        .ok()
        .and_then(|choices| choices.get(session).cloned())
}

fn remember(bridge: &Bridge, session: &str, choice: Choice) {
    if let Ok(mut choices) = bridge.choices.lock() {
        choices.insert(session.to_string(), choice);
    }
}

struct Advertised {
    options: Vec<SessionConfigOption>,
    choice: Choice,
}

fn advertise(list: &harn_protocol::v1::ModelList, preferred: &Choice) -> Advertised {
    let models: Vec<&harn_protocol::v1::ModelInfo> = list
        .details
        .iter()
        .filter(|model| chat_model(model))
        .collect();
    let Some(current) = models
        .iter()
        .copied()
        .find(|model| model.id == preferred.model)
        .or_else(|| models.first().copied())
    else {
        return Advertised {
            options: Vec::new(),
            choice: preferred.clone(),
        };
    };
    let ids = models
        .iter()
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    let mut options = vec![
        SessionConfigOption::select("model", "Model", current.id.clone(), select_values(&ids))
            .category(SessionConfigOptionCategory::Model),
    ];
    let thinking = if current
        .reasoning_levels
        .iter()
        .any(|level| level == &preferred.thinking)
    {
        preferred.thinking.clone()
    } else {
        current
            .reasoning_levels
            .first()
            .cloned()
            .unwrap_or_default()
    };
    if !current.reasoning_levels.is_empty() {
        options.push(
            SessionConfigOption::select(
                "thinking",
                "Thinking",
                thinking.clone(),
                select_values(&current.reasoning_levels),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
    }
    Advertised {
        options,
        choice: Choice {
            model: current.id.clone(),
            thinking,
        },
    }
}

fn chat_model(model: &harn_protocol::v1::ModelInfo) -> bool {
    !model.embedding && !crate::turns::is_embedding_model(&model.id)
}

fn select_values(values: &[String]) -> Vec<SessionConfigSelectOption> {
    values
        .iter()
        .map(|value| SessionConfigSelectOption::new(value.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Choice, advertise};

    fn info(id: &str, embedding: bool) -> harn_protocol::v1::ModelInfo {
        harn_protocol::v1::ModelInfo {
            id: id.to_string(),
            context_tokens: 0,
            reasoning_levels: vec!["none".to_string(), "low".to_string()],
            embedding,
        }
    }

    #[test]
    fn model_option_keeps_the_selected_chat_model() {
        let list = harn_protocol::v1::ModelList {
            models: Vec::new(),
            details: vec![
                info("groq:embedding:*", false),
                info("groq:llama", false),
                info("deepseek:chat", false),
            ],
        };
        let selected = advertise(
            &list,
            &Choice {
                model: "deepseek:chat".to_string(),
                thinking: "low".to_string(),
            },
        );
        assert_eq!(selected.choice.model, "deepseek:chat");
        assert_eq!(selected.choice.thinking, "low");
        let fallback = advertise(
            &list,
            &Choice {
                model: String::new(),
                thinking: String::new(),
            },
        );
        assert_eq!(fallback.choice.model, "groq:llama");
        assert_eq!(fallback.choice.thinking, "none");
    }
}
