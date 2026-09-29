//! SuperGlue streaming completion. This is the only module that calls the provider.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::plugin::TurnMessage;
use super::{
    Completer, CompleterError, ModelReply, PieceLane, PromptBlocks, StreamPiece, TokenCounts,
};
use crate::server::ServeError;

/// Production completer. Credentials come from [`superglue::providers::ProviderCredentials::from_env`].
pub(crate) struct SuperGlueCompleter {
    http: superglue::http::HttpClient,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
    max_tool_rounds: u32,
}

impl SuperGlueCompleter {
    /// Build the HTTP client. Both slots are shared with the hub.
    pub(crate) fn new(
        model: Arc<std::sync::Mutex<String>>,
        thinking: Arc<std::sync::Mutex<String>>,
        max_tool_rounds: u32,
    ) -> Result<Self, ServeError> {
        let http = superglue::http::HttpClient::new(superglue::http::ClientConfig::default())
            .map_err(|err| ServeError::Model(crate::fault::safe_error(&err)))?;
        let name = super::read_slot(&model);
        let level = super::read_slot(&thinking);
        tracing::debug!(model = %name, thinking = %level, max_tool_rounds, "model selected");
        Ok(Self {
            http,
            model,
            thinking,
            max_tool_rounds,
        })
    }

    /// Name copied at the start of the next completion.
    #[cfg(test)]
    pub(crate) fn model(&self) -> String {
        super::read_slot(&self.model)
    }
}

impl Completer for SuperGlueCompleter {
    fn complete<'a>(
        &'a self,
        prompt: &'a PromptBlocks,
        messages: &'a [TurnMessage],
        tools: &'a superglue::tools::ToolRegistry,
        cancel: CancellationToken,
        lane: Arc<PieceLane>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let model = super::read_slot(&self.model);
            let thinking = super::read_slot(&self.thinking);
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
                superglue::chat::ChatOptions::new("https://api.openai.com", "", model);
            options.provider_credentials = Some(Arc::new(
                superglue::providers::ProviderCredentials::from_env(),
            ));
            apply_prompt_blocks(&mut options, prompt);
            options.cancel = Some(cancel);
            // SuperGlue drops `reasoning_effort` for models outside its effort table.
            // gpt-6-luna then applies its own effort and rejects function tools.
            // `extra_json` keeps the configured level on the chat body.
            options.max_tool_rounds = self.max_tool_rounds;
            options.reasoning_effort = Some(thinking.clone());
            options.extra_json = Some(serde_json::json!({
                "reasoning_effort": thinking,
            }));
            let last_usage = Arc::new(std::sync::Mutex::new(None));
            // The tool stream calls `on_reasoning` and also emits the same text.
            // Forward the event only when there is no callback.
            let use_tools = !tools.list_specs().await.is_empty();
            watch_model(&mut options, Arc::clone(&last_usage), &lane, !use_tools).await;
            let hooks = superglue::hooks::HookRegistry::new();
            let guardrails = superglue::guardrails::GuardrailRegistry::new();
            let text_lane = Arc::clone(&lane);
            let reason_lane = Arc::clone(&lane);
            let on_delta = move |chunk: String| {
                text_lane.push(StreamPiece::Text(chunk));
            };
            let on_reasoning = move |chunk: String| {
                reason_lane.push(StreamPiece::Reasoning(chunk));
            };
            let outcome = if use_tools {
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
            };
            match outcome {
                Ok((text, reported)) => {
                    let usage =
                        take_usage(&last_usage).or_else(|| reported.as_ref().and_then(counts_from));
                    Ok(ModelReply { text, usage })
                }
                Err(err) => Err(map_chat_error(&err)),
            }
        })
    }
}

fn apply_prompt_blocks(options: &mut superglue::chat::ChatOptions, prompt: &PromptBlocks) {
    options.system_prompt_blocks = Some(
        prompt
            .cached
            .iter()
            .map(|text| superglue::chat::SystemPromptBlock::cached(text.clone()))
            .collect(),
    );
    if !prompt.volatile.is_empty() {
        options.volatile_suffix_blocks = Some(
            prompt
                .volatile
                .iter()
                .map(|text| superglue::chat::SystemPromptBlock::uncached(text.clone()))
                .collect(),
        );
    }
}

async fn watch_model(
    options: &mut superglue::chat::ChatOptions,
    usage_slot: Arc<std::sync::Mutex<Option<TokenCounts>>>,
    lane: &Arc<PieceLane>,
    forward_reasoning: bool,
) {
    let emitter = Arc::new(superglue::events::StatusEmitter::new());
    options.status_emitter = Some(Arc::clone(&emitter));
    let lane = Arc::clone(lane);
    emitter
        .subscribe(Arc::new(superglue::events::FnSubscriber(
            move |event: superglue::events::ProcessEvent| {
                if forward_reasoning
                    && event.kind == superglue::events::ProcessEventKind::ReasoningDelta
                {
                    let Some(text) = event.metadata.get("delta") else {
                        return;
                    };
                    if text.is_empty() {
                        return;
                    }
                    lane.push(StreamPiece::Reasoning(text.clone()));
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::SuperGlueCompleter;
    use crate::turns::{PromptBlocks, read_slot, write_slot};

    #[test]
    fn the_completer_reads_the_shared_slot() {
        let slot = Arc::new(std::sync::Mutex::new("openai:gpt-6-luna".to_string()));
        let thinking = Arc::new(std::sync::Mutex::new("none".to_string()));
        let completer = match SuperGlueCompleter::new(Arc::clone(&slot), thinking, 16) {
            Ok(completer) => completer,
            Err(err) => panic!("client: {err}"),
        };
        assert_eq!(completer.model(), "openai:gpt-6-luna");
        write_slot(&slot, "anthropic:claude");
        assert_eq!(read_slot(&slot), completer.model());
    }

    #[test]
    fn prompt_blocks_map_to_cached_prefix_and_volatile_suffix() {
        let prompt = PromptBlocks {
            cached: vec!["core".to_string(), "stable plugin".to_string()],
            volatile: vec!["current time".to_string(), "session".to_string()],
        };
        let mut options = superglue::chat::ChatOptions::new("https://api.openai.com", "", "model");

        super::apply_prompt_blocks(&mut options, &prompt);

        assert!(options.system_prompt.is_none());
        let Some(cached) = options.system_prompt_blocks else {
            panic!("cached prompt blocks missing");
        };
        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].text, "core");
        assert!(cached[0].cache);
        let Some(volatile) = options.volatile_suffix_blocks else {
            panic!("volatile prompt blocks missing");
        };
        assert_eq!(volatile.len(), 2);
        assert_eq!(volatile[0].text, "current time");
        assert!(!volatile[0].cache);
    }
}
