//! SuperGlue streaming completion. This is the only module that calls the provider.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::plugin::TurnMessage;
use super::{Completer, CompleterError};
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
        deltas: mpsc::Sender<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String, CompleterError>> + Send + 'a>> {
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
            let hooks = superglue::hooks::HookRegistry::new();
            let guardrails = superglue::guardrails::GuardrailRegistry::new();
            let (chunks, notify) = forward_state();
            let chunks_cb = Arc::clone(&chunks);
            let notify_cb = Arc::clone(&notify);
            let use_tools = !tools.list_specs().await.is_empty();
            let outcome = async move {
                let on_delta = move |chunk: String| {
                    match chunks_cb.lock() {
                        Ok(mut guard) => guard.push(chunk),
                        Err(poisoned) => poisoned.into_inner().push(chunk),
                    }
                    notify_cb.notify_one();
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
                        |_chunk: String| {},
                    )
                    .await
                    .map(|item| item.content)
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
                    .map(|item| item.content)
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
                Some(Ok(content)) => Ok(content),
                Some(Err(err)) => Err(map_chat_error(&err)),
                None => Err(CompleterError::Failed(
                    "model call returned no result".to_string(),
                )),
            }
        })
    }
}

fn forward_state() -> (Arc<std::sync::Mutex<Vec<String>>>, Arc<tokio::sync::Notify>) {
    (
        Arc::new(std::sync::Mutex::new(Vec::new())),
        Arc::new(tokio::sync::Notify::new()),
    )
}

fn take_chunks(chunks: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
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
