//! Model list from the Harn gateway.
//!
//! Loopback clients can call `GET /v1/models`, the same as the other routes.
//! Harn reads `SUPERGLUE_GATEWAY_KEY` and calls the gateway. The key is not logged.
//! A huge catalog is cut at [`MAX_MODELS`]. The body is model ids and known windows.
//!
//! Prefer [`SUPERGLUE_GATEWAY_ORIGIN_URL`] so the catalog skips Cloudflare. The
//! public `https://gateway.myharn.sh/v1/models` path has been observed to drop
//! `context_length` and return a different model set than the origin.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use harn_protocol::v1::ModelInfo;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

/// Fallback when no gateway URL is set in the environment.
const DEFAULT_GATEWAY_MODELS: &str = "https://gateway.myharn.sh/v1/models";

const GATEWAY_KEY: &str = "SUPERGLUE_GATEWAY_KEY";
const GATEWAY_MODELS_URL: &str = "SUPERGLUE_GATEWAY_MODELS_URL";
const GATEWAY_ORIGIN_URL: &str = "SUPERGLUE_GATEWAY_ORIGIN_URL";
const GATEWAY_URL: &str = "SUPERGLUE_GATEWAY_URL";

/// Most ids returned by one catalog call.
pub(crate) const MAX_MODELS: usize = 512;

/// Ids and published context windows from one catalog response.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelCatalog {
    pub(crate) models: Vec<String>,
    pub(crate) details: Vec<ModelInfo>,
}

impl ModelCatalog {
    /// Id to window map for compaction and the meter.
    pub(crate) fn windows(&self) -> HashMap<String, u32> {
        self.details
            .iter()
            .filter(|info| info.context_tokens > 0)
            .map(|info| (info.id.clone(), info.context_tokens))
            .collect()
    }
}

/// Keep valid, unique ids. Stop at [`MAX_MODELS`].
/// Every id gets a [`ModelInfo`] with an effective window and reasoning list.
pub(crate) fn model_catalog(entries: &[Value]) -> ModelCatalog {
    let mut models = Vec::new();
    let mut details = Vec::new();
    for entry in entries {
        if models.len() == MAX_MODELS {
            break;
        }
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !crate::config::valid_model(id) || models.iter().any(|seen| seen == id) {
            continue;
        }
        details.push(model_info(id, context_tokens(entry)));
        models.push(id.to_string());
    }
    ModelCatalog { models, details }
}

/// Effective window, reasoning levels, and embedding flag for one model id.
pub(crate) fn model_info(id: &str, known: Option<u32>) -> ModelInfo {
    let context_tokens = crate::turns::model_budget(id, known).context_tokens;
    ModelInfo {
        id: id.to_string(),
        context_tokens,
        reasoning_levels: reasoning_levels(id),
        embedding: crate::turns::is_embedding_model(id),
    }
}

/// Levels the picker may offer. SuperGlue wins when it has a table.
pub(crate) fn reasoning_levels(model: &str) -> Vec<String> {
    let levels = superglue::chat::reasoning::supported_reasoning_efforts(model);
    if levels.is_empty() {
        crate::config::THINKING_LEVELS
            .iter()
            .map(|level| (*level).to_string())
            .collect()
    } else {
        levels.iter().map(|level| (*level).to_string()).collect()
    }
}

/// Ids and windows from a gateway `{"data":[...]}` body.
pub(crate) fn catalog_from_body(body: &Value) -> Result<ModelCatalog, &'static str> {
    let Some(entries) = body.get("data").and_then(Value::as_array) else {
        return Err("model catalog failed");
    };
    Ok(model_catalog(entries))
}

/// Fetch the catalog. The error string is safe to log.
pub(crate) async fn fetch_model_catalog() -> Result<ModelCatalog, String> {
    if let Some(catalog) = fresh_catalog() {
        return Ok(catalog);
    }
    let key = gateway_key().map_err(str::to_string)?;
    let url = catalog_url();
    if !allowed_gateway_url(&url) {
        return Err("model catalog failed".to_string());
    }
    let http = superglue::http::HttpClient::new(superglue::http::ClientConfig::default())
        .map_err(|err| crate::fault::safe_error(&err))?;
    let authorization = format!("Bearer {}", key.expose_secret());
    let bytes = match http
        .get_with_headers(&url, Some(&[("authorization", authorization.as_str())]))
        .await
    {
        Ok(bytes) => bytes,
        Err(err) => return Err(safe_gateway_error(&err, key.expose_secret())),
    };
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(body) => body,
        Err(_) => return Err("model catalog failed".to_string()),
    };
    let catalog = catalog_from_body(&body).map_err(str::to_string)?;
    store_catalog(&catalog);
    Ok(catalog)
}

/// Catalog URL. Origin first, then public gateway, then the default host.
fn catalog_url() -> String {
    if let Some(url) = env_url(GATEWAY_MODELS_URL) {
        return url;
    }
    if let Some(base) = env_url(GATEWAY_ORIGIN_URL).or_else(|| env_url(GATEWAY_URL)) {
        return join_models_path(&base);
    }
    DEFAULT_GATEWAY_MODELS.to_string()
}

/// Gateway base URL and key when both `SUPERGLUE_GATEWAY_URL` and
/// `SUPERGLUE_GATEWAY_KEY` are configured and pass URL validation.
pub(crate) fn gateway_route() -> Option<(String, SecretString)> {
    let url = env_url(GATEWAY_URL)?;
    let key = gateway_key().ok()?;
    if !allowed_gateway_url(&url) {
        tracing::warn!("ignoring invalid SUPERGLUE_GATEWAY_URL");
        return None;
    }
    Some((url, key))
}

fn env_url(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?.trim().to_string();
    if value.is_empty() { None } else { Some(value) }
}

fn join_models_path(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/v1/models") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/models")
    } else {
        format!("{base}/v1/models")
    }
}

fn context_tokens(entry: &Value) -> Option<u32> {
    let value = entry.get("context_length")?;
    let n = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))?;
    u32::try_from(n).ok().filter(|n| *n > 0)
}

fn gateway_key() -> Result<SecretString, &'static str> {
    match std::env::var(GATEWAY_KEY) {
        Ok(key) => {
            let key = key.trim().to_string();
            if key.is_empty() {
                Err("gateway key is missing")
            } else {
                Ok(SecretString::from(key))
            }
        }
        Err(_) => Err("gateway key is missing"),
    }
}

/// Allow only HTTPS URLs or loopback HTTP URLs, with no embedded credentials or whitespace.
pub(crate) fn allowed_gateway_url(url: &str) -> bool {
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) || url.contains('@') {
        return false;
    }
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    host == "localhost"
        || host.starts_with("localhost:")
        || host == "127.0.0.1"
        || host.starts_with("127.0.0.1:")
        || host == "[::1]"
        || host.starts_with("[::1]:")
}

struct CachedCatalog {
    at: Instant,
    catalog: ModelCatalog,
}

fn catalog_cache() -> &'static Mutex<Option<CachedCatalog>> {
    static CACHE: Mutex<Option<CachedCatalog>> = Mutex::new(None);
    &CACHE
}

fn fresh_catalog() -> Option<ModelCatalog> {
    let guard = catalog_cache().lock().ok()?;
    let cached = guard.as_ref()?;
    if cached.at.elapsed() > Duration::from_secs(30) {
        return None;
    }
    Some(cached.catalog.clone())
}

fn store_catalog(catalog: &ModelCatalog) {
    if let Ok(mut guard) = catalog_cache().lock() {
        *guard = Some(CachedCatalog {
            at: Instant::now(),
            catalog: catalog.clone(),
        });
    }
}

fn safe_gateway_error(err: &impl std::fmt::Display, key: &str) -> String {
    let cleaned = err.to_string().replace(key, "");
    crate::fault::safe_error(&cleaned)
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_MODELS, allowed_gateway_url, catalog_from_body, join_models_path, model_catalog,
        model_info, safe_gateway_error,
    };
    use serde_json::json;

    #[test]
    fn models_path_appends_once() {
        assert_eq!(
            join_models_path("http://44.239.208.178"),
            "http://44.239.208.178/v1/models"
        );
        assert_eq!(
            join_models_path("http://44.239.208.178/v1/models"),
            "http://44.239.208.178/v1/models"
        );
        assert_eq!(
            join_models_path("https://gateway.myharn.sh/"),
            "https://gateway.myharn.sh/v1/models"
        );
        assert_eq!(
            join_models_path("https://gateway.myharn.sh/v1/"),
            "https://gateway.myharn.sh/v1/models"
        );
    }

    #[test]
    fn model_ids_skip_bad_names_and_cap() {
        let mut entries = vec![
            json!({"id": "openai:ok"}),
            json!({"id": "bad name"}),
            json!({"id": "openai:ok"}),
            json!({"no": "id"}),
        ];
        for n in 0..600 {
            entries.push(json!({"id": format!("openai:m{n}")}));
        }
        let catalog = model_catalog(&entries);
        assert_eq!(
            catalog.models.first().map(String::as_str),
            Some("openai:ok")
        );
        assert_eq!(catalog.models.len(), MAX_MODELS);
        assert!(catalog.models.iter().all(|id| !id.contains(' ')));
        assert_eq!(catalog.details.len(), MAX_MODELS);
        assert!(catalog.details.iter().all(|info| info.context_tokens > 0));
    }

    #[test]
    fn catalog_body_uses_the_data_array() {
        let body = json!({"object": "list", "data": [{"id": "openai:luna"}]});
        let catalog = match catalog_from_body(&body) {
            Ok(catalog) => catalog,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(catalog.models, vec!["openai:luna".to_string()]);
        assert_eq!(catalog.details.len(), 1);
        assert!(catalog_from_body(&json!({})).is_err());
    }

    #[test]
    fn catalog_keeps_valid_context_windows() {
        let catalog = model_catalog(&[
            json!({"id": "openrouter:deepseek/deepseek-v4.1-flash", "context_length": 1_048_576}),
            json!({"id": "openai:gpt-4o"}),
            json!({"id": "openai:zero", "context_length": 0}),
            json!({"id": "openai:overflow", "context_length": u64::from(u32::MAX) + 1}),
            json!({"id": "openai:negative", "context_length": -1}),
        ]);
        assert_eq!(
            catalog.models,
            vec![
                "openrouter:deepseek/deepseek-v4.1-flash".to_string(),
                "openai:gpt-4o".to_string(),
                "openai:zero".to_string(),
                "openai:overflow".to_string(),
                "openai:negative".to_string(),
            ]
        );
        assert_eq!(catalog.details.len(), 5);
        assert_eq!(
            catalog.details[0].id,
            "openrouter:deepseek/deepseek-v4.1-flash"
        );
        assert_eq!(catalog.details[0].context_tokens, 1_048_576);
        assert_eq!(catalog.details[1].context_tokens, 128_000);
        let windows = catalog.windows();
        assert_eq!(
            windows.get("openrouter:deepseek/deepseek-v4.1-flash"),
            Some(&1_048_576)
        );
    }

    #[test]
    fn gpt6_publishes_superglue_reasoning_levels() {
        let info = model_info("openai:gpt-6-luna", None);
        assert_eq!(info.context_tokens, 128_000);
        assert_eq!(
            info.reasoning_levels,
            ["none", "minimal", "low", "medium", "high", "xhigh"]
        );
        assert!(!info.embedding);
    }

    #[test]
    fn catalog_urls_allow_https_and_loopback_http_only() {
        assert!(allowed_gateway_url("https://gateway.myharn.sh/v1/models"));
        assert!(allowed_gateway_url("http://127.0.0.1:8080/v1/models"));
        assert!(!allowed_gateway_url("http://44.239.208.178/v1/models"));
        assert!(!allowed_gateway_url(
            "https://user:pass@gateway.myharn.sh/v1/models"
        ));
    }

    #[test]
    fn embedding_flag_follows_server_classifier() {
        let info = model_info("openai:text-embedding-3-small", None);
        assert!(info.embedding);
        assert!(model_info("groq:embedding:*", None).embedding);
    }

    #[test]
    fn a_gateway_error_drops_the_key() {
        let line = safe_gateway_error(&"upstream rejected test-secret-value", "test-secret-value");
        assert!(!line.contains("test-secret-value"));
    }
}
