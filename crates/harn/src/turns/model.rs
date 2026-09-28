//! SuperGlue streaming completion. This is the only module that calls the provider.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::plugin::TurnMessage;
use super::{Completer, CompleterError, ModelReply, StreamPiece, TokenCounts};
use crate::server::ServeError;

/// Production completer. Credentials come from [`superglue::providers::ProviderCredentials::from_env`].
pub(crate) struct SuperGlueCompleter {
    http: superglue::http::HttpClient,
    model: String,
    thinking: String,
}

impl SuperGlueCompleter {
    /// Build the HTTP client for `model`. `thinking` is the `reasoning_effort` value.
    pub(crate) fn new(model: &str, thinking: &str) -> Result<Self, ServeError> {
        let http = superglue::http::HttpClient::new(superglue::http::ClientConfig::default())
            .map_err(|err| ServeError::Model(crate::fault::safe_error(&err)))?;
        tracing::debug!(model = %model, thinking, "model selected");
        Ok(Self {
            http,
            model: model.to_string(),
            thinking: thinking.to_string(),
        })
    }
}

impl Completer for SuperGlueCompleter {
    fn complete<'a>(
        &'a self,
        system_prompt: &'a str,
        messages: &'a [TurnMessage],
        tools: &'a superglue::tools::ToolRegistry,
        cancel: CancellationToken,
        deltas: mpsc::Sender<StreamPiece>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let messages = messages
                .iter()
                .map(|message| {
                    superglue::openai::ChatMessage::text(
                        message.role.as_str(),
                        message.text.clone(),
                    )
                })
                .collect();
            let mut options =
                superglue::chat::ChatOptions::new("https://api.openai.com", "", self.model.clone());
            options.provider_credentials = Some(Arc::new(
                superglue::providers::ProviderCredentials::from_env(),
            ));
            options.system_prompt = Some(system_prompt.to_string());
            options.cancel = Some(cancel);
            // SuperGlue drops `reasoning_effort` for models outside its effort table.
            // gpt-6-luna then applies its own effort and rejects function tools.
            // `extra_json` keeps the configured level on the chat body.
            options.reasoning_effort = Some(self.thinking.clone());
            options.extra_json = Some(serde_json::json!({
                "reasoning_effort": self.thinking,
            }));
            let last_usage = Arc::new(std::sync::Mutex::new(None));
            let (chunks, notify) = forward_state();
            watch_model(
                &mut options,
                Arc::clone(&last_usage),
                Arc::clone(&chunks),
                Arc::clone(&notify),
            )
            .await;
            let hooks = superglue::hooks::HookRegistry::new();
            let guardrails = superglue::guardrails::GuardrailRegistry::new();
            let chunks_cb = Arc::clone(&chunks);
            let notify_cb = Arc::clone(&notify);
            let use_tools = !tools.list_specs().await.is_empty();
            let outcome = async move {
                let reason_chunks = Arc::clone(&chunks_cb);
                let reason_notify = Arc::clone(&notify_cb);
                let on_delta = move |chunk: String| {
                    push_piece(&chunks_cb, &notify_cb, StreamPiece::Text(chunk));
                };
                let on_reasoning = move |chunk: String| {
                    push_piece(
                        &reason_chunks,
                        &reason_notify,
                        StreamPiece::Reasoning(chunk),
                    );
                };
                if use_tools {
                    superglue::chat::stream_complete_with_tools(
                        &self.http,
                        tools,
                        &hooks,
                        &guardrails,
                        messages,
                        &options,
                        on_delta,
                        on_reasoning,
                    )
                    .await
                    .map(|item| (item.content, item.usage))
                } else {
                    superglue::chat::stream_complete(
                        &self.http,
                        &hooks,
                        &guardrails,
                        messages,
                        &options,
                        on_delta,
                    )
                    .await
                    .map(|item| (item.content, item.usage))
                }
            };
            tokio::pin!(outcome);
            let mut done = None;
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                let batch = take_chunks(&chunks);
                if batch.is_empty() {
                    if done.is_some() {
                        break;
                    }
                    tokio::select! {
                        () = &mut notified => {}
                        value = &mut outcome, if done.is_none() => {
                            done = Some(value);
                            notify.notify_one();
                        }
                    }
                    continue;
                }
                for chunk in batch {
                    if deltas.send(chunk).await.is_err() {
                        return Err(CompleterError::Failed("delta channel closed".to_string()));
                    }
                }
            }
            match done {
                Some(Ok((text, reported))) => {
                    let usage =
                        take_usage(&last_usage).or_else(|| reported.as_ref().and_then(counts_from));
                    Ok(ModelReply { text, usage })
                }
                Some(Err(err)) => Err(map_chat_error(&err)),
                None => Err(CompleterError::Failed(
                    "model call returned no result".to_string(),
                )),
            }
        })
    }
}

async fn watch_model(
    options: &mut superglue::chat::ChatOptions,
    usage_slot: Arc<std::sync::Mutex<Option<TokenCounts>>>,
    chunks: Arc<std::sync::Mutex<Vec<StreamPiece>>>,
    notify: Arc<tokio::sync::Notify>,
) {
    let emitter = Arc::new(superglue::events::StatusEmitter::new());
    options.status_emitter = Some(Arc::clone(&emitter));
    emitter
        .subscribe(Arc::new(superglue::events::FnSubscriber(
            move |event: superglue::events::ProcessEvent| {
                if event.kind == superglue::events::ProcessEventKind::ReasoningDelta {
                    let Some(text) = event.metadata.get("delta") else {
                        return;
                    };
                    if text.is_empty() {
                        return;
                    }
                    push_piece(&chunks, &notify, StreamPiece::Reasoning(text.clone()));
                    return;
                }
                if event.kind != superglue::events::ProcessEventKind::LlmCallEnd {
                    return;
                }
                let Some(usage) = event.usage else {
                    return;
                };
                let Some(counts) = counts_from(&usage) else {
                    return;
                };
                match usage_slot.lock() {
                    Ok(mut guard) => *guard = Some(counts),
                    Err(poisoned) => *poisoned.into_inner() = Some(counts),
                }
            },
        )))
        .await;
}

fn push_piece(
    chunks: &std::sync::Mutex<Vec<StreamPiece>>,
    notify: &tokio::sync::Notify,
    piece: StreamPiece,
) {
    match chunks.lock() {
        Ok(mut guard) => guard.push(piece),
        Err(poisoned) => poisoned.into_inner().push(piece),
    }
    notify.notify_one();
}

fn take_usage(slot: &std::sync::Mutex<Option<TokenCounts>>) -> Option<TokenCounts> {
    match slot.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    }
}

fn counts_from(usage: &superglue::proto::Usage) -> Option<TokenCounts> {
    let cached_tokens = usage.cached_tokens.unwrap_or(0);
    if usage.prompt_tokens == 0 && cached_tokens == 0 {
        return None;
    }
    Some(TokenCounts {
        prompt_tokens: usage.prompt_tokens,
        cached_tokens,
    })
}

fn forward_state() -> (
    Arc<std::sync::Mutex<Vec<StreamPiece>>>,
    Arc<tokio::sync::Notify>,
) {
    (
        Arc::new(std::sync::Mutex::new(Vec::new())),
        Arc::new(tokio::sync::Notify::new()),
    )
}

fn take_chunks(chunks: &std::sync::Mutex<Vec<StreamPiece>>) -> Vec<StreamPiece> {
    match chunks.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    }
}

fn map_chat_error(err: &superglue::chat::ChatError) -> CompleterError {
    match err {
        superglue::chat::ChatError::Cancelled => CompleterError::Cancelled,
        superglue::chat::ChatError::Credentials(source) => {
            CompleterError::Credentials(crate::fault::safe_error(source))
        }
        superglue::chat::ChatError::PartialTurn { cause, .. } => map_chat_error(cause),
        superglue::chat::ChatError::Tool(superglue::tools::ToolInvokeError::HandlerFailed {
            message,
            code,
        }) if code.as_deref() == Some("plugin") => {
            CompleterError::Plugin(crate::fault::sanitize(message))
        }
        other => CompleterError::Failed(crate::fault::safe_error(other)),
    }
}
