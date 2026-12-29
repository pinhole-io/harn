//! Explicit SuperGlue coding graph for `orchestrate` mode.
//!
//! `begin -> lead -> (reply | wait_wave -> lead | implement_wave -> verify_wave <-> repair_wave -> integrate -> lead | report)`

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::graph::{Graph, GraphCall, GraphError};
use tokio::sync::Mutex;

use super::coordinator::{AgentCoordinator, IntegrateOutcome};
use super::swarm::{RunStatus, SwarmRun, TaskStatus};
use crate::plugins::coding::host_client;
use crate::turns::control::{FailureTracker, ToolRoundLimit, client_tool, intersect_tools};
use crate::turns::{
    Finished, Job, ModelReply, PromptBlocks, TURN_CANCELLED, TokenCounts, TurnHub, TurnMessage,
    TurnPrep, TurnRole, TurnStop,
};

mod route;
mod text;
mod wave;

use text::{node_text, report_text};
use wave::stop_report;

/// Coordination tools, plus any client MCP tool already on the parent session.
async fn lead_registry(source: &superglue::tools::ToolRegistry) -> superglue::tools::ToolRegistry {
    let dest = intersect_tools(source, super::orchestrate::LEAD_TOOLS).await;
    for spec in source.list_specs().await {
        if !client_tool(&spec.name) {
            continue;
        }
        if let Ok((tool, policy)) = source.resolve_invocation(&spec.name).await {
            let _ = dest.register_with_policy(tool, policy).await;
        }
    }
    dest
}

const LEAD_VISITS: u32 = 12;
const WAVE_VISITS: u32 = 12;
const ORCHESTRATE_GRAPH_FAILED: &str = "orchestrate graph failed";

#[derive(Default)]
struct LeadRecord {
    text: String,
    usage: Option<TokenCounts>,
    reasoning: String,
}

struct OrchestrateCtx {
    hub: Arc<TurnHub>,
    agents: Arc<AgentCoordinator>,
    command_id: String,
    cancel: superglue::cancel::CancellationToken,
    unattended: bool,
    prep: Mutex<TurnPrep>,
    prompt: PromptBlocks,
    wave_ids: Mutex<Vec<String>>,
    last: Mutex<LeadRecord>,
}

struct LeadNode {
    ctx: Arc<OrchestrateCtx>,
}

struct WaitWaveNode {
    ctx: Arc<OrchestrateCtx>,
}

struct ImplementWaveNode {
    ctx: Arc<OrchestrateCtx>,
}

struct VerifyWaveNode {
    ctx: Arc<OrchestrateCtx>,
}

struct RepairWaveNode {
    ctx: Arc<OrchestrateCtx>,
}

struct IntegrateNode {
    ctx: Arc<OrchestrateCtx>,
}

pub(super) fn build_orchestrate_graph(
    lead: Arc<dyn GraphCall>,
    wait_wave: Arc<dyn GraphCall>,
    implement_wave: Arc<dyn GraphCall>,
    verify_wave: Arc<dyn GraphCall>,
    repair_wave: Arc<dyn GraphCall>,
    integrate: Arc<dyn GraphCall>,
    task_retries: u32,
) -> Result<Graph, GraphError> {
    let verify_visits = task_retries.saturating_add(8);
    let repair_visits = task_retries.saturating_add(1).saturating_mul(4);
    Graph::builder("orchestrate")
        .map("begin", "go")
        .call_with("lead", lead)
        .call_with("wait_wave", wait_wave)
        .call_with("implement_wave", implement_wave)
        .call_with("verify_wave", verify_wave)
        .call_with("repair_wave", repair_wave)
        .call_with("integrate", integrate)
        .call("reply", |_client, state| {
            Ok(Value::String(node_text(state, "lead")))
        })
        .call("report", |_client, state| {
            Ok(Value::String(report_text(state)))
        })
        .visits("lead", LEAD_VISITS)
        .visits("wait_wave", WAVE_VISITS)
        .visits("implement_wave", WAVE_VISITS)
        .visits("verify_wave", verify_visits)
        .visits("repair_wave", repair_visits)
        .visits("integrate", WAVE_VISITS)
        .otherwise("begin", "lead")
        .when("lead", "next", json!("reply"), "reply")
        .when("lead", "next", json!("wait_wave"), "wait_wave")
        .when("lead", "next", json!("implement_wave"), "implement_wave")
        .otherwise("lead", "report")
        .otherwise("wait_wave", "lead")
        .when(
            "implement_wave",
            "next",
            json!("verify_wave"),
            "verify_wave",
        )
        .when(
            "implement_wave",
            "next",
            json!("repair_wave"),
            "repair_wave",
        )
        .when("implement_wave", "next", json!("integrate"), "integrate")
        .when("implement_wave", "next", json!("lead"), "lead")
        .otherwise("implement_wave", "report")
        .when("verify_wave", "next", json!("repair_wave"), "repair_wave")
        .when("verify_wave", "next", json!("integrate"), "integrate")
        .when("verify_wave", "next", json!("lead"), "lead")
        .otherwise("verify_wave", "report")
        .when("repair_wave", "next", json!("verify_wave"), "verify_wave")
        .when("repair_wave", "next", json!("lead"), "lead")
        .otherwise("repair_wave", "report")
        .when(
            "integrate",
            "next",
            json!("implement_wave"),
            "implement_wave",
        )
        .otherwise("integrate", "lead")
        .write("reply", "answer")
        .write("report", "answer")
        .output("answer")
        .build()
}

pub(super) async fn run_orchestrate_graph(
    hub: &Arc<TurnHub>,
    job: &Job,
    prep: &TurnPrep,
    prompt: &PromptBlocks,
    agents: &Arc<AgentCoordinator>,
) -> Result<Finished, TurnStop> {
    let limits = agents.current_limits().await;
    let ctx = Arc::new(OrchestrateCtx {
        hub: Arc::clone(hub),
        agents: Arc::clone(agents),
        command_id: job.command_id.clone(),
        cancel: job.cancel.clone(),
        unattended: job.unattended,
        prep: Mutex::new(prep.clone()),
        prompt: prompt.clone(),
        wave_ids: Mutex::new(Vec::new()),
        last: Mutex::new(LeadRecord::default()),
    });
    let graph = build_orchestrate_graph(
        Arc::new(LeadNode {
            ctx: Arc::clone(&ctx),
        }),
        Arc::new(WaitWaveNode {
            ctx: Arc::clone(&ctx),
        }),
        Arc::new(ImplementWaveNode {
            ctx: Arc::clone(&ctx),
        }),
        Arc::new(VerifyWaveNode {
            ctx: Arc::clone(&ctx),
        }),
        Arc::new(RepairWaveNode {
            ctx: Arc::clone(&ctx),
        }),
        Arc::new(IntegrateNode {
            ctx: Arc::clone(&ctx),
        }),
        limits.task_retries,
    )
    .map_err(|_| TurnStop::Static(ORCHESTRATE_GRAPH_FAILED))?;
    let client = host_client(job.cancel.clone())?;
    let run = match client.run_graph_traced(&graph, json!({})).await {
        Ok(run) => run,
        Err(GraphError::Cancelled) => return Err(TurnStop::Static(TURN_CANCELLED)),
        Err(_) => return Err(TurnStop::Static(ORCHESTRATE_GRAPH_FAILED)),
    };
    tracing::debug!(mermaid = run.mermaid(), "orchestrate graph");
    let Value::String(text) = run.value() else {
        return Err(TurnStop::Static(ORCHESTRATE_GRAPH_FAILED));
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

#[async_trait]
impl GraphCall for LeadNode {
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
        if self.ctx.cancel.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        let parent_id = self.ctx.hub.conversation_id();
        let known_ids: HashSet<String> = self
            .ctx
            .agents
            .wave_snapshot(&parent_id)
            .await
            .map(|run| run.tasks.into_iter().map(|task| task.id).collect())
            .unwrap_or_default();

        let source = if self.ctx.unattended {
            &self.ctx.hub.unattended_tools
        } else {
            &self.ctx.hub.tools
        };
        let tools = lead_registry(source).await;
        let current_prep = self.ctx.prep.lock().await.clone();
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let job = Job {
            command_id: self.ctx.command_id.clone(),
            prompt: String::new(),
            images: Vec::new(),
            unattended: self.ctx.unattended,
            cancel: self.ctx.cancel.clone(),
        };
        let finished = {
            let _lead_graph = self.ctx.agents.enter_lead_graph(&parent_id);
            self.ctx
                .hub
                .drive_limited(
                    &job,
                    &current_prep,
                    &self.ctx.prompt,
                    &tools,
                    ToolRoundLimit {
                        max_tool_rounds: self.ctx.hub.max_tool_rounds,
                        failures: tracker,
                        answer_after_tool_cap: false,
                    },
                )
                .await
        };

        let finished = match finished {
            Ok(finished) => finished,
            Err(stop) if stop.as_str() == TURN_CANCELLED || self.ctx.cancel.is_cancelled() => {
                return Err(GraphError::Cancelled);
            }
            Err(stop) => {
                return Ok(json!({
                    "next": "report",
                    "text": stop.as_str(),
                }));
            }
        };

        {
            let mut last = self.ctx.last.lock().await;
            last.text = finished.reply.text.clone();
            last.usage = finished.reply.usage.as_ref().map(|usage| TokenCounts {
                prompt_tokens: usage.prompt_tokens,
                cached_tokens: usage.cached_tokens,
            });
            last.reasoning = finished.reasoning.clone();
        }

        let Some(run) = self.ctx.agents.wave_snapshot(&parent_id).await else {
            return Ok(json!({
                "next": "reply",
                "text": finished.reply.text,
            }));
        };
        if run.status == RunStatus::Stopped {
            return Ok(json!({
                "next": "report",
                "text": stop_report(&run),
            }));
        }

        let new_tasks: Vec<_> = run
            .tasks
            .iter()
            .filter(|task| !known_ids.contains(&task.id))
            .collect();
        let active_new: Vec<String> = new_tasks
            .iter()
            .filter(|task| !task.status.terminal())
            .map(|task| task.id.clone())
            .collect();
        if active_new.is_empty() {
            return Ok(json!({
                "next": "reply",
                "text": finished.reply.text,
            }));
        }

        let assistant_note = if finished.reply.text.trim().is_empty() {
            "Spawned the next wave of tasks.".to_string()
        } else {
            finished.reply.text.clone()
        };
        self.ctx.prep.lock().await.messages.push(TurnMessage {
            role: TurnRole::Assistant,
            text: assistant_note,
            images: Vec::new(),
        });
        *self.ctx.wave_ids.lock().await = active_new.clone();

        let has_implementer = new_tasks
            .iter()
            .any(|task| !task.status.terminal() && task.brief.role.spec().awaits_verify);
        let next = if has_implementer {
            "implement_wave"
        } else {
            "wait_wave"
        };
        Ok(json!({
            "next": next,
            "text": finished.reply.text,
            "wave": active_new,
        }))
    }
}

#[cfg(test)]
mod tests;
