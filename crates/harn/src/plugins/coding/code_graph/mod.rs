//! Code lane: edit, run the code verifier, then reply or edit again.
//!
//! `begin` exists because a route target is not a start. The first edit is a
//! target of `begin` and of a failed test.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::graph::{Graph, GraphCall, GraphError};
use superglue::http::{ClientConfig, HttpClient};
use tokio::sync::Mutex;

use crate::turns::control::{
    CODE_ID, CODE_LANE_NO_SHELL, CODE_LANE_PROMPT, FailureTracker, RunState, ToolRoundLimit,
    WorkflowSpec, intersect_tools, with_workflow_prompt,
};
use crate::turns::{
    Budget, CODE_GRAPH_FAILED, Finished, Job, ModelReply, PromptBlocks, TURN_CANCELLED, TaskType,
    TokenCounts, TurnHub, TurnMessage, TurnPrep, TurnRole, TurnStop,
};

/// Edits allowed in one Code-lane run, including the first edit.
pub(super) const EDIT_VISITS: u32 = 3;

const RETRY_STATUS: &str = "Tests failed. Editing again.\n";

struct EditRecord {
    usage: Option<TokenCounts>,
    reasoning: String,
}

struct EditNode {
    hub: Arc<TurnHub>,
    command_id: String,
    cancel: superglue::cancel::CancellationToken,
    unattended: bool,
    prep: Arc<Mutex<TurnPrep>>,
    prompt: PromptBlocks,
    workflow: WorkflowSpec,
    last: Arc<Mutex<Option<EditRecord>>>,
}

struct TestNode {
    hub: Arc<TurnHub>,
    cancel: superglue::cancel::CancellationToken,
    unattended: bool,
    last_failure: Arc<Mutex<Option<String>>>,
}

pub(super) fn code_edit_graph(
    edit: Arc<dyn GraphCall>,
    test: Arc<dyn GraphCall>,
) -> Result<Graph, GraphError> {
    Graph::builder("code")
        .map("begin", "go")
        .call_with("edit", edit)
        .call_with("test", test)
        .call("reply", |_client, state| {
            Ok(Value::String(edit_text(state)))
        })
        .call("report", |_client, state| {
            Ok(Value::String(report_text(state)))
        })
        .visits("edit", EDIT_VISITS)
        .visits("test", EDIT_VISITS)
        .otherwise("begin", "edit")
        .when("edit", "stuck", json!(true), "report")
        .otherwise("edit", "test")
        .when("test", "pass", json!(true), "reply")
        .when("test", "stop", json!(true), "report")
        .otherwise("test", "edit")
        .write("reply", "answer")
        .write("report", "answer")
        .output("answer")
        .build()
}

impl TurnHub {
    pub(crate) async fn run_code_graph(
        self: &Arc<Self>,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        workflow: &WorkflowSpec,
    ) -> Result<Finished, TurnStop> {
        let last = Arc::new(Mutex::new(None));
        let edit = Arc::new(EditNode {
            hub: Arc::clone(self),
            command_id: job.command_id.clone(),
            cancel: job.cancel.clone(),
            unattended: job.unattended,
            prep: Arc::new(Mutex::new(prep.clone())),
            prompt: prompt.clone(),
            workflow: workflow.clone(),
            last: Arc::clone(&last),
        });
        let test = Arc::new(TestNode {
            hub: Arc::clone(self),
            cancel: job.cancel.clone(),
            unattended: job.unattended,
            last_failure: Arc::new(Mutex::new(None)),
        });
        let graph = code_edit_graph(edit, test).map_err(|_| TurnStop::Static(CODE_GRAPH_FAILED))?;
        let client = host_client(job.cancel.clone())?;
        let run = match client.run_graph_traced(&graph, json!({})).await {
            Ok(run) => run,
            Err(GraphError::Cancelled) => return Err(TurnStop::Static(TURN_CANCELLED)),
            Err(_) => return Err(TurnStop::Static(CODE_GRAPH_FAILED)),
        };
        tracing::debug!(mermaid = run.mermaid(), "code graph");
        let Value::String(text) = run.value() else {
            return Err(TurnStop::Static(CODE_GRAPH_FAILED));
        };
        let saved = last.lock().await.take();
        Ok(Finished {
            reply: ModelReply {
                text: text.clone(),
                usage: saved.as_ref().and_then(|record| {
                    record.usage.as_ref().map(|usage| TokenCounts {
                        prompt_tokens: usage.prompt_tokens,
                        cached_tokens: usage.cached_tokens,
                    })
                }),
            },
            reasoning: saved.map(|record| record.reasoning).unwrap_or_default(),
        })
    }
}

#[async_trait]
impl GraphCall for EditNode {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        if self.cancel.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        let attempt = previous_attempt(state).saturating_add(1);
        let evidence = state
            .get("test")
            .and_then(|test| test.get("evidence"))
            .and_then(Value::as_str)
            .filter(|evidence| !evidence.is_empty())
            .map(str::to_string);
        if state.get("test").is_some() {
            self.hub
                .publish_delta(&self.command_id, RETRY_STATUS)
                .await
                .map_err(|_| GraphError::Stalled)?;
        }
        let current_prep = {
            let mut guard = self.prep.lock().await;
            if let Some(evidence) = &evidence {
                guard.messages.push(TurnMessage {
                    role: TurnRole::User,
                    text: format!(
                        "Verification failed on the previous attempt. Fix the root cause without repeating full exploration.\n\n{evidence}"
                    ),
                    images: Vec::new(),
                });
            }
            guard.clone()
        };
        let mut prompt = with_workflow_prompt(&self.prompt, &self.workflow);
        let source = if self.unattended {
            &self.hub.unattended_tools
        } else {
            &self.hub.tools
        };
        let tools = intersect_tools(source, &self.workflow.tools).await;
        let has_shell = tools
            .list_specs()
            .await
            .iter()
            .any(|spec| spec.name == "shell");
        let instruction = if has_shell {
            CODE_LANE_PROMPT
        } else {
            CODE_LANE_NO_SHELL
        };
        prompt.volatile.push(instruction.to_string());
        let tracker = Arc::new(Mutex::new(FailureTracker::default()));
        let job = Job {
            command_id: self.command_id.clone(),
            prompt: String::new(),
            images: Vec::new(),
            unattended: self.unattended,
            cancel: self.cancel.clone(),
        };
        let finished = self
            .hub
            .drive_limited(
                &job,
                &current_prep,
                &prompt,
                &tools,
                ToolRoundLimit {
                    max_tool_rounds: self.workflow.max_rounds.max(1),
                    failures: Arc::clone(&tracker),
                    answer_after_tool_cap: !has_shell,
                },
            )
            .await;
        let stuck = tracker.lock().await.stuck;
        tracing::debug!(attempt, stuck, "code graph edit");
        match finished {
            Err(stop) if stop.as_str() == TURN_CANCELLED || self.cancel.is_cancelled() => {
                Err(GraphError::Cancelled)
            }
            Err(_) if stuck => Ok(edit_error_report(
                "Stopped: the same tool failure repeated.",
                attempt,
            )),
            Err(stop) => Ok(edit_error_report(stop.as_str(), attempt)),
            Ok(finished) => {
                let mut text = finished.reply.text;
                if stuck {
                    text = format!("{text}\n\nStopped: the same tool failure repeated.");
                }
                let assistant_text = if text.trim().is_empty() {
                    "Completed previous edit attempt.".to_string()
                } else {
                    text.clone()
                };
                self.prep.lock().await.messages.push(TurnMessage {
                    role: TurnRole::Assistant,
                    text: assistant_text,
                    images: Vec::new(),
                });
                *self.last.lock().await = Some(EditRecord {
                    usage: finished.reply.usage.map(|usage| TokenCounts {
                        prompt_tokens: usage.prompt_tokens,
                        cached_tokens: usage.cached_tokens,
                    }),
                    reasoning: finished.reasoning,
                });
                Ok(json!({
                    "text": text,
                    "attempt": attempt,
                    "stuck": stuck,
                }))
            }
        }
    }
}

#[async_trait]
impl GraphCall for TestNode {
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
        if self.cancel.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        let attempt = previous_attempt(state);
        let run_state = self
            .hub
            .run_state
            .lock()
            .await
            .clone()
            .unwrap_or_else(empty_code_state);
        let tools = if self.unattended {
            &self.hub.unattended_tools
        } else {
            &self.hub.tools
        };
        let result = self
            .hub
            .verifiers
            .get(CODE_ID)
            .verify(&run_state, tools)
            .await;
        let pass = result.ok && result.confidence > 0.0;
        let skipped = result.confidence == 0.0;
        let repeated = if !pass && !skipped {
            let normalized = normalize_failure(&result.evidence);
            let mut last = self.last_failure.lock().await;
            let same = !normalized.is_empty() && last.as_deref() == Some(normalized.as_str());
            *last = Some(normalized);
            same
        } else {
            false
        };
        let stop = !pass && (skipped || repeated || attempt >= u64::from(EDIT_VISITS));
        tracing::debug!(
            pass,
            stop,
            repeated,
            attempt,
            evidence_len = result.evidence.len(),
            "code graph test"
        );
        Ok(json!({
            "pass": pass,
            "stop": stop,
            "repeated": repeated,
            "evidence": result.evidence,
        }))
    }
}

fn normalize_failure(evidence: &str) -> String {
    evidence.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn edit_error_report(reason: &str, attempt: u64) -> Value {
    json!({
        "text": reason,
        "attempt": attempt,
        "stuck": true,
    })
}

fn previous_attempt(state: &Value) -> u64 {
    state
        .get("edit")
        .and_then(|edit| edit.get("attempt"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn edit_text(state: &Value) -> String {
    state
        .get("edit")
        .and_then(|edit| edit.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn report_text(state: &Value) -> String {
    let text = edit_text(state);
    let evidence = state
        .get("test")
        .and_then(|test| test.get("evidence"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if evidence.is_empty() {
        text
    } else {
        format!("{text}\n\n{evidence}")
    }
}

fn empty_code_state() -> RunState {
    RunState {
        workflow_id: String::new(),
        lane: "code".to_string(),
        task_type: TaskType::Code,
        success_criteria: String::new(),
        verifier_id: CODE_ID.to_string(),
        plan: Vec::new(),
        step_idx: 0,
        retries: 0,
        failure_signatures: Vec::new(),
        budget: Budget::code(),
        pending_approval: None,
        notes: String::new(),
        verified: false,
        verify_evidence: String::new(),
        saved_plan_id: None,
        saved_task_refs: Vec::new(),
        saved_plan_error: String::new(),
    }
}

/// Host client for an in-process graph. The steps do not call a provider.
pub(crate) fn host_client(
    cancel: superglue::cancel::CancellationToken,
) -> Result<superglue::Client, TurnStop> {
    let mut options = superglue::chat::ChatOptions::new("http://127.0.0.1", "unused", "unused");
    options.cancel = Some(cancel);
    let http = HttpClient::new(ClientConfig::default())
        .map_err(|_| TurnStop::Static(CODE_GRAPH_FAILED))?;
    Ok(superglue::Client::from_parts(
        options,
        Arc::new(superglue::tools::ToolRegistry::new()),
        Arc::new(superglue::hooks::HookRegistry::new()),
        Arc::new(superglue::guardrails::GuardrailRegistry::new()),
        Arc::new(http),
    ))
}

#[cfg(test)]
mod tests;
