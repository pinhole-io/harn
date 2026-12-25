//! Drive the bridge over an in-memory ACP channel.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, LoadSessionRequest, NewSessionRequest,
    PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption, SessionConfigSelectOptions,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TextContent,
};
use agent_client_protocol::{Channel, Client};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::plugins::sessions::Sessions;
use crate::plugins::tools_core::ToolsCore;
use crate::server::routes::router;
use crate::server::state::boot_with;
use crate::turns::{Completer, CompleterError, CompletionRequest, ModelReply, TurnPlugin};

use super::agent;

#[tokio::test]
async fn bridge_runs_a_prompt_with_permission_cancel_and_load() {
    let started = Arc::new(Notify::new());
    let saw_tool = Arc::new(AtomicBool::new(false));
    let saw_replay = Arc::new(AtomicBool::new(false));
    let trace = Arc::new(std::sync::Mutex::new(String::new()));
    let (base, stop) = serve(Arc::clone(&started)).await;
    let cwd = std::env::temp_dir();
    let (agent_io, client_io) = Channel::duplex();
    let agent_task = tokio::spawn(async move { agent::serve(base, agent_io).await });

    let result = Client
        .v1()
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                let Some(option) = request.options.first() else {
                    return responder
                        .respond_with_error(agent_client_protocol::Error::invalid_params());
                };
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        option.option_id.clone(),
                    )),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let saw_tool = Arc::clone(&saw_tool);
                let saw_replay = Arc::clone(&saw_replay);
                async move |note: SessionNotification, _cx| {
                    match note.update {
                        SessionUpdate::ToolCall(_) => saw_tool.store(true, Ordering::SeqCst),
                        SessionUpdate::UserMessageChunk(_) => {
                            saw_replay.store(true, Ordering::SeqCst)
                        }
                        _ => {}
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_io, {
            let trace = Arc::clone(&trace);
            async move |cx| {
                let note = |step: &str| {
                    if let Ok(mut trace) = trace.lock() {
                        trace.push_str(step);
                        trace.push('\n');
                    }
                };
                cx.send_request(InitializeRequest::new(
                    agent_client_protocol::schema::ProtocolVersion::V1,
                ))
                .block_task()
                .await?;
                note("initialized");
                let created = cx
                    .send_request(NewSessionRequest::new(cwd.clone()))
                    .block_task()
                    .await?;
                note("session");
                let prompt = cx
                    .send_request(PromptRequest::new(
                        created.session_id.clone(),
                        vec![ContentBlock::Text(TextContent::new("acp-tool-probe"))],
                    ))
                    .block_task()
                    .await?;
                note(&format!("prompt {:?}", prompt.stop_reason));
                if prompt.stop_reason != StopReason::EndTurn {
                    return Err(agent_client_protocol::Error::internal_error());
                }
                cx.send_request(LoadSessionRequest::new(
                    created.session_id.clone(),
                    cwd.clone(),
                ))
                .block_task()
                .await?;
                note("loaded");
                let cancel_session = cx
                    .send_request(NewSessionRequest::new(cwd))
                    .block_task()
                    .await?;
                let notify = Arc::clone(&started);
                let cancel_cx = cx.clone();
                let cancel_id = cancel_session.session_id.clone();
                tokio::spawn(async move {
                    notify.notified().await;
                    let _ = cancel_cx.send_notification(CancelNotification::new(cancel_id));
                });
                let cancelled = cx
                    .send_request(PromptRequest::new(
                        cancel_session.session_id,
                        vec![ContentBlock::Text(TextContent::new("acp-cancel-probe"))],
                    ))
                    .block_task()
                    .await?;
                note(&format!("cancel {:?}", cancelled.stop_reason));
                if cancelled.stop_reason != StopReason::Cancelled {
                    return Err(agent_client_protocol::Error::internal_error());
                }
                Ok(())
            }
        })
        .await;

    let _ = stop.send(());
    let _ = agent_task.await;
    let trace = trace.lock().map(|trace| trace.clone()).unwrap_or_default();
    match result {
        Ok(()) => {}
        Err(err) => panic!("acp drive: {err}\n{trace}"),
    }
    assert!(saw_tool.load(Ordering::SeqCst), "tool call update missing");
    assert!(saw_replay.load(Ordering::SeqCst), "replay missing");
}

#[tokio::test]
async fn a_reopened_session_keeps_the_saved_model() {
    let started = Arc::new(Notify::new());
    let (base, stop) = serve(Arc::clone(&started)).await;
    let cwd = std::env::temp_dir();

    let (first_id, saved) = acp_session(&base, cwd.clone(), |cx, cwd| async move {
        cx.send_request(InitializeRequest::new(
            agent_client_protocol::schema::ProtocolVersion::V1,
        ))
        .block_task()
        .await?;
        let first = cx
            .send_request(NewSessionRequest::new(cwd.clone()))
            .block_task()
            .await?;
        let models = model_values(first.config_options.as_deref().unwrap_or(&[]));
        let saved = pick_model(&models, 1, "openai:saved-thread");
        let other = pick_other(&models, &saved, "openai:other-thread");
        cx.send_request(SetSessionConfigOptionRequest::new(
            first.session_id.clone(),
            "model",
            saved.as_str(),
        ))
        .block_task()
        .await?;
        let second = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await?;
        cx.send_request(SetSessionConfigOptionRequest::new(
            second.session_id,
            "model",
            other.as_str(),
        ))
        .block_task()
        .await?;
        Ok((first.session_id, saved))
    })
    .await;

    let loaded = acp_session(&base, cwd.clone(), {
        let first_id = first_id.clone();
        move |cx, cwd| async move {
            cx.send_request(InitializeRequest::new(
                agent_client_protocol::schema::ProtocolVersion::V1,
            ))
            .block_task()
            .await?;
            cx.send_request(LoadSessionRequest::new(first_id, cwd))
                .block_task()
                .await
        }
    })
    .await;

    let current = current_model(loaded.config_options.as_deref().unwrap_or(&[]));
    let _ = stop.send(());
    assert_eq!(current, saved, "reopened session lost the saved model");
}

async fn acp_session<T, F, Fut>(base: &str, cwd: std::path::PathBuf, run: F) -> T
where
    T: Send + 'static,
    F: FnOnce(
            agent_client_protocol::v1::ConnectionTo<agent_client_protocol::Agent>,
            std::path::PathBuf,
        ) -> Fut
        + Send
        + 'static,
    Fut: std::future::Future<Output = Result<T, agent_client_protocol::Error>> + Send,
{
    let (agent_io, client_io) = Channel::duplex();
    let agent_base = base.to_string();
    let agent_task = tokio::spawn(async move { agent::serve(agent_base, agent_io).await });
    let result = Client
        .v1()
        .connect_with(client_io, {
            let cwd = cwd.clone();
            async move |cx| run(cx, cwd).await
        })
        .await;
    agent_task.abort();
    match result {
        Ok(value) => value,
        Err(err) => panic!("acp session: {err}"),
    }
}

fn model_values(options: &[SessionConfigOption]) -> Vec<String> {
    options
        .iter()
        .find(|option| option.id.0.as_ref() == "model")
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select_values(&select.options)),
            _ => None,
        })
        .unwrap_or_default()
}

fn current_model(options: &[SessionConfigOption]) -> String {
    options
        .iter()
        .find(|option| option.id.0.as_ref() == "model")
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.0.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

fn select_values(options: &SessionConfigSelectOptions) -> Vec<String> {
    match options {
        SessionConfigSelectOptions::Ungrouped(values) => values
            .iter()
            .map(|value| value.value.0.to_string())
            .collect(),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .map(|value| value.value.0.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

fn pick_model(models: &[String], index: usize, fallback: &str) -> String {
    models
        .get(index)
        .cloned()
        .or_else(|| models.first().cloned())
        .unwrap_or_else(|| fallback.to_string())
}

fn pick_other(models: &[String], saved: &str, fallback: &str) -> String {
    models
        .iter()
        .find(|model| model.as_str() != saved)
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

async fn serve(started: Arc<Notify>) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(listener) => listener,
        Err(err) => panic!("bind: {err}"),
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => panic!("local addr: {err}"),
    };
    let root = std::env::temp_dir();
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(ToolsCore::new(root.clone())),
        Arc::new(Sessions::memory(&root.to_string_lossy())),
    ];
    let state = match boot_with(
        Arc::new(Script { started }),
        plugins,
        Arc::new(std::sync::Mutex::new(
            crate::config::DEFAULT_MODEL.to_string(),
        )),
        Arc::new(std::sync::Mutex::new(
            crate::config::DEFAULT_THINKING.to_string(),
        )),
    )
    .await
    {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    let (stop, stop_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router(state))
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });
    (format!("http://{addr}"), stop)
}

struct Script {
    started: Arc<Notify>,
}

impl Completer for Script {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>,
    > {
        let started = Arc::clone(&self.started);
        Box::pin(async move {
            let text = user_text(&request);
            if text.contains("acp-cancel-probe") {
                started.notify_one();
                request.cancel.cancelled().await;
                return Err(CompleterError::Cancelled);
            }
            let _ = request
                .tools
                .invoke("shell", serde_json::json!({ "command": "true" }))
                .await;
            request
                .lane
                .push(crate::turns::StreamPiece::Text("done".to_string()));
            Ok(ModelReply {
                text: "done".to_string(),
                usage: None,
            })
        })
    }
}

fn user_text(request: &CompletionRequest<'_>) -> String {
    request
        .messages
        .last()
        .map(|message| message.text.clone())
        .unwrap_or_else(|| request.prompt.joined())
}
