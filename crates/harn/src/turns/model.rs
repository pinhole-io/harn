//! SuperGlue streaming completion. The provider call lives in `jig`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use jig::Completer as EngineCompleter;
use secrecy::ExposeSecret;

use super::control::ChooserPick;
use super::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply, PieceLane,
    StreamPiece, TokenCounts,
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
    inner: jig::SuperGlueCompleter,
    #[cfg(test)]
    model: Arc<std::sync::Mutex<String>>,
    #[cfg(test)]
    pinned: Option<superglue::providers::ProviderCredentials>,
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
        let inner = jig::SuperGlueCompleter::from_client(http);
        inner.set_credentials(provider_credentials());
        Ok(Self {
            inner,
            #[cfg(test)]
            model,
            #[cfg(test)]
            pinned: None,
        })
    }

    /// Keep `credentials` for every call in an eval.
    #[cfg(test)]
    pub(crate) fn pin_credentials(
        &mut self,
        credentials: superglue::providers::ProviderCredentials,
    ) {
        self.pinned = Some(credentials);
    }

    /// The `jig` completer, for the cache eval observers.
    #[cfg(test)]
    pub(crate) fn engine(&self) -> &jig::SuperGlueCompleter {
        &self.inner
    }

    fn refresh_credentials(&self) {
        #[cfg(test)]
        if let Some(pinned) = &self.pinned {
            self.inner.set_credentials(pinned.clone());
            return;
        }
        self.inner.set_credentials(provider_credentials());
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
            self.refresh_credentials();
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
            let messages: Vec<jig::TurnMessage> = messages.iter().map(engine_message).collect();
            let engine_lane = Arc::new(jig::PieceLane::new());
            let steering = Some(steer_boundary(steering));
            let run = EngineCompleter::complete(
                &self.inner,
                jig::CompletionRequest {
                    prompt,
                    messages: &messages,
                    transcript: &[],
                    tools,
                    model,
                    thinking,
                    max_tool_rounds,
                    cancel,
                    lane: Arc::clone(&engine_lane),
                    steering,
                    answer_after_tool_cap,
                    temperature: None,
                    watch_tools: false,
                },
            );
            tokio::pin!(run);
            let mut result = None;
            loop {
                let batch = engine_lane.take();
                if batch.is_empty() {
                    if result.is_some() {
                        break;
                    }
                    let notified = engine_lane.notified();
                    tokio::pin!(notified);
                    tokio::select! {
                        biased;
                        finished = &mut run => {
                            result = Some(finished);
                        }
                        _ = &mut notified => {}
                    }
                } else {
                    forward_pieces(&lane, batch);
                }
            }
            match result {
                Some(Ok(reply)) => Ok(ModelReply {
                    text: reply.text,
                    usage: reply.usage.map(token_counts),
                }),
                Some(Err(err)) => Err(map_engine_error(err)),
                None => Err(CompleterError::Failed(
                    "turn produced no result".to_string(),
                )),
            }
        })
    }

    fn choose<'a>(
        &'a self,
        request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            self.refresh_credentials();
            EngineCompleter::choose(
                &self.inner,
                jig::ChooseRequest {
                    request: request.request,
                    workflows: request.workflows,
                    lanes: request.lanes,
                    cancel: request.cancel,
                },
            )
            .await
            .map_err(map_engine_error)
        })
    }
}

fn steer_boundary(
    steering: Arc<tokio::sync::Mutex<std::collections::VecDeque<super::plugin::TurnMessage>>>,
) -> superglue::chat::RoundBoundary {
    Arc::new(move || {
        let steering = Arc::clone(&steering);
        Box::pin(async move {
            let mut queue = steering.lock().await;
            Ok(queue
                .drain(..)
                .map(|message| jig::chat_message(&engine_message(&message)))
                .collect())
        })
    })
}

fn engine_message(message: &super::plugin::TurnMessage) -> jig::TurnMessage {
    jig::TurnMessage {
        role: match message.role {
            super::plugin::TurnRole::User => jig::TurnRole::User,
            super::plugin::TurnRole::Assistant => jig::TurnRole::Assistant,
        },
        text: message.text.clone(),
        images: message
            .images
            .iter()
            .map(|image| jig::TurnImage {
                data: Arc::clone(&image.data),
                media_type: image.media_type.clone(),
                filename: image.filename.clone(),
            })
            .collect(),
    }
}

fn forward_pieces(lane: &PieceLane, batch: Vec<jig::StreamPiece>) {
    for piece in batch {
        match piece {
            jig::StreamPiece::Text(text) => lane.push(StreamPiece::Text(text)),
            jig::StreamPiece::Reasoning(text) => lane.push(StreamPiece::Reasoning(text)),
            jig::StreamPiece::Tool(_) => {}
        }
    }
}

fn token_counts(counts: jig::TokenCounts) -> TokenCounts {
    TokenCounts {
        prompt_tokens: counts.prompt_tokens,
        cached_tokens: counts.cached_tokens,
    }
}

fn map_engine_error(err: jig::CompleterError) -> CompleterError {
    match err {
        jig::CompleterError::Cancelled => CompleterError::Cancelled,
        jig::CompleterError::Credentials(reason) => CompleterError::Credentials(reason),
        jig::CompleterError::Failed(reason) => CompleterError::Failed(reason),
        jig::CompleterError::Plugin(reason) => CompleterError::Plugin(reason),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::SuperGlueCompleter;
    use crate::turns::{read_slot, write_slot};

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
                    .unwrap_or_else(|error| panic!("gateway key: {error:?}"))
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
