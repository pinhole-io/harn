//! Live blind comparison: Porque `IdeasEngine` vs single-prompt baseline with identical research.
//!
//! Run manually with:
//! `cargo test -p harn --features ideas --test ideas_blind_eval -- --ignored --nocapture`

use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use harn::ideas::{BubblewrapIdeaTester, CharlotteIdeaResearcher};
use porque::AgentScope;
use porque::config::PorqueConfig;
use porque::ideas::{
    IdeaError, IdeaModelClient, IdeaResearcher, IdeasEngineConfig, PriorWorkCheck,
    ResearchPassKind, ResearchPassOutput, ResearchPassRequest,
};
use porque::llm::LlmClient;

struct RecordingResearcher {
    inner: CharlotteIdeaResearcher,
    passes: Mutex<Vec<(ResearchPassKind, ResearchPassOutput)>>,
}

impl RecordingResearcher {
    fn new(inner: CharlotteIdeaResearcher) -> Self {
        Self {
            inner,
            passes: Mutex::new(Vec::new()),
        }
    }

    fn take_research_context(&self) -> String {
        let Ok(mut guard) = self.passes.lock() else {
            return String::new();
        };
        let mut out = String::new();
        for (kind, pass) in guard.drain(..) {
            out.push_str(&format!(
                "## Pass {} (query: {})\n{}\nSources:\n",
                kind.as_str(),
                pass.query,
                pass.notes
            ));
            for src in &pass.sources {
                out.push_str(&format!(
                    "- [{}]({}) [{}]\n",
                    src.title, src.url, src.source
                ));
            }
            out.push('\n');
        }
        out
    }
}

#[async_trait]
impl IdeaResearcher for RecordingResearcher {
    async fn research_pass(
        &self,
        request: &ResearchPassRequest,
    ) -> Result<ResearchPassOutput, IdeaError> {
        let output = self.inner.research_pass(request).await?;
        if let Ok(mut guard) = self.passes.lock() {
            guard.push((request.pass, output.clone()));
        }
        Ok(output)
    }

    async fn check_prior_work(
        &self,
        claim: &str,
        mechanism: &str,
    ) -> Result<PriorWorkCheck, IdeaError> {
        self.inner.check_prior_work(claim, mechanism).await
    }

    async fn check_prior_work_batch(
        &self,
        topic: &str,
        claims: &[(String, String)],
    ) -> Result<Vec<PriorWorkCheck>, IdeaError> {
        self.inner.check_prior_work_batch(topic, claims).await
    }
}

fn format_engine_ideas(ideas: &[porque::ideas::IdeaRecord]) -> String {
    let mut out = String::new();
    for (idx, idea) in ideas.iter().enumerate() {
        let tag = if idea.is_wild { "WILD" } else { "PRACTICAL" };
        let closest = idea
            .closest_match
            .as_ref()
            .map(|c| format!("{} ({})", c.title, c.url))
            .unwrap_or_else(|| "none found".to_string());
        let sources: Vec<String> = idea
            .sources
            .iter()
            .map(|s| format!("[{}]({})", s.title, s.url))
            .collect();
        out.push_str(&format!(
            "{}. [{}] {}\n   Mechanism: {}\n   Novelty: {}\n   Closest match: {}\n   Test status: {}\n   Evidence: {}\n   Sources: {}\n\n",
            idx + 1,
            tag,
            idea.claim,
            idea.mechanism,
            idea.novelty_rationale,
            closest,
            idea.test_status.as_str(),
            if idea.evidence.is_empty() { "n/a" } else { &idea.evidence },
            sources.join(", ")
        ));
    }
    out
}

#[tokio::test]
#[ignore = "requires live Postgres, OpenAI API key, and SearXNG/arXiv network access"]
async fn blind_eval_three_topics_against_single_prompt() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(
            "porque::ideas=info,harn::ideas=info,charlotte=info,warn",
        )
    });
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_writer(std::io::stderr)
        .try_init();

    eprintln!("[eval] building Porque config and AppState...");
    let config = match PorqueConfig::from_env_for_external_agent() {
        Ok(cfg) => cfg,
        Err(err) => panic!("PorqueConfig::from_env_for_external_agent failed: {err}"),
    };
    let state = match porque::AppState::build(config.clone()).await {
        Ok(state) => state,
        Err(err) => panic!("AppState::build failed: {err}"),
    };
    let llm = match LlmClient::from_config(&config) {
        Ok(llm) => llm,
        Err(err) => panic!("LlmClient::from_config failed: {err}"),
    };
    let inner_researcher = match CharlotteIdeaResearcher::from_porque_config(&config) {
        Ok(r) => r,
        Err(err) => panic!("CharlotteIdeaResearcher::from_porque_config failed: {err}"),
    };
    let researcher = Arc::new(RecordingResearcher::new(inner_researcher));
    let tester = Arc::new(BubblewrapIdeaTester::new());

    let mut engine = match state.ideas_engine(
        Arc::clone(&researcher) as Arc<dyn IdeaResearcher>,
        Arc::clone(&tester) as Arc<dyn porque::ideas::IdeaTester>,
    ) {
        Ok(e) => e,
        Err(err) => panic!("state.ideas_engine failed: {err}"),
    };
    // Cap at 2 rounds for timely live gate measurement while exercising multi-round filtering,
    // prior-work checking, and sandbox testing.
    engine.config = IdeasEngineConfig {
        max_rounds: 2,
        ..IdeasEngineConfig::default()
    };

    let topics = [
        "Sub-millisecond KV cache eviction without recomputation for long-context LLM serving",
        "Preventing silent schema drift between SQL migrations and Rust query types without build-time codegen",
        "Deterministic flaky-test reproduction in concurrent async Rust runtimes via lightweight scheduling perturbations",
    ];

    let mut engine_wins = 0usize;
    let mut baseline_wins = 0usize;

    for (idx, topic) in topics.iter().enumerate() {
        eprintln!(
            "\n[eval] === STARTING TOPIC {}/{}: {topic} ===",
            idx + 1,
            topics.len()
        );
        let t0 = Instant::now();
        let view = match engine.run_ideas(&AgentScope::Owner, topic, None).await {
            Ok(view) => view,
            Err(err) => panic!("engine.run_ideas failed for topic `{topic}`: {err}"),
        };
        let elapsed = t0.elapsed();
        let research_ctx = researcher.take_research_context();

        println!("\n=== TOPIC {}: {topic} ===", idx + 1);
        println!(
            "Engine stats: elapsed={:.1}s stage={} counts={:?} incomplete_prior_work={}",
            elapsed.as_secs_f64(),
            view.run.stage.as_str(),
            view.run.counts,
            view.run.incomplete_prior_work
        );
        assert!(
            !view.ideas.is_empty(),
            "engine produced 0 ideas for topic {topic}"
        );

        let engine_text = format_engine_ideas(&view.ideas);

        eprintln!(
            "[eval] running single-prompt baseline for topic {}...",
            idx + 1
        );
        let baseline_prompt = format!(
            "Topic: {topic}\n\nResearch gathered:\n{}\n\n\
             Produce 5 novel, practical ideas (at least 1 marked [WILD]) for this topic. \
             For each idea state: claim, mechanism, why it is new, closest prior work with URL, test plan, and sources.",
            research_ctx.chars().take(16_000).collect::<String>()
        );
        let Ok(baseline_text) = llm
            .complete(
                "You generate technical ideas from research notes. Be concrete and cite sources from the notes.",
                &baseline_prompt,
            )
            .await
        else {
            panic!("baseline prompt failed");
        };

        // Blind assignment: swap order on odd topic index.
        let engine_is_a = idx % 2 == 0;
        let (set_a, set_b) = if engine_is_a {
            (&engine_text, &baseline_text)
        } else {
            (&baseline_text, &engine_text)
        };

        eprintln!("[eval] running blind judge for topic {}...", idx + 1);

        let judge_prompt = format!(
            "Topic: {topic}\n\nCompare Set A and Set B blindly. Score each 1-5 on:\n\
             1. Non-obviousness (avoids generic ideas)\n\
             2. Concrete falsifiable mechanism\n\
             3. Explicit prior-work check & differentiation\n\
             4. Evidence / testability & grounded URLs\n\n\
             === SET A ===\n{set_a}\n\n=== SET B ===\n{set_b}\n\n\
             Return strict JSON: {{\"winner\":\"A\"|\"B\",\"a_total\":0,\"b_total\":0,\"reason\":\"...\"}}"
        );
        let Ok(verdict_raw) = llm
            .complete(
                "You are a strict technical evaluator comparing two sets of ideas blindly. Return JSON only.",
                &judge_prompt,
            )
            .await
        else {
            panic!("judge failed");
        };
        println!("Blinded judge verdict (engine_is_a={engine_is_a}): {verdict_raw}");
        println!("--- ENGINE OUTPUT ---\n{engine_text}");
        println!("--- BASELINE OUTPUT ---\n{baseline_text}");

        let cleaned = verdict_raw
            .trim()
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim();
        let Ok(verdict) = serde_json::from_str::<serde_json::Value>(cleaned) else {
            panic!("judge returned non-JSON: {verdict_raw}");
        };
        let winner = verdict["winner"].as_str().unwrap_or("");
        let engine_won = (engine_is_a && winner == "A") || (!engine_is_a && winner == "B");
        if engine_won {
            engine_wins += 1;
        } else {
            baseline_wins += 1;
        }
    }

    println!(
        "\n=== BLIND EVAL SUMMARY: engine_wins={engine_wins} baseline_wins={baseline_wins} ==="
    );
    assert!(
        engine_wins > baseline_wins,
        "engine did not win blind comparison ({engine_wins} vs {baseline_wins})"
    );
}
