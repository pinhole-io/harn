//! Model list for loopback `GET /v1/models`.
//!
//! A `SUPERGLUE_GATEWAY_KEY` sends the call to the gateway. The key is not logged.
//! With no gateway key, `OPENAI_API_KEY` or `OPENAI_BASE_URL` sends the call to
//! OpenAI. Bare OpenAI ids gain an `openai:` prefix. A huge catalog is cut at
//! [`MAX_MODELS`]. The body is model ids and known windows.
//!
//! Prefer [`SUPERGLUE_GATEWAY_ORIGIN_URL`] so the gateway catalog skips Cloudflare.
//! The public `https://gateway.myharn.sh/v1/models` path has been observed to drop
//! `context_length` and return a different model set than the origin.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use harn_protocol::v1::ModelInfo;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

/// Fallback when no gateway URL is set in the environment.
const DEFAULT_GATEWAY_MODELS: &str = "https://gateway.myharn.sh/v1/models";
/// OpenAI list used when no gateway key is set.
const DEFAULT_OPENAI_MODELS: &str = "https://api.openai.com/v1/models";

const GATEWAY_KEY: &str = "SUPERGLUE_GATEWAY_KEY";
const GATEWAY_MODELS_URL: &str = "SUPERGLUE_GATEWAY_MODELS_URL";
const GATEWAY_ORIGIN_URL: &str = "SUPERGLUE_GATEWAY_ORIGIN_URL";
const GATEWAY_URL: &str = "SUPERGLUE_GATEWAY_URL";
const OPENAI_API_KEY: &str = "OPENAI_API_KEY";
const OPENAI_BASE_URL: &str = "OPENAI_BASE_URL";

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

/// Levels the picker may offer for a tool-using turn.
///
/// OpenAI turns use `/v1/responses`, so they publish SuperGlue's full
/// [`supported_reasoning_efforts`](superglue::chat::reasoning::supported_reasoning_efforts)
/// table. Non-OpenAI providers keep the Chat Completions tool table.
/// An empty table keeps every configured level, because the model family is unknown.
pub(crate) fn reasoning_levels(model: &str) -> Vec<String> {
    let levels = if superglue::providers::parse_model_ref(model).provider
        == superglue::providers::ProviderId::OpenAi
    {
        superglue::chat::reasoning::supported_reasoning_efforts(model)
    } else {
        superglue::chat::reasoning::chat_tool_reasoning_efforts(model)
    };
    if levels.is_empty() {
        crate::config::THINKING_LEVELS
            .iter()
            .map(|level| (*level).to_string())
            .collect()
    } else {
        levels.iter().map(|level| (*level).to_string()).collect()
    }
}

/// `thinking` is allowed for `model` on a tool-using turn.
///
/// An empty thinking value is allowed. An empty table allows every level.
pub(crate) fn accepts_thinking(model: &str, thinking: &str) -> bool {
    let thinking = thinking.trim();
    if thinking.is_empty() {
        return true;
    }
    let levels = reasoning_levels(model);
    levels.is_empty() || levels.iter().any(|level| level == thinking)
}

/// `thinking` when `model` accepts it. Otherwise the first published level.
///
/// An empty thinking value stays empty. The caller supplies the default.
pub(crate) fn accepted_thinking(model: &str, thinking: &str) -> String {
    let thinking = thinking.trim();
    if thinking.is_empty() {
        return String::new();
    }
    let levels = reasoning_levels(model);
    if levels.is_empty() || levels.iter().any(|level| level == thinking) {
        return thinking.to_string();
    }
    levels
        .into_iter()
        .next()
        .unwrap_or_else(|| thinking.to_string())
}

/// Where one catalog id came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogKind {
    /// Gateway ids already use `provider:model`.
    Gateway,
    /// OpenAI returns the bare model id.
    OpenAi,
}

/// Resolved list URL and bearer token.
struct ResolvedCatalog {
    url: String,
    key: Option<SecretString>,
    kind: CatalogKind,
}

/// Inputs for [`resolve_catalog_parts`]. Empty strings count as unset.
struct CatalogEnv<'a> {
    gateway_key: Option<&'a str>,
    models_url: Option<&'a str>,
    origin_url: Option<&'a str>,
    gateway_url: Option<&'a str>,
    openai_key: Option<&'a str>,
    openai_base: Option<&'a str>,
}

/// Ids and windows from a gateway `{"data":[...]}` body.
#[cfg(test)]
pub(crate) fn catalog_from_body(body: &Value) -> Result<ModelCatalog, &'static str> {
    catalog_from_kind(body, CatalogKind::Gateway)
}

fn catalog_from_kind(body: &Value, kind: CatalogKind) -> Result<ModelCatalog, &'static str> {
    let Some(entries) = body.get("data").and_then(Value::as_array) else {
        return Err("model catalog failed");
    };
    match kind {
        CatalogKind::Gateway => Ok(model_catalog(entries)),
        CatalogKind::OpenAi => {
            let qualified: Vec<Value> = entries.iter().map(qualify_openai_entry).collect();
            Ok(model_catalog(&qualified))
        }
    }
}

/// OpenAI list entries are `gpt-6-luna`. The desk stores `openai:gpt-6-luna`.
fn qualify_openai_entry(entry: &Value) -> Value {
    let Some(id) = entry.get("id").and_then(Value::as_str) else {
        return entry.clone();
    };
    if id.contains(':') {
        return entry.clone();
    }
    let mut copy = entry.clone();
    if let Some(object) = copy.as_object_mut() {
        object.insert("id".to_string(), Value::String(format!("openai:{id}")));
    }
    copy
}

/// Fetch the catalog. The error string is safe to log.
pub(crate) async fn fetch_model_catalog() -> Result<ModelCatalog, String> {
    let endpoint = resolve_catalog_endpoint().map_err(str::to_string)?;
    if !allowed_gateway_url(&endpoint.url) {
        return Err("model catalog failed".to_string());
    }
    if let Some(catalog) = fresh_catalog(&endpoint.url) {
        return Ok(catalog);
    }
    let http = superglue::http::HttpClient::new(superglue::http::ClientConfig::default())
        .map_err(|err| crate::fault::safe_error(&err))?;
    let raw_key = endpoint
        .key
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .unwrap_or("");
    let authorization = (!raw_key.is_empty()).then(|| format!("Bearer {raw_key}"));
    let headers: Vec<(&str, &str)> = match authorization.as_deref() {
        Some(auth) => vec![("authorization", auth)],
        None => Vec::new(),
    };
    let request_headers = (!headers.is_empty()).then_some(headers.as_slice());
    let bytes = match http.get_with_headers(&endpoint.url, request_headers).await {
        Ok(bytes) => bytes,
        Err(err) => return Err(safe_gateway_error(&err, raw_key)),
    };
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(body) => body,
        Err(_) => return Err("model catalog failed".to_string()),
    };
    let catalog = catalog_from_kind(&body, endpoint.kind).map_err(str::to_string)?;
    store_catalog(&endpoint.url, &catalog);
    Ok(catalog)
}

/// Gateway list when `SUPERGLUE_GATEWAY_KEY` is set. Otherwise the OpenAI list.
fn resolve_catalog_endpoint() -> Result<ResolvedCatalog, &'static str> {
    let gateway_key = env_url(GATEWAY_KEY);
    let models_url = env_url(GATEWAY_MODELS_URL);
    let origin_url = env_url(GATEWAY_ORIGIN_URL);
    let gateway_url = env_url(GATEWAY_URL);
    let openai_key = env_url(OPENAI_API_KEY);
    let openai_base = env_url(OPENAI_BASE_URL);
    resolve_catalog_parts(CatalogEnv {
        gateway_key: gateway_key.as_deref(),
        models_url: models_url.as_deref(),
        origin_url: origin_url.as_deref(),
        gateway_url: gateway_url.as_deref(),
        openai_key: openai_key.as_deref(),
        openai_base: openai_base.as_deref(),
    })
}

fn resolve_catalog_parts(env: CatalogEnv<'_>) -> Result<ResolvedCatalog, &'static str> {
    if let Some(key) = nonempty(env.gateway_key) {
        return Ok(ResolvedCatalog {
            url: gateway_models_url(env.models_url, env.origin_url, env.gateway_url),
            key: Some(SecretString::from(key.to_string())),
            kind: CatalogKind::Gateway,
        });
    }
    let openai_key = nonempty(env.openai_key);
    if let Some(base) = nonempty(env.openai_base) {
        return Ok(ResolvedCatalog {
            url: join_models_path(base),
            key: openai_key.map(|key| SecretString::from(key.to_string())),
            kind: CatalogKind::OpenAi,
        });
    }
    if let Some(key) = openai_key {
        return Ok(ResolvedCatalog {
            url: DEFAULT_OPENAI_MODELS.to_string(),
            key: Some(SecretString::from(key.to_string())),
            kind: CatalogKind::OpenAi,
        });
    }
    Err("model catalog credentials are missing")
}

/// Gateway catalog URL. An explicit models URL wins, then origin, then the public host.
fn gateway_models_url(
    models_url: Option<&str>,
    origin_url: Option<&str>,
    gateway_url: Option<&str>,
) -> String {
    if let Some(url) = nonempty(models_url) {
        return url.to_string();
    }
    if let Some(base) = nonempty(origin_url).or_else(|| nonempty(gateway_url)) {
        return join_models_path(base);
    }
    DEFAULT_GATEWAY_MODELS.to_string()
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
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
    url: String,
    catalog: ModelCatalog,
}

fn catalog_cache() -> &'static Mutex<Option<CachedCatalog>> {
    static CACHE: Mutex<Option<CachedCatalog>> = Mutex::new(None);
    &CACHE
}

fn fresh_catalog(url: &str) -> Option<ModelCatalog> {
    let guard = catalog_cache().lock().ok()?;
    let cached = guard.as_ref()?;
    if cached.url != url || cached.at.elapsed() > Duration::from_secs(30) {
        return None;
    }
    Some(cached.catalog.clone())
}

fn store_catalog(url: &str, catalog: &ModelCatalog) {
    if let Ok(mut guard) = catalog_cache().lock() {
        *guard = Some(CachedCatalog {
            at: Instant::now(),
            url: url.to_string(),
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
    use secrecy::ExposeSecret;
    use serde_json::json;

    use super::{
        CatalogEnv, CatalogKind, MAX_MODELS, allowed_gateway_url, catalog_from_body,
        catalog_from_kind, join_models_path, model_catalog, model_info, resolve_catalog_parts,
        safe_gateway_error,
    };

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
    fn gpt6_luna_publishes_full_responses_levels_and_astra_drops_none() {
        let luna = model_info("openai:gpt-6-luna", None);
        assert_eq!(luna.context_tokens, 128_000);
        assert_eq!(
            luna.reasoning_levels,
            ["none", "minimal", "low", "medium", "high", "xhigh"]
        );
        assert!(!luna.embedding);
        assert!(super::accepts_thinking("openai:gpt-6-luna", "high"));

        let astra = model_info("openai:gpt-6.3-astra", None);
        assert_eq!(astra.reasoning_levels, ["low", "medium", "high", "xhigh"]);
        assert!(!super::accepts_thinking("openai:gpt-6.3-astra", "none"));
        assert_eq!(
            super::accepted_thinking("openai:gpt-6.3-astra", "none"),
            "low"
        );
        assert_eq!(
            model_info("openai:gpt-5.4", None).reasoning_levels,
            ["none", "minimal", "low", "medium", "high", "xhigh"]
        );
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

    #[test]
    fn openai_catalog_prefixes_bare_ids_and_keeps_the_window() {
        let body = json!({
            "data": [
                {"id": "gpt-6-luna", "context_length": 128_000},
                {"id": "openai:gpt-6-luna"},
                {"id": "text-embedding-3-small"},
            ]
        });
        let catalog = match catalog_from_kind(&body, CatalogKind::OpenAi) {
            Ok(catalog) => catalog,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(
            catalog.models,
            vec![
                "openai:gpt-6-luna".to_string(),
                "openai:text-embedding-3-small".to_string(),
            ]
        );
        assert_eq!(catalog.details[0].context_tokens, 128_000);
        assert!(catalog.details[1].embedding);
    }

    #[test]
    fn openai_key_lists_the_default_openai_host() {
        let resolved = match resolve_catalog_parts(CatalogEnv {
            gateway_key: None,
            models_url: None,
            origin_url: None,
            gateway_url: None,
            openai_key: Some("sk-test"),
            openai_base: None,
        }) {
            Ok(resolved) => resolved,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(resolved.kind, CatalogKind::OpenAi);
        assert_eq!(resolved.url, "https://api.openai.com/v1/models");
        let key = resolved.key.unwrap_or_else(|| panic!("openai key"));
        assert_eq!(key.expose_secret(), "sk-test");
    }

    #[test]
    fn openai_base_url_sets_the_list_path() {
        let resolved = match resolve_catalog_parts(CatalogEnv {
            gateway_key: Some(" "),
            models_url: None,
            origin_url: None,
            gateway_url: Some("https://gateway.myharn.sh"),
            openai_key: None,
            openai_base: Some("https://api.openai.com/v1/"),
        }) {
            Ok(resolved) => resolved,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(resolved.kind, CatalogKind::OpenAi);
        assert_eq!(resolved.url, "https://api.openai.com/v1/models");
        assert!(resolved.key.is_none());
    }

    #[test]
    fn gateway_key_keeps_the_gateway_list() {
        let resolved = match resolve_catalog_parts(CatalogEnv {
            gateway_key: Some("sgw-test"),
            models_url: None,
            origin_url: Some("https://origin.example"),
            gateway_url: Some("https://gateway.myharn.sh"),
            openai_key: Some("sk-test"),
            openai_base: Some("https://api.openai.com"),
        }) {
            Ok(resolved) => resolved,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(resolved.kind, CatalogKind::Gateway);
        assert_eq!(resolved.url, "https://origin.example/v1/models");
        let key = resolved.key.unwrap_or_else(|| panic!("gateway key"));
        assert_eq!(key.expose_secret(), "sgw-test");
    }

    #[test]
    fn missing_catalog_credentials_fail() {
        let err = match resolve_catalog_parts(CatalogEnv {
            gateway_key: None,
            models_url: None,
            origin_url: None,
            gateway_url: None,
            openai_key: Some("  "),
            openai_base: None,
        }) {
            Ok(_) => panic!("missing credentials"),
            Err(err) => err,
        };
        assert_eq!(err, "model catalog credentials are missing");
    }
}
