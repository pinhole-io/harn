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
    ResearchPassOutput, ResearchPassRequest,
};
use superglue::chat::ChatOptions;
use superglue::http::HttpClient;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

mod charlotte_idea_researcher;

const MAX_GRAPH_ROUNDS: u32 = 6;
const MAX_CACHED_PAPERS_PER_PASS: usize = 2;
const MAX_PRIOR_NOTES_CHARS: usize = 2_400;
const MAX_NOTES_CHARS: usize = 8_000;
const DEFAULT_MAX_PARALLEL_RESEARCH: usize = 8;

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
    research_slots: Arc<Semaphore>,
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
            research_slots: Arc::new(Semaphore::new(DEFAULT_MAX_PARALLEL_RESEARCH)),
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

fn pass_queries(request: &ResearchPassRequest) -> (String, String) {
    let trimmed = request.search_topic();
    let parent = request.topic.trim();
    let (base_query, pass_goal) = match request.pass {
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
        "Research pass ({}, round {}): {pass_goal}\n\
         Parent topic: {parent}\n\
         Use papers and web sources. Report concrete mechanisms, failure modes, and exact source URLs.",
        request.pass.as_str(),
        request.round
    );
    if let Some(facet) = request
        .facet_question
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        graph_prompt.push_str(&format!("\nFacet question: {facet}"));
    }
    if let Some(spark) = request
        .spark_query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        graph_prompt.push_str(&format!("\nSpark follow-up: {spark}"));
    }
    let trimmed_prior = request.prior_notes.trim();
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

#[cfg(test)]
mod tests;
