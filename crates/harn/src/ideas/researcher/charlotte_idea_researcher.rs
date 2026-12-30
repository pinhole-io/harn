use super::*;

#[async_trait]
impl IdeaResearcher for CharlotteIdeaResearcher {
    async fn research_pass(
        &self,
        request: &ResearchPassRequest,
    ) -> Result<ResearchPassOutput, IdeaError> {
        let _permit = self
            .research_slots
            .acquire()
            .await
            .map_err(|_| IdeaError::Researcher("research semaphore closed".to_string()))?;
        let pass = request.pass;
        let round = request.round;
        let pass_t0 = Instant::now();
        let (query, graph_prompt) = pass_queries(request);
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

        // 2. Run Charlotte's single research graph (web + paper_search + paper_read).
        // Topic fan-out stays in the ideas engine so this pass does not nest graphs.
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
