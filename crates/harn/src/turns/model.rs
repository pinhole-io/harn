//! SuperGlue streaming completion. This is the only module that calls the provider.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine;
use secrecy::ExposeSecret;

use super::control::{
    CHOOSER_MIN_CONFIDENCE, ChooserPick, TRIAGE_MODEL, chooser_questions, chooser_state,
    pick_from_answers,
};
use super::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply, PieceLane,
    PromptBlocks, StreamPiece, TokenCounts,
};
use crate::server::ServeError;

/// Load provider credentials, routing all providers through the SuperGlue gateway
/// when both `SUPERGLUE_GATEWAY_URL` and `SUPERGLUE_GATEWAY_KEY` are set.
pub(crate) fn provider_credentials() -> superglue::providers::ProviderCredentials {
    let base = superglue::providers::ProviderCredentials::from_env();
    match crate::server::catalog::gateway_route() {
        Some((url, key)) => {
            apply_gateway_credentials(base, Some(url.as_str()), Some(key.expose_secret()))
        }
        None => base,
    }
}

fn apply_gateway_credentials(
    mut credentials: superglue::providers::ProviderCredentials,
    gateway_url: Option<&str>,
    gateway_key: Option<&str>,
) -> superglue::providers::ProviderCredentials {
    let Some(url) = gateway_url.map(str::trim).filter(|value| !value.is_empty()) else {
        return credentials;
    };
    let Some(key) = gateway_key.map(str::trim).filter(|value| !value.is_empty()) else {
        return credentials;
    };
    if !crate::server::catalog::allowed_gateway_url(url) {
        return credentials;
    }
    credentials.set_gateway(url, key);
    credentials
}

/// Production completer. Credentials come from [`provider_credentials`].
pub(crate) struct SuperGlueCompleter {
    http: superglue::http::HttpClient,
    #[cfg(test)]
    model: Arc<std::sync::Mutex<String>>,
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
            #[cfg(test)]
            model,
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
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let CompletionRequest {
                prompt,
                messages,
                tools,
                model,
                thinking,
                max_tool_rounds,
                cancel,
                lane,
                steering,
                answer_after_tool_cap,
            } = request;
            let messages = messages.iter().map(chat_message).collect();
            let mut options =
                superglue::chat::ChatOptions::new("https://api.openai.com", "", model);
            options.provider_credentials = Some(Arc::new(provider_credentials()));
            let prompt = crate::prompting::refresh_clock(prompt);
            apply_prompt_blocks(&mut options, &prompt);
            options.cancel = Some(cancel);
            // SuperGlue drops `reasoning_effort` for models outside its effort table.
            // gpt-6-luna then applies its own effort and rejects function tools.
            // `extra_json` keeps the configured level on the chat body.
            options.max_tool_rounds = max_tool_rounds;
            options.answer_after_tool_cap = answer_after_tool_cap;
            options.reasoning_effort = Some(thinking.to_string());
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
            let steering_source: superglue::chat::RoundBoundary = {
                let steering = Arc::clone(&steering);
                Arc::new(move || {
                    let steering = Arc::clone(&steering);
                    Box::pin(async move {
                        let mut queue = steering.lock().await;
                        Ok(queue
                            .drain(..)
                            .map(|message| chat_message(&message))
                            .collect())
                    })
                })
            };
            let on_delta = move |chunk: String| {
                text_lane.push(StreamPiece::Text(chunk));
            };
            let on_reasoning = move |chunk: String| {
                reason_lane.push(StreamPiece::Reasoning(chunk));
            };
            let outcome = if use_tools {
                superglue::chat::stream_complete_with_tools_at_boundary(
                    &self.http,
                    tools,
                    &hooks,
                    &guardrails,
                    messages,
                    &options,
                    on_delta,
                    on_reasoning,
                    Some(steering_source),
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

    fn choose<'a>(
        &'a self,
        request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let state = chooser_state(request.request);
            let questions = chooser_questions(request.workflows, request.lanes);
            let body = superglue::systemone::SystemOneRequest::new(state, questions)
                .with_model(TRIAGE_MODEL);
            let credentials = provider_credentials();
            let call = superglue::systemone::system_one(&self.http, &credentials, body);
            tokio::pin!(call);
            let response = tokio::select! {
                biased;
                () = request.cancel.cancelled() => {
                    return Err(CompleterError::Cancelled);
                }
                result = &mut call => result,
            };
            match response {
                Ok(response) => {
                    let allowed: Vec<&str> = request.lanes.iter().map(|(id, _)| *id).collect();
                    Ok(pick_from_answers(
                        &response,
                        request.workflows,
                        CHOOSER_MIN_CONFIDENCE,
                        &allowed,
                    ))
                }
                Err(err) => Err(map_system_one(&err)),
            }
        })
    }
}

fn chat_message(message: &super::plugin::TurnMessage) -> superglue::openai::ChatMessage {
    if message.images.is_empty() {
        return superglue::openai::ChatMessage::text(message.role.as_str(), message.text.clone());
    }
    let mut parts = Vec::with_capacity(message.images.len() + 1);
    if !message.text.is_empty() {
        parts.push(superglue::openai::ContentPart::Text {
            text: message.text.clone(),
        });
    }
    for image in &message.images {
        let data = base64::engine::general_purpose::STANDARD.encode(&image.data);
        parts.push(superglue::openai::ContentPart::ImageUrl {
            image_url: superglue::openai::ImageUrl {
                url: format!("data:{};base64,{data}", image.media_type),
                detail: None,
            },
        });
    }
    superglue::openai::ChatMessage {
        role: message.role.as_str().to_string(),
        content: Some(superglue::openai::MessageContent::Parts(parts)),
        ..Default::default()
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

fn map_system_one(err: &superglue::systemone::SystemOneError) -> CompleterError {
    match err {
        superglue::systemone::SystemOneError::Credentials(source) => {
            CompleterError::Credentials(crate::fault::safe_error(source))
        }
        other => CompleterError::Failed(crate::fault::safe_error(other)),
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::SuperGlueCompleter;
    use crate::plugins::sessions::StoredImage;
    use crate::turns::plugin::{TurnMessage, TurnRole};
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

    #[test]
    fn image_messages_use_ordered_multipart_content() {
        let message = TurnMessage {
            role: TurnRole::User,
            text: "describe".to_string(),
            images: vec![StoredImage {
                data: Arc::<[u8]>::from(&b"image"[..]),
                media_type: "image/png".to_string(),
                filename: "one.png".to_string(),
            }],
        };

        let actual = super::chat_message(&message);
        let Some(superglue::openai::MessageContent::Parts(parts)) = actual.content else {
            panic!("image message was not multipart");
        };
        assert!(matches!(
            parts.first(),
            Some(superglue::openai::ContentPart::Text { text }) if text == "describe"
        ));
        assert!(matches!(
            parts.get(1),
            Some(superglue::openai::ContentPart::ImageUrl { image_url })
                if image_url.url.starts_with("data:image/png;base64,aW1hZ2U")
        ));
    }

    #[test]
    fn gateway_url_and_key_route_every_provider() {
        use secrecy::ExposeSecret;
        use superglue::providers::{ProviderCredentials, ProviderId};

        let creds = super::apply_gateway_credentials(
            ProviderCredentials::new(),
            Some("https://gateway.myharn.sh/v1/"),
            Some("sgw-test"),
        );
        assert!(creds.uses_gateway());
        for provider in ProviderId::ALL {
            assert_eq!(creds.base_url_for(provider), "https://gateway.myharn.sh");
            assert_eq!(
                creds
                    .key_for(provider)
                    .expect("gateway key")
                    .expose_secret(),
                "sgw-test"
            );
        }
    }

    #[test]
    fn gateway_requires_both_valid_url_and_key() {
        use superglue::providers::ProviderCredentials;

        let key_only =
            super::apply_gateway_credentials(ProviderCredentials::new(), None, Some("sgw-test"));
        assert!(!key_only.uses_gateway());

        let url_only = super::apply_gateway_credentials(
            ProviderCredentials::new(),
            Some("https://gateway.myharn.sh"),
            None,
        );
        assert!(!url_only.uses_gateway());

        let plaintext_remote = super::apply_gateway_credentials(
            ProviderCredentials::new(),
            Some("http://44.239.208.178"),
            Some("sgw-test"),
        );
        assert!(!plaintext_remote.uses_gateway());

        let embedded_auth = super::apply_gateway_credentials(
            ProviderCredentials::new(),
            Some("https://user:pass@gateway.myharn.sh"),
            Some("sgw-test"),
        );
        assert!(!embedded_auth.uses_gateway());

        let loopback = super::apply_gateway_credentials(
            ProviderCredentials::new(),
            Some("http://127.0.0.1:8080"),
            Some("sgw-test"),
        );
        assert!(loopback.uses_gateway());
    }
}
