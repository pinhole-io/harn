//! Plan lane: draft, run one step, then draft again, finish, or escalate.
//!
//! The drafted steps stay on the sidecar. A replan replaces them, and a write
//! step can pause inside `risk_gate`. `begin` exists because `draft` is a route
//! target, and a route target cannot start the graph.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::graph::{Graph, GraphCall, GraphError};
use tokio::sync::Mutex;

use super::code_graph::host_client;
use crate::turns::control::{
    ChooserPick, DecideAction, FailureTracker, GateOutcome, MAX_STEP_RETRIES, PLAN_STEP_CAP,
    RunState, StepStatus, ToolRoundLimit, WorkflowSpec, decide, intersect_tools, mark_task,
    set_status, step_prompt, synthesize_plan, triage, with_step_user,
};
use crate::turns::{
    Budget, Finished, Job, ModelReply, PLAN_GRAPH_FAILED, PromptBlocks, TURN_CANCELLED,
    TokenCounts, TurnHub, TurnPrep, TurnStop,
};

/// Reply text when another draft or step would pass its visit cap.
const PLAN_VISIT_CAP: &str = "Stopped: plan visit cap.";

#[derive(Default)]
struct PlanRecord {
    text: String,
    usage: Option<TokenCounts>,
    reasoning: String,
}

struct PlanCtx {
    hub: Arc<TurnHub>,
    command_id: String,
    prompt: String,
    cancel: superglue::cancel::CancellationToken,
    unattended: bool,
    prep: TurnPrep,
    blocks: PromptBlocks,
    workflow: WorkflowSpec,
    board: Mutex<RunState>,
    last: Mutex<PlanRecord>,
}

struct DraftNode {
    ctx: Arc<PlanCtx>,
}

struct StepNode {
    ctx: Arc<PlanCtx>,
}

struct FinishNode {
    ctx: Arc<PlanCtx>,
}

enum PlanRoute {
    Step,
    Draft,
    Finish,
    Escalate,
}

impl PlanRoute {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Draft => "draft",
            Self::Finish => "finish",
            Self::Escalate => "escalate",
        }
    }
}

/// How many times the draft may run again. This is not a step count.
pub(super) fn plan_draft_visits() -> u32 {
    Budget::code().steps_left
}

/// Room for every accepted step, including retries.
pub(super) fn plan_step_visits() -> u32 {
    (PLAN_STEP_CAP as u32) * (MAX_STEP_RETRIES + 1)
}

pub(super) fn plan_route_graph(
    draft: Arc<dyn GraphCall>,
    step: Arc<dyn GraphCall>,
    finish: Arc<dyn GraphCall>,
) -> Result<Graph, GraphError> {
    Graph::builder("plan")
        .map("begin", "go")
        .call_with("draft", draft)
        .call_with("step", step)
        .call_with("finish", finish)
        .call("escalate", |_client, state| {
            Ok(Value::String(step_field(state, "text")))
        })
        .visits("draft", plan_draft_visits())
        .visits("step", plan_step_visits())
        .otherwise("begin", "draft")
        .when("draft", "ok", json!(false), "finish")
        .otherwise("draft", "step")
        .when("step", "next", json!("draft"), "draft")
        .when("step", "next", json!("finish"), "finish")
        .when("step", "next", json!("escalate"), "escalate")
        .otherwise("step", "step")
        .write("finish", "answer")
        .write("escalate", "answer")
        .output("answer")
        .build()
}

impl TurnHub {
    pub(crate) async fn run_plan_graph(
        self: &Arc<Self>,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        workflow: &WorkflowSpec,
    ) -> Result<Finished, TurnStop> {
        let state = self.plan_board(workflow).await;
        let ctx = Arc::new(PlanCtx {
            hub: Arc::clone(self),
            command_id: job.command_id.clone(),
            prompt: job.prompt.clone(),
            cancel: job.cancel.clone(),
            unattended: job.unattended,
            prep: prep.clone(),
            blocks: prompt.clone(),
            workflow: workflow.clone(),
            board: Mutex::new(state),
            last: Mutex::new(PlanRecord::default()),
        });
        let graph = plan_route_graph(
            Arc::new(DraftNode {
                ctx: Arc::clone(&ctx),
            }),
            Arc::new(StepNode {
                ctx: Arc::clone(&ctx),
            }),
            Arc::new(FinishNode {
                ctx: Arc::clone(&ctx),
            }),
        )
        .map_err(|_| TurnStop::Static(PLAN_GRAPH_FAILED))?;
        let client =
            host_client(job.cancel.clone()).map_err(|_| TurnStop::Static(PLAN_GRAPH_FAILED))?;
        let run = match client.run_graph_traced(&graph, json!({})).await {
            Ok(run) => run,
            Err(GraphError::Cancelled) => return Err(TurnStop::Static(TURN_CANCELLED)),
            Err(_) => return Err(TurnStop::Static(PLAN_GRAPH_FAILED)),
        };
        tracing::debug!(mermaid = run.mermaid(), "plan graph");
        let Value::String(text) = run.value() else {
            return Err(TurnStop::Static(PLAN_GRAPH_FAILED));
        };
        let saved = ctx.last.lock().await;
        Ok(Finished {
            reply: ModelReply {
                text: text.clone(),
                usage: saved.usage.as_ref().map(|usage| TokenCounts {
                    prompt_tokens: usage.prompt_tokens,
                    cached_tokens: usage.cached_tokens,
                }),
            },
            reasoning: saved.reasoning.clone(),
        })
    }

    async fn plan_board(&self, workflow: &WorkflowSpec) -> RunState {
        if let Some(state) = self.run_state.lock().await.clone() {
            return state;
        }
        let pick = ChooserPick {
            workflow_id: Some(workflow.id.clone()),
            lane: None,
        };
        triage(&self.workflows, Some(&pick), &[], &self.drivers).state
    }
}

impl PlanCtx {
    fn job(&self) -> Job {
        Job {
            command_id: self.command_id.clone(),
            prompt: self.prompt.clone(),
            images: Vec::new(),
            unattended: self.unattended,
            cancel: self.cancel.clone(),
        }
    }

    fn tools(&self) -> &superglue::tools::ToolRegistry {
        if self.unattended {
            &self.hub.unattended_tools
        } else {
            &self.hub.tools
        }
    }

    async fn remember(&self, finished: &Finished) {
        let mut last = self.last.lock().await;
        last.text = finished.reply.text.clone();
        last.usage = finished.reply.usage.as_ref().map(|usage| TokenCounts {
            prompt_tokens: usage.prompt_tokens,
            cached_tokens: usage.cached_tokens,
        });
        last.reasoning = finished.reasoning.clone();
    }

    async fn set_text(&self, text: &str) {
        self.last.lock().await.text = text.to_string();
    }
}

#[async_trait]
impl GraphCall for DraftNode {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        if self.ctx.cancel.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        let attempt = node_attempt(state, "draft").saturating_add(1);
        let replanning = step_field(state, "next") == "draft";
        let mut run = self.ctx.board.lock().await.clone();
        if run.plan.is_empty() || replanning {
            let job = self.ctx.job();
            match self
                .ctx
                .hub
                .draft_plan(&job, &self.ctx.prep, &self.ctx.blocks, &self.ctx.workflow)
                .await
            {
                Ok(plan) => {
                    run.budget.steps_left = plan.len() as u32;
                    run.plan = plan;
                }
                Err(stop) if stop.as_str() == TURN_CANCELLED => {
                    return Err(GraphError::Cancelled);
                }
                Err(stop) => {
                    return Ok(json!({
                        "ok": false,
                        "text": stop.as_str(),
                        "attempt": attempt,
                    }));
                }
            }
            self.ctx
                .hub
                .record_saved_plan(self.ctx.tools(), &job, &mut run)
                .await;
            if replanning {
                run.step_idx = 0;
                run.retries = 0;
            }
            *self.ctx.board.lock().await = run.clone();
            *self.ctx.hub.run_state.lock().await = Some(run);
        }
        tracing::debug!(attempt, "plan draft");
        Ok(json!({ "ok": true, "attempt": attempt }))
    }
}

#[async_trait]
impl GraphCall for StepNode {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        if self.ctx.cancel.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        let attempt = node_attempt(state, "step").saturating_add(1);
        let draft_runs = node_attempt(state, "draft");
        let (route, text) = self.ctx.one_step().await?;
        let (route, text) = clamp_route(route, text, attempt, draft_runs);
        tracing::debug!(attempt, next = route.as_str(), "plan step");
        Ok(json!({
            "next": route.as_str(),
            "text": text,
            "attempt": attempt,
        }))
    }
}

#[async_trait]
impl GraphCall for FinishNode {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        let run = self.ctx.board.lock().await.clone();
        if let Some(id) = run.saved_plan_id.clone()
            && !run.plan.is_empty()
            && run.plan.iter().all(|step| step.status == StepStatus::Done)
            && let Err(error) = set_status(self.ctx.tools(), &id, "completed").await
        {
            tracing::warn!(error = %error, "saved plan was not marked completed");
        }
        let text = answer_text(state);
        if run.plan.is_empty() {
            return Ok(Value::String(text));
        }
        Ok(Value::String(join_answer(&text, &synthesize_plan(&run))))
    }
}

impl PlanCtx {
    async fn one_step(&self) -> Result<(PlanRoute, String), GraphError> {
        let mut state = self.board.lock().await.clone();
        if (state.step_idx as usize) >= state.plan.len() || state.budget.steps_left == 0 {
            let text = self.last.lock().await.text.clone();
            return Ok((PlanRoute::Finish, text));
        }
        let idx = state.step_idx as usize;
        let step = state.plan[idx].clone();
        let job = self.job();
        let tools = self.tools();
        match self
            .hub
            .risk_gate(&job, &step, &state)
            .await
            .map_err(to_graph)?
        {
            GateOutcome::Refuse(reason) => {
                self.set_text(&reason).await;
                *self.board.lock().await = state;
                return Ok((PlanRoute::Finish, reason));
            }
            GateOutcome::Continue => {}
        }
        state.plan[idx].status = StepStatus::Running;
        mark_task(
            tools,
            state.saved_plan_id.as_deref(),
            state.saved_task_refs.get(idx).map(String::as_str),
            "in_progress",
        )
        .await;
        *self.board.lock().await = state.clone();
        *self.hub.run_state.lock().await = Some(state.clone());
        let step_tools = intersect_tools(tools, &step.tools).await;
        let step_blocks = step_prompt(&self.blocks, &self.workflow, &state, &step);
        let step_messages = with_step_user(&self.prep, &step);
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let finished = self
            .hub
            .drive_limited(
                &job,
                &step_messages,
                &step_blocks,
                &step_tools,
                ToolRoundLimit {
                    max_tool_rounds: self.workflow.max_rounds.max(1),
                    failures: Arc::clone(&tracker),
                    answer_after_tool_cap: false,
                },
            )
            .await;
        let stuck = tracker.lock().await.stuck;
        let text = match finished {
            Ok(finished) => {
                state.plan[idx].status = StepStatus::Done;
                state.plan[idx].result = finished.reply.text.clone();
                mark_task(
                    tools,
                    state.saved_plan_id.as_deref(),
                    state.saved_task_refs.get(idx).map(String::as_str),
                    "completed",
                )
                .await;
                self.remember(&finished).await;
                state.retries = 0;
                finished.reply.text
            }
            Err(err) => {
                state.plan[idx].status = StepStatus::Failed;
                state.plan[idx].result = err.as_str().to_string();
                if stuck || state.retries >= MAX_STEP_RETRIES {
                    let text = format!("Stopped at step {}: {}", step.id, err.as_str());
                    self.set_text(&text).await;
                    *self.board.lock().await = state;
                    return Ok((PlanRoute::Finish, text));
                }
                state.retries += 1;
                state.notes = format!("retry after: {}", err.as_str());
                *self.board.lock().await = state.clone();
                *self.hub.run_state.lock().await = Some(state);
                let text = self.last.lock().await.text.clone();
                return Ok((PlanRoute::Step, text));
            }
        };
        let verify = self
            .hub
            .verifiers
            .get(&state.verifier_id)
            .verify(&state, tools)
            .await;
        state.verify_evidence = verify.evidence.clone();
        state.verified = verify.confidence > 0.0;
        let route = match decide(&mut state, &verify, stuck) {
            DecideAction::Continue => {
                state.step_idx += 1;
                state.budget.steps_left = state.budget.steps_left.saturating_sub(1);
                PlanRoute::Step
            }
            DecideAction::Retry => {
                state.plan[idx].status = StepStatus::Pending;
                PlanRoute::Step
            }
            DecideAction::Replan => PlanRoute::Draft,
            DecideAction::Escalate(message) => {
                self.set_text(&message).await;
                *self.board.lock().await = state.clone();
                *self.hub.run_state.lock().await = Some(state);
                return Ok((PlanRoute::Escalate, message));
            }
        };
        *self.board.lock().await = state.clone();
        if !matches!(route, PlanRoute::Draft) {
            *self.hub.run_state.lock().await = Some(state);
        }
        Ok((route, text))
    }
}

fn clamp_route(
    route: PlanRoute,
    text: String,
    attempt: u64,
    draft_runs: u64,
) -> (PlanRoute, String) {
    let step_capped = matches!(route, PlanRoute::Step) && attempt >= u64::from(plan_step_visits());
    let draft_capped =
        matches!(route, PlanRoute::Draft) && draft_runs >= u64::from(plan_draft_visits());
    if step_capped || draft_capped {
        (PlanRoute::Finish, PLAN_VISIT_CAP.to_string())
    } else {
        (route, text)
    }
}

fn to_graph(stop: TurnStop) -> GraphError {
    if stop.as_str() == TURN_CANCELLED {
        GraphError::Cancelled
    } else {
        GraphError::Stalled
    }
}

fn join_answer(text: &str, summary: &str) -> String {
    if text.is_empty() {
        summary.to_string()
    } else {
        format!("{text}\n\n{summary}")
    }
}

fn node_attempt(state: &Value, node: &str) -> u64 {
    state
        .get(node)
        .and_then(|value| value.get("attempt"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn answer_text(state: &Value) -> String {
    let step = step_field(state, "text");
    if !step.is_empty() {
        return step;
    }
    state
        .get("draft")
        .and_then(|draft| draft.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn step_field(state: &Value, key: &str) -> String {
    state
        .get("step")
        .and_then(|step| step.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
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
        async fn call(
            &self,
            _client: &superglue::Client,
            state: &Value,
        ) -> Result<Value, GraphError> {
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
        async fn call(
            &self,
            _client: &superglue::Client,
            _state: &Value,
        ) -> Result<Value, GraphError> {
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
        async fn call(
            &self,
            _client: &superglue::Client,
            state: &Value,
        ) -> Result<Value, GraphError> {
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
        async fn call(
            &self,
            _client: &superglue::Client,
            state: &Value,
        ) -> Result<Value, GraphError> {
            Ok(Value::String(super::answer_text(state)))
        }
    }

    struct FailDraft;

    #[async_trait]
    impl GraphCall for FailDraft {
        async fn call(
            &self,
            _client: &superglue::Client,
            _state: &Value,
        ) -> Result<Value, GraphError> {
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
        async fn call(
            &self,
            _client: &superglue::Client,
            _state: &Value,
        ) -> Result<Value, GraphError> {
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
}
