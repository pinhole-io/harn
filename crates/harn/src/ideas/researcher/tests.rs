use super::*;
use axum::Router;
use axum::routing::get;
use charlotte::SearchBackendKind;
use tokio::net::TcpListener;

struct FixedEmbedder;

#[async_trait]
impl TextEmbedder for FixedEmbedder {
    fn model_id(&self) -> &str {
        "test-embed"
    }
    fn dimensions(&self) -> usize {
        4
    }
    async fn embed_texts(
        &self,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, charlotte::CharlotteError> {
        Ok(texts
            .iter()
            .map(|t| {
                if t.to_ascii_lowercase().contains("kv cache") {
                    vec![1.0, 0.2, 0.0, 0.0]
                } else {
                    vec![0.1, 0.9, 0.0, 0.0]
                }
            })
            .collect())
    }
}

async fn spawn_searxng_stub() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/search",
            get(|| async {
                axum::Json(serde_json::json!({
                    "results": [
                        {
                            "title": "KV Cache Eviction Benchmark",
                            "url": "https://example.org/kv-cache-eviction",
                            "content": "Evaluates KV cache eviction on long prompts.",
                            "engine": "pubmed"
                        }
                    ],
                    "unresponsive_engines": [["google scholar", "blocked"]]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({
                    "id": "chatcmpl-test",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "PLAN: search\nSYNTHESIS: KV cache eviction reduces memory pressure."
                        },
                        "finish_reason": "stop"
                    }]
                }))
            }),
        )
        .route(
            "/v1/systemone",
            axum::routing::post(|| async {
                let mut answers = serde_json::Map::new();
                answers.insert(
                    "coherent".into(),
                    serde_json::json!({ "type": "noul", "noul": 0.96 }),
                );
                for index in 0..20 {
                    answers.insert(
                        format!("keep_{index}"),
                        serde_json::json!({ "type": "noul", "noul": 0.96 }),
                    );
                }
                axum::Json(serde_json::json!({
                    "model": "jev-latest",
                    "answers": answers,
                    "usage": { "input_tokens": 8, "output_tokens": 2 }
                }))
            }),
        )
        .route(
            "/v1/responses",
            axum::routing::post(|| async {
                (
                    [("content-type", "text/event-stream")],
                    "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"PLAN: search\\nSYNTHESIS: KV cache eviction reduces memory pressure.\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"output\":[],\"usage\":{\"input_tokens\":3,\"output_tokens\":2,\"total_tokens\":5}}}\n\n",
                )
            }),
        );
    let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
        panic!("bind stub listener");
    };
    let Ok(addr) = listener.local_addr() else {
        panic!("local addr");
    };
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn check_prior_work_maps_searxng_matches_and_incomplete_flag() {
    let (uri, handle) = spawn_searxng_stub().await;

    let Ok(http) = HttpClient::new(superglue::http::ClientConfig::default()) else {
        panic!("http client");
    };
    let search = SearchConfig::new(
        SearchBackendKind::Searxng,
        uri.clone(),
        std::time::Duration::from_millis(10),
    );
    let policy = UrlPolicy {
        allow_host_suffixes: Vec::new(),
        block_private_ips: false,
    };
    let chat = ChatOptions::new(&uri, "test-key", "gpt-test");
    let researcher = CharlotteIdeaResearcher::with_components(
        http,
        search,
        policy,
        chat,
        Arc::new(FixedEmbedder),
        None,
    );

    let Ok(check) = researcher
        .check_prior_work("KV cache eviction", "drop cold attention heads")
        .await
    else {
        panic!("prior work check");
    };
    handle.abort();
    assert!(!check.queries.is_empty());
    assert!(!check.matches.is_empty());
    assert!(
        check
            .matches
            .iter()
            .any(|m| m.url == "https://example.org/kv-cache-eviction")
    );
}

#[tokio::test]
async fn research_pass_returns_grounded_sources_and_notes() {
    let (uri, handle) = spawn_searxng_stub().await;
    let Ok(http) = HttpClient::new(superglue::http::ClientConfig::default()) else {
        panic!("http client");
    };
    let search = SearchConfig::new(
        SearchBackendKind::Searxng,
        uri.clone(),
        std::time::Duration::from_millis(10),
    );
    let policy = UrlPolicy {
        allow_host_suffixes: Vec::new(),
        block_private_ips: false,
    };
    let chat = ChatOptions::new(&uri, "test-key", "gpt-test");
    let researcher = CharlotteIdeaResearcher::with_components(
        http,
        search,
        policy,
        chat,
        Arc::new(FixedEmbedder),
        None,
    );

    let Ok(pass) = researcher
        .research_pass(&porque::ideas::ResearchPassRequest::global(
            ResearchPassKind::AnalogousDomains,
            "KV cache eviction",
            1,
            "",
        ))
        .await
    else {
        panic!("research pass");
    };
    handle.abort();
    assert!(pass.query.contains("analogous domains"));
    assert!(!pass.notes.trim().is_empty());
    assert!(
        pass.sources
            .iter()
            .any(|s| s.url == "https://example.org/kv-cache-eviction")
    );
}

#[tokio::test]
async fn expand_idea_research_uses_topic_research_and_existing_sources() {
    let (uri, handle) = spawn_searxng_stub().await;
    let Ok(http) = HttpClient::new(superglue::http::ClientConfig::default()) else {
        panic!("http client");
    };
    let search = SearchConfig::new(
        SearchBackendKind::Searxng,
        uri.clone(),
        std::time::Duration::from_millis(10),
    );
    let policy = UrlPolicy {
        allow_host_suffixes: Vec::new(),
        block_private_ips: false,
    };
    let mut creds = superglue::providers::ProviderCredentials::new();
    creds.insert_key(superglue::providers::ProviderId::TypeSafe, "ts-test");
    creds.insert_base_url(superglue::providers::ProviderId::TypeSafe, uri.clone());
    let mut chat = ChatOptions::new(&uri, "test-key", "gpt-test");
    chat.provider_credentials = Some(Arc::new(creds));
    let researcher = CharlotteIdeaResearcher::with_components(
        http,
        search,
        policy,
        chat,
        Arc::new(FixedEmbedder),
        None,
    );

    let request = porque::ideas::IdeaExpandRequest {
        claim: "KV cache eviction for long prompts".into(),
        mechanism: "Drop cold attention heads first".into(),
        prior_notes: "Existing evidence from https://example.org/old-kv".into(),
        existing_urls: vec!["https://example.org/old-kv".into()],
    };
    let query = expand_query(&request);
    let answers = expand_answers(&request);
    assert!(query.contains("KV cache eviction for long prompts"));
    assert!(query.contains("Drop cold attention heads first"));
    assert!(
        answers
            .iter()
            .any(|(_, answer)| answer.contains("https://example.org/old-kv"))
    );

    let pass = match researcher.expand_idea_research(&request).await {
        Ok(pass) => pass,
        Err(err) => panic!("expand research: {err}"),
    };
    handle.abort();
    assert!(pass.query.contains("KV cache eviction"));
    assert!(pass.query.contains("Drop cold attention heads"));
    assert!(!pass.notes.trim().is_empty());
    assert!(pass.notes.contains("Novelty"));
    assert!(pass.prior_work_verdict.is_some());
}

#[test]
fn pass_queries_keep_parent_topic_for_facet_and_spark_jobs() {
    let facet = pass_queries(&porque::ideas::ResearchPassRequest {
        pass: ResearchPassKind::Topic,
        topic: "KV cache eviction".into(),
        facet_id: Some("latency".into()),
        facet_question: Some("how to keep p95 under 20ms".into()),
        spark_query: None,
        round: 1,
        prior_notes: "constraint: offline".into(),
    });
    assert_eq!(facet.0, "how to keep p95 under 20ms");
    assert!(facet.1.contains("Parent topic: KV cache eviction"));
    assert!(
        facet
            .1
            .contains("Facet question: how to keep p95 under 20ms")
    );
    assert!(facet.1.contains("constraint: offline"));

    let spark = pass_queries(&porque::ideas::ResearchPassRequest {
        pass: ResearchPassKind::Topic,
        topic: "KV cache eviction".into(),
        facet_id: None,
        facet_question: None,
        spark_query: Some("wavelet bloom hybrid".into()),
        round: 2,
        prior_notes: String::new(),
    });
    assert_eq!(spark.0, "wavelet bloom hybrid");
    assert!(spark.1.contains("Parent topic: KV cache eviction"));
    assert!(spark.1.contains("Spark follow-up: wavelet bloom hybrid"));
}

#[test]
fn from_porque_config_rejects_lexical_embedder() {
    let cfg = porque::config::PorqueConfig {
        database_url: "postgres://postgres:postgres@127.0.0.1:5432/porque".to_string(),
        redis_url: None,
        qdrant_url: None,
        qdrant_collection: "porque_memories".to_string(),
        qdrant_dims: 1536,
        openai_api_key: Some("test-key".to_string()),
        openai_base_url: "https://api.openai.com".to_string(),
        openai_model: "openai:gpt-4o-mini".to_string(),
        embedding_model: "openai:text-embedding-3-small".to_string(),
        embedder_kind: "lexical".to_string(),
        bind_addr: "127.0.0.1:0".to_string(),
        turns_enabled: false,
        consolidation_enabled: false,
        clickhouse_url: None,
        admin_enabled: false,
        graphiti_url: None,
        graphiti_max_facts: 10,
        graphiti_ingest_enabled: false,
        graphiti_read_timeout_ms: 5000,
        graphiti_ingest_timeout_ms: 15000,
        typesafe_api_key: None,
        typesafe_base_url: None,
        gateway_url: None,
        gateway_key: None,
        system_one_model: String::new(),
        api_token: None,
        tls_cert_path: None,
        tls_key_path: None,
    };
    let err = match CharlotteIdeaResearcher::from_porque_config(&cfg) {
        Ok(_) => panic!("expected lexical rejection"),
        Err(err) => err,
    };
    assert!(err.contains("real embeddings"));
}
