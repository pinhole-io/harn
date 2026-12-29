use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::graph::{GraphCall, GraphError};

use super::{PLAN_VISIT_CAP, plan_route_graph, plan_step_visits};

fn client() -> superglue::Client {
    superglue::Client::builder()
        .api_key("test")
        .build()
        .unwrap_or_else(|error| panic!("client: {error:?}"))
}

struct ScriptDraft {
    calls: AtomicUsize,
}

#[async_trait]
impl GraphCall for ScriptDraft {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let attempt = state
            .get("draft")
            .and_then(|draft| draft.get("attempt"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1;
        Ok(json!({ "ok": true, "attempt": attempt }))
    }
}

struct ScriptStep {
    calls: AtomicUsize,
    routes: &'static [&'static str],
    text: &'static str,
}

#[async_trait]
impl GraphCall for ScriptStep {
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self.routes.get(call).copied().unwrap_or("finish");
        Ok(json!({
            "next": next,
            "text": self.text,
            "attempt": call + 1,
        }))
    }
}

struct ScriptFinish;

#[async_trait]
impl GraphCall for ScriptFinish {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        let text = state
            .get("step")
            .and_then(|step| step.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(Value::String(format!("{text}\n\nPlan summary:\n")))
    }
}

fn graph(draft: Arc<ScriptDraft>, step: Arc<ScriptStep>) -> superglue::graph::Graph {
    plan_route_graph(draft, step, Arc::new(ScriptFinish))
        .unwrap_or_else(|error| panic!("plan graph: {error:?}"))
}

#[tokio::test]
async fn draft_and_one_finish_returns_the_finish_text() {
    let draft = Arc::new(ScriptDraft {
        calls: AtomicUsize::new(0),
    });
    let step = Arc::new(ScriptStep {
        calls: AtomicUsize::new(0),
        routes: &["finish"],
        text: "shipped",
    });
    let run = client()
        .run_graph_traced(&graph(Arc::clone(&draft), step), json!({}))
        .await
        .unwrap_or_else(|error| panic!("finish: {error:?}"));
    assert_eq!(run.value(), &json!("shipped\n\nPlan summary:\n"));
    assert_eq!(draft.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_draft_finishes_with_the_stop_reason() {
    let step = Arc::new(ScriptStep {
        calls: AtomicUsize::new(0),
        routes: &["finish"],
        text: "should not run",
    });
    let graph = plan_route_graph(
        Arc::new(FailDraft),
        Arc::clone(&step) as Arc<dyn GraphCall>,
        Arc::new(ReasonFinish),
    )
    .unwrap_or_else(|error| panic!("plan graph: {error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("finish: {error:?}"));
    assert_eq!(run.value(), &json!("exceeded max tool rounds"));
    assert_eq!(step.calls.load(Ordering::SeqCst), 0);
}

struct ReasonFinish;

#[async_trait]
impl GraphCall for ReasonFinish {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        Ok(Value::String(super::answer_text(state)))
    }
}

struct FailDraft;

#[async_trait]
impl GraphCall for FailDraft {
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
        Ok(json!({
            "ok": false,
            "text": "exceeded max tool rounds",
            "attempt": 1,
        }))
    }
}

#[tokio::test]
async fn replan_runs_draft_again() {
    let draft = Arc::new(ScriptDraft {
        calls: AtomicUsize::new(0),
    });
    let step = Arc::new(ScriptStep {
        calls: AtomicUsize::new(0),
        routes: &["draft", "finish"],
        text: "replanned",
    });
    let run = client()
        .run_graph_traced(&graph(Arc::clone(&draft), Arc::clone(&step)), json!({}))
        .await
        .unwrap_or_else(|error| panic!("replan: {error:?}"));
    assert_eq!(run.value(), &json!("replanned\n\nPlan summary:\n"));
    assert_eq!(draft.calls.load(Ordering::SeqCst), 2);
    assert_eq!(step.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn continue_runs_step_again() {
    let draft = Arc::new(ScriptDraft {
        calls: AtomicUsize::new(0),
    });
    let step = Arc::new(ScriptStep {
        calls: AtomicUsize::new(0),
        routes: &["step", "finish"],
        text: "next",
    });
    let run = client()
        .run_graph_traced(&graph(draft, Arc::clone(&step)), json!({}))
        .await
        .unwrap_or_else(|error| panic!("continue: {error:?}"));
    assert_eq!(run.value(), &json!("next\n\nPlan summary:\n"));
    assert_eq!(step.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn escalate_skips_the_summary() {
    let draft = Arc::new(ScriptDraft {
        calls: AtomicUsize::new(0),
    });
    let step = Arc::new(ScriptStep {
        calls: AtomicUsize::new(0),
        routes: &["escalate"],
        text: "Need a person.",
    });
    let run = client()
        .run_graph_traced(&graph(draft, step), json!({}))
        .await
        .unwrap_or_else(|error| panic!("escalate: {error:?}"));
    let Value::String(text) = run.value() else {
        panic!("answer must be text");
    };
    assert_eq!(text, "Need a person.");
    assert!(!text.contains("Plan summary:"));
}

#[tokio::test]
async fn visit_cap_finishes() {
    let draft = Arc::new(ScriptDraft {
        calls: AtomicUsize::new(0),
    });
    let step = Arc::new(CapStep {
        calls: AtomicUsize::new(0),
    });
    let graph = plan_route_graph(
        draft,
        Arc::clone(&step) as Arc<dyn GraphCall>,
        Arc::new(ScriptFinish),
    )
    .unwrap_or_else(|error| panic!("plan graph: {error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("cap routes to finish: {error:?}"));
    assert_eq!(
        run.value(),
        &json!(format!("{PLAN_VISIT_CAP}\n\nPlan summary:\n"))
    );
    assert_eq!(
        step.calls.load(Ordering::SeqCst),
        plan_step_visits() as usize
    );
}

struct CapStep {
    calls: AtomicUsize,
}

#[async_trait]
impl GraphCall for CapStep {
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let next = if call >= plan_step_visits() as usize {
            "finish"
        } else {
            "step"
        };
        let text = if next == "finish" {
            PLAN_VISIT_CAP
        } else {
            "again"
        };
        Ok(json!({
            "next": next,
            "text": text,
            "attempt": call,
        }))
    }
}
