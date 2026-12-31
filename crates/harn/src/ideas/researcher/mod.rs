//! Charlotte-backed [`IdeaResearcher`] adapter with paper library caching.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use charlotte::{
    DEFAULT_PAPERS_COLLECTION, IdeaInvestigationRequest, Paper, PaperLibrary, PaperReadTarget,
    PaperSearchOptions, PriorWorkClaim, PriorWorkOptions, PriorWorkSeed, Qdrant, ResearchEvent,
    ResearchGraphWatch, ResearchNode, SearchConfig, SuperGlueEmbedder, TextEmbedder, UrlPolicy,
    canonical_paper_id, extract_arxiv_id, find_prior_work, find_prior_work_batch,
    http_client_from_env, read_paper, research_chat_options_from, run_idea_investigation_with,
    run_research_graph_with, search_config_from_env, search_papers, url_policy_from_env,
};
use porque::ideas::{
    ClosestMatch, IdeaError, IdeaExpandRequest, IdeaResearcher, IdeaSource, PriorWorkCandidate,
    PriorWorkCheck, ResearchPassKind, ResearchPassOutput, ResearchPassRequest,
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
    discovered_sources: Arc<Mutex<Vec<IdeaSource>>>,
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
            discovered_sources: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn remember_sources(&self, sources: &[IdeaSource]) {
        if sources.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.discovered_sources.lock() {
            for source in sources {
                if guard.iter().any(|seen| seen.url == source.url) {
                    continue;
                }
                guard.push(source.clone());
            }
        }
    }

    fn prior_work_seeds(&self) -> Vec<PriorWorkSeed> {
        self.discovered_sources
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .map(|source| PriorWorkSeed {
                        title: source.title.clone(),
                        url: source.url.clone(),
                        source: source.source.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn map_prior_work_check(result: charlotte::PriorWorkResult) -> PriorWorkCheck {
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
        PriorWorkCheck {
            queries: result.queries,
            matches,
            sources_ok: result.sources_ok,
            sources_failed,
            incomplete: result.incomplete,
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

    async fn cache_graph_papers(
        &self,
        pass: &str,
        round: u32,
        sources: &[IdeaSource],
        sections: &mut Vec<String>,
    ) {
        let mut cached = 0usize;
        for source in sources {
            if cached >= MAX_CACHED_PAPERS_PER_PASS {
                break;
            }
            if !looks_like_paper_url(&source.url) {
                continue;
            }
            tracing::info!(
                pass,
                round,
                title = %source.title,
                url = %source.url,
                "reading and caching graph paper"
            );
            let target = PaperReadTarget {
                url: Some(source.url.clone()),
                arxiv_id: extract_arxiv_id(&source.url),
                paper: None,
            };
            if let Ok(read) = read_paper(
                &self.http,
                &self.policy,
                &target,
                charlotte::AGENT_DEFAULT_MAX_MARKDOWN_CHARS,
            )
            .await
            {
                if let Some(stored_paper) = &read.paper {
                    self.cache_paper_best_effort(stored_paper, &read.markdown)
                        .await;
                } else {
                    let paper = Paper {
                        id: String::new(),
                        title: read.title.clone(),
                        authors: Vec::new(),
                        year: None,
                        venue: None,
                        url: read.url.clone(),
                        pdf_url: None,
                        html_url: None,
                        abstract_text: None,
                        doi: None,
                        arxiv_id: extract_arxiv_id(&read.url),
                        source: read.source_used.as_str().to_string(),
                    };
                    self.cache_paper_best_effort(&paper, &read.markdown).await;
                }
                let excerpt: String = read.markdown.chars().take(1_200).collect();
                if !excerpt.trim().is_empty() {
                    sections.push(format!(
                        "### Paper excerpt: {} ({})\n{}",
                        read.title, read.url, excerpt
                    ));
                }
                cached += 1;
            }
        }
    }
}

fn looks_like_paper_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("arxiv.org/")
        || lower.contains("doi.org/")
        || lower.contains(".pdf")
        || lower.contains("/pdf/")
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

fn expand_query(request: &IdeaExpandRequest) -> String {
    format!("{} {}", request.claim.trim(), request.mechanism.trim())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
fn expand_answers(request: &IdeaExpandRequest) -> Vec<(String, String)> {
    let mut answers = Vec::new();
    if !request.prior_notes.trim().is_empty() {
        let excerpt: String = request
            .prior_notes
            .chars()
            .take(MAX_PRIOR_NOTES_CHARS)
            .collect();
        answers.push((
            "What is already known about this idea?".to_string(),
            excerpt,
        ));
    }
    if !request.existing_urls.is_empty() {
        answers.push((
            "Which sources are already attached to this idea?".to_string(),
            request.existing_urls.join("\n"),
        ));
    }
    answers
}

fn extract_http_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for raw in text.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';' | '"' | '\''
            )
        });
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            urls.push(trimmed.to_string());
        }
    }
    urls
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
