//! Charlotte-backed [`IdeaResearcher`] adapter with paper library caching.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use charlotte::{
    DEFAULT_PAPERS_COLLECTION, Paper, PaperLibrary, PaperReadTarget, PaperSearchOptions,
    PriorWorkOptions, Qdrant, ResearchEvent, ResearchGraphWatch, ResearchNode, SearchConfig,
    SuperGlueEmbedder, TextEmbedder, UrlPolicy, canonical_paper_id, find_prior_work,
    http_client_from_env, read_paper, research_chat_options_from, run_research_graph,
    search_config_from_env, search_papers, url_policy_from_env,
};
use porque::ideas::{
    IdeaError, IdeaResearcher, IdeaSource, PriorWorkCandidate, PriorWorkCheck, ResearchPassKind,
    ResearchPassOutput,
};
use superglue::chat::ChatOptions;
use superglue::http::HttpClient;
use tokio_util::sync::CancellationToken;

const MAX_GRAPH_ROUNDS: u32 = 6;
const MAX_CACHED_PAPERS_PER_PASS: usize = 2;
const MAX_PRIOR_NOTES_CHARS: usize = 600;
const MAX_NOTES_CHARS: usize = 8_000;

/// Research adapter connecting Porque's ideas engine to Charlotte web search,
/// paper search/reading, `find_prior_work`, and the Qdrant paper library.
#[derive(Clone)]
pub struct CharlotteIdeaResearcher {
    http: HttpClient,
    search: SearchConfig,
    policy: UrlPolicy,
    chat_options: ChatOptions,
    embedder: Arc<dyn TextEmbedder>,
    library: Option<Arc<PaperLibrary>>,
}

impl CharlotteIdeaResearcher {
    /// Build from explicit Charlotte and SuperGlue components.
    pub fn with_components(
        http: HttpClient,
        search: SearchConfig,
        policy: UrlPolicy,
        chat_options: ChatOptions,
        embedder: Arc<dyn TextEmbedder>,
        library: Option<Arc<PaperLibrary>>,
    ) -> Self {
        Self {
            http,
            search,
            policy,
            chat_options,
            embedder,
            library,
        }
    }

    /// Build from [`porque::config::PorqueConfig`] and Charlotte environment settings.
    ///
    /// Fails closed when real embeddings or an OpenAI key are absent; Qdrant is optional
    /// (paper search and reading continue if Qdrant is unconfigured or unreachable).
    pub fn from_porque_config(config: &porque::config::PorqueConfig) -> Result<Self, String> {
        if config.embedder_kind.eq_ignore_ascii_case("lexical") {
            return Err(
                "real embeddings are required for ideas runs; set PORQUE_EMBEDDER=openai"
                    .to_string(),
            );
        }
        let api_key = config
            .openai_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "OPENAI_API_KEY must be set for ideas runs".to_string())?;

        let http = http_client_from_env().map_err(|err| crate::fault::safe_error(&err))?;
        let search = search_config_from_env().map_err(|err| crate::fault::safe_error(&err))?;
        let policy = url_policy_from_env();
        let chat_options = research_chat_options_from(
            api_key,
            &config.openai_base_url,
            &config.openai_model,
            4,
            None,
        )
        .map_err(|err| crate::fault::safe_error(&err))?;

        let embedder: Arc<dyn TextEmbedder> = Arc::new(
            SuperGlueEmbedder::new(
                http.clone(),
                &config.openai_base_url,
                api_key,
                &config.embedding_model,
                config.qdrant_dims,
            )
            .map_err(|err| crate::fault::safe_error(&err))?,
        );

        let library = match config
            .qdrant_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(url) => match Qdrant::from_url(url).build() {
                Ok(client) => match PaperLibrary::new(
                    Arc::new(client),
                    DEFAULT_PAPERS_COLLECTION,
                    Arc::clone(&embedder),
                ) {
                    Ok(lib) => Some(Arc::new(lib)),
                    Err(err) => {
                        tracing::warn!(
                            error = %crate::fault::safe_error(&err),
                            "failed to initialize paper library; continuing without Qdrant cache"
                        );
                        None
                    }
                },
                Err(err) => {
                    tracing::warn!(
                        error = %crate::fault::safe_error(&err),
                        "failed to connect to Qdrant for paper library; continuing without cache"
                    );
                    None
                }
            },
            None => None,
        };

        Ok(Self::with_components(
            http,
            search,
            policy,
            chat_options,
            embedder,
            library,
        ))
    }

    /// Optional Qdrant paper library handle used for read-through caching.
    #[must_use]
    pub fn library(&self) -> Option<&Arc<PaperLibrary>> {
        self.library.as_ref()
    }

    async fn cache_paper_best_effort(&self, paper: &Paper, full_text: &str) {
        let Some(library) = &self.library else {
            return;
        };
        if full_text.trim().is_empty() {
            return;
        }
        let mut stored = paper.clone();
        if stored.id.trim().is_empty() {
            stored.id = canonical_paper_id(&stored);
        }
        if let Err(err) = library.add_paper(&stored, full_text).await {
            tracing::warn!(
                paper_id = %stored.id,
                error = %crate::fault::safe_error(&err),
                "paper library cache write failed"
            );
        }
    }
}

fn noop_plan(_: &str) {}

fn pass_queries(
    pass: ResearchPassKind,
    topic: &str,
    round: u32,
    prior_notes: &str,
) -> (String, String) {
    let trimmed = topic.trim();
    let (base_query, pass_goal) = match pass {
        ResearchPassKind::Topic => (trimmed.to_string(), trimmed.to_string()),
        ResearchPassKind::AnalogousDomains => (
            format!("{trimmed} analogous domains"),
            format!(
                "other fields and analogous domains with the same underlying problem as: {trimmed}"
            ),
        ),
        ResearchPassKind::FailedApproaches => (
            format!("{trimmed} limitations negative results failures"),
            format!("approaches that failed, negative results, and limitations for: {trimmed}"),
        ),
    };
    let mut graph_prompt = format!(
        "Research pass ({}, round {round}): {pass_goal}\n\
         Use papers and web sources. Report concrete mechanisms, failure modes, and exact source URLs.",
        pass.as_str()
    );
    let trimmed_prior = prior_notes.trim();
    if !trimmed_prior.is_empty() {
        let excerpt: String = trimmed_prior.chars().take(MAX_PRIOR_NOTES_CHARS).collect();
        graph_prompt.push_str("\n\nPrior round notes (avoid repeating obvious findings):\n");
        graph_prompt.push_str(&excerpt);
    }
    (base_query, graph_prompt)
}

fn push_unique_source(
    sources: &mut Vec<IdeaSource>,
    seen_urls: &mut HashSet<String>,
    title: &str,
    url: &str,
    source_kind: &str,
) {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    let norm = url.trim_end_matches('/').to_ascii_lowercase();
    if !seen_urls.insert(norm) {
        return;
    }
    let clean_title = if title.trim().is_empty() {
        url.to_string()
    } else {
        title.trim().to_string()
    };
    sources.push(IdeaSource {
        title: clean_title,
        url: url.to_string(),
        source: source_kind.to_string(),
    });
}

#[async_trait]
impl IdeaResearcher for CharlotteIdeaResearcher {
    async fn research_pass(
        &self,
        pass: ResearchPassKind,
        topic: &str,
        round: u32,
        prior_notes: &str,
    ) -> Result<ResearchPassOutput, IdeaError> {
        let pass_t0 = Instant::now();
        let (query, graph_prompt) = pass_queries(pass, topic, round, prior_notes);
        let mut sources = Vec::new();
        let mut seen_urls = HashSet::new();
        let mut sections = Vec::new();
        tracing::info!(
            pass = pass.as_str(),
            round = round,
            query = %query,
            "charlotte research_pass started"
        );

        // 1. Check the local Qdrant paper library first if configured.
        if let Some(library) = &self.library {
            match library.search_text(&query, 4).await {
                Ok(hits) if !hits.is_empty() => {
                    tracing::info!(
                        pass = pass.as_str(),
                        round = round,
                        hits = hits.len(),
                        "paper library hits found"
                    );
                    let mut lib_notes = String::from("## Stored paper library matches\n");
                    for hit in hits {
                        push_unique_source(
                            &mut sources,
                            &mut seen_urls,
                            &hit.title,
                            &hit.url,
                            "library",
                        );
                        lib_notes.push_str(&format!(
                            "- [{}]({}) ({}): {}\n",
                            hit.title, hit.url, hit.section, hit.text
                        ));
                    }
                    sections.push(lib_notes);
                }
                Ok(_) => {
                    tracing::debug!(
                        pass = pass.as_str(),
                        round = round,
                        "paper library lookup returned 0 hits"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        error = %crate::fault::safe_error(&err),
                        "paper library lookup skipped"
                    );
                }
            }
        }

        // 2. Run Charlotte's research graph (web + paper_search + paper_read).
        let captured_sources: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_sources = Arc::clone(&captured_sources);
        let graph_t0 = Instant::now();
        let pass_name = pass.as_str();
        let graph_res = run_research_graph(
            &graph_prompt,
            &[],
            CancellationToken::new(),
            self.chat_options.clone(),
            MAX_GRAPH_ROUNDS,
            ResearchGraphWatch {
                on_node: move |node: ResearchNode| {
                    tracing::info!(
                        pass = pass_name,
                        round = round,
                        node = ?node,
                        "research graph node"
                    );
                },
                on_plan: noop_plan,
                on_event: move |event| match event {
                    ResearchEvent::Query(ref q) => {
                        tracing::info!(
                            pass = pass_name,
                            round = round,
                            query = %q,
                            "research graph searching"
                        );
                    }
                    ResearchEvent::Reading(ref url) => {
                        tracing::info!(
                            pass = pass_name,
                            round = round,
                            url = %url,
                            "research graph reading"
                        );
                    }
                    ResearchEvent::Sources { query, pages } => {
                        tracing::info!(
                            pass = pass_name,
                            round = round,
                            query = %query,
                            pages = pages.len(),
                            "research graph received sources"
                        );
                        if let Ok(mut guard) = sink_sources.lock() {
                            for page in pages {
                                guard.push((page.title, page.url));
                            }
                        }
                    }
                    ResearchEvent::Phase { .. } => {}
                },
            },
        )
        .await;

        if let Ok(guard) = captured_sources.lock() {
            for (title, url) in guard.iter() {
                push_unique_source(&mut sources, &mut seen_urls, title, url, "research_graph");
            }
        }

        match graph_res {
            Ok(report) if !report.trim().is_empty() => {
                tracing::info!(
                    pass = pass.as_str(),
                    round = round,
                    elapsed_ms = graph_t0.elapsed().as_millis(),
                    report_chars = report.len(),
                    "research graph finished"
                );
                sections.push(report);
            }
            Ok(_) => {
                tracing::info!(
                    pass = pass.as_str(),
                    round = round,
                    elapsed_ms = graph_t0.elapsed().as_millis(),
                    "research graph finished empty"
                );
            }
            Err(err) => {
                tracing::warn!(
                    pass = pass.as_str(),
                    round = round,
                    elapsed_ms = graph_t0.elapsed().as_millis(),
                    error = %crate::fault::safe_error(&err),
                    "research graph failed; falling back to direct paper search"
                );
            }
        }

        // 3. Direct paper search + read-through cache into Qdrant library so papers persist across rounds/runs.
        let papers_t0 = Instant::now();
        let paper_opts = PaperSearchOptions {
            max_results_per_source: 4,
            max_total_results: 6,
            ..Default::default()
        };
        match search_papers(&self.http, &self.search, &query, &paper_opts).await {
            Ok(paper_res) => {
                tracing::info!(
                    pass = pass.as_str(),
                    round = round,
                    elapsed_ms = papers_t0.elapsed().as_millis(),
                    papers = paper_res.papers.len(),
                    failed_sources = paper_res.sources_failed.len(),
                    incomplete = paper_res.incomplete,
                    "direct paper search finished"
                );
                if !paper_res.sources_failed.is_empty() {
                    tracing::debug!(
                        pass = pass.as_str(),
                        round = round,
                        sources_failed = ?paper_res.sources_failed,
                        "paper search partial source failures"
                    );
                }
                let mut paper_section = String::from("## Paper search results\n");
                for paper in &paper_res.papers {
                    push_unique_source(
                        &mut sources,
                        &mut seen_urls,
                        &paper.title,
                        &paper.url,
                        &paper.source,
                    );
                    let snippet = paper
                        .abstract_text
                        .as_deref()
                        .unwrap_or("")
                        .chars()
                        .take(360)
                        .collect::<String>();
                    paper_section
                        .push_str(&format!("- {} ({}): {}\n", paper.title, paper.url, snippet));
                }
                if !paper_res.papers.is_empty() {
                    sections.push(paper_section);
                }

                // Read and cache top papers when a library or thin graph output warrants it.
                if self.library.is_some() || sections.len() <= 1 {
                    for paper in paper_res.papers.iter().take(MAX_CACHED_PAPERS_PER_PASS) {
                        tracing::info!(
                            pass = pass.as_str(),
                            round = round,
                            title = %paper.title,
                            url = %paper.url,
                            "reading and caching paper"
                        );
                        let target = PaperReadTarget {
                            url: Some(paper.url.clone()),
                            arxiv_id: paper.arxiv_id.clone(),
                            paper: Some(paper.clone()),
                        };
                        if let Ok(read) = read_paper(
                            &self.http,
                            &self.policy,
                            &target,
                            charlotte::AGENT_DEFAULT_MAX_MARKDOWN_CHARS,
                        )
                        .await
                        {
                            push_unique_source(
                                &mut sources,
                                &mut seen_urls,
                                &read.title,
                                &read.url,
                                read.source_used.as_str(),
                            );
                            if let Some(stored_paper) = &read.paper {
                                self.cache_paper_best_effort(stored_paper, &read.markdown)
                                    .await;
                            } else {
                                self.cache_paper_best_effort(paper, &read.markdown).await;
                            }
                            let excerpt: String = read.markdown.chars().take(1_200).collect();
                            if !excerpt.trim().is_empty() {
                                sections.push(format!(
                                    "### Paper excerpt: {} ({})\n{}",
                                    read.title, read.url, excerpt
                                ));
                            }
                        }
                    }
                }
            }
            Err(err) => {
                if sections.is_empty() {
                    return Err(IdeaError::Researcher(crate::fault::safe_error(&err)));
                }
                tracing::warn!(
                    pass = pass.as_str(),
                    error = %crate::fault::safe_error(&err),
                    "direct paper search failed after research graph succeeded"
                );
            }
        }

        let mut notes = sections.join("\n\n");
        if notes.chars().count() > MAX_NOTES_CHARS {
            notes = notes.chars().take(MAX_NOTES_CHARS).collect();
        }
        tracing::info!(
            pass = pass.as_str(),
            round = round,
            elapsed_ms = pass_t0.elapsed().as_millis(),
            sources = sources.len(),
            notes_chars = notes.len(),
            "charlotte research_pass finished"
        );

        Ok(ResearchPassOutput {
            query,
            notes,
            sources,
        })
    }

    async fn check_prior_work(
        &self,
        claim: &str,
        mechanism: &str,
    ) -> Result<PriorWorkCheck, IdeaError> {
        let pw_t0 = Instant::now();
        tracing::info!(claim = %claim, "charlotte check_prior_work started");
        let result = find_prior_work(
            &self.http,
            &self.search,
            &self.policy,
            self.embedder.as_ref(),
            claim,
            mechanism,
            &PriorWorkOptions::default(),
        )
        .await
        .map_err(|err| IdeaError::Researcher(crate::fault::safe_error(&err)))?;

        for m in &result.matches {
            if let Some(excerpt) = &m.excerpt
                && !excerpt.trim().is_empty()
            {
                let mut paper = Paper {
                    id: String::new(),
                    title: m.title.clone(),
                    authors: m.authors.clone(),
                    year: m.year,
                    venue: None,
                    url: m.url.clone(),
                    pdf_url: None,
                    html_url: None,
                    abstract_text: m.abstract_text.clone(),
                    doi: m.doi.clone(),
                    arxiv_id: m.arxiv_id.clone(),
                    source: m.source.clone(),
                };
                paper.id = canonical_paper_id(&paper);
                self.cache_paper_best_effort(&paper, excerpt).await;
            }
        }

        let matches: Vec<PriorWorkCandidate> = result
            .matches
            .into_iter()
            .map(|m| PriorWorkCandidate {
                title: m.title,
                url: m.url,
                source: m.source,
                year: m.year,
                excerpt: m.excerpt.or(m.abstract_text),
                semantic_score: m.semantic_score,
            })
            .collect();

        let sources_failed: Vec<String> = result
            .sources_failed
            .into_iter()
            .map(|f| format!("{}: {}", f.source, f.reason))
            .collect();

        tracing::info!(
            elapsed_ms = pw_t0.elapsed().as_millis(),
            matches = matches.len(),
            sources_ok = ?result.sources_ok,
            sources_failed = ?sources_failed,
            incomplete = result.incomplete,
            "charlotte check_prior_work finished"
        );

        Ok(PriorWorkCheck {
            queries: result.queries,
            matches,
            sources_ok: result.sources_ok,
            sources_failed,
            incomplete: result.incomplete,
        })
    }
}

#[cfg(test)]
mod tests {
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
            .research_pass(
                ResearchPassKind::AnalogousDomains,
                "KV cache eviction",
                1,
                "",
            )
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
}
