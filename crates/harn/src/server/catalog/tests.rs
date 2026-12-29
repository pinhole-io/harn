use secrecy::ExposeSecret;
use serde_json::json;

use super::{
    CatalogEnv, CatalogKind, MAX_MODELS, allowed_gateway_url, catalog_from_body, catalog_from_kind,
    join_models_path, model_catalog, model_info, resolve_catalog_parts, safe_gateway_error,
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
