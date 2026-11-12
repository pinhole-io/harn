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

use super::machine::{
    CODE_LANE_NO_SHELL, CODE_LANE_PROMPT, FailureTracker, intersect_tools, with_workflow_prompt,
};
use super::state::{Budget, Lane, RunState, TaskType};
use super::verify::CODE_ID;
use super::workflow::WorkflowSpec;
use crate::turns::completion::{ModelReply, PromptBlocks, TokenCounts};
use crate::turns::hub::{Job, TurnHub, TurnStop};
use crate::turns::limits::{CODE_GRAPH_FAILED, TURN_CANCELLED};
use crate::turns::plugin::TurnPrep;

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
    prep: TurnPrep,
    prompt: PromptBlocks,
    workflow: WorkflowSpec,
    last: Arc<Mutex<Option<EditRecord>>>,
}

struct TestNode {
    hub: Arc<TurnHub>,
    cancel: superglue::cancel::CancellationToken,
    unattended: bool,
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
    pub(super) async fn run_code_graph(
        self: &Arc<Self>,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        workflow: &WorkflowSpec,
    ) -> Result<crate::turns::hub::Finished, TurnStop> {
        let last = Arc::new(Mutex::new(None));
        let edit = Arc::new(EditNode {
            hub: Arc::clone(self),
            command_id: job.command_id.clone(),
            cancel: job.cancel.clone(),
            unattended: job.unattended,
            prep: prep.clone(),
            prompt: prompt.clone(),
            workflow: workflow.clone(),
            last: Arc::clone(&last),
        });
        let test = Arc::new(TestNode {
            hub: Arc::clone(self),
            cancel: job.cancel.clone(),
            unattended: job.unattended,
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
        Ok(crate::turns::hub::Finished {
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
        if state.get("test").is_some() {
            self.hub
                .publish_delta(&self.command_id, RETRY_STATUS)
                .await
                .map_err(|_| GraphError::Stalled)?;
        }
        let mut prompt = with_workflow_prompt(&self.prompt, &self.workflow);
        if let Some(evidence) = state
            .get("test")
            .and_then(|test| test.get("evidence"))
            .and_then(Value::as_str)
            .filter(|evidence| !evidence.is_empty())
        {
            prompt.volatile.push(evidence.to_string());
        }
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
                &self.prep,
                &prompt,
                &tools,
                super::ToolRoundLimit {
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
        let stop = !pass && (skipped || attempt >= u64::from(EDIT_VISITS));
        tracing::debug!(
            pass,
            stop,
            attempt,
            evidence_len = result.evidence.len(),
            "code graph test"
        );
        Ok(json!({
            "pass": pass,
            "stop": stop,
            "evidence": result.evidence,
        }))
    }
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
        lane: Lane::Code,
        task_type: TaskType::Code,
        success_criteria: String::new(),
        verifier_id: CODE_ID.to_string(),
        plan: Vec::new(),
        step_idx: 0,
        retries: 0,
        failure_signatures: Vec::new(),
        budget: Budget::for_lane(Lane::Code),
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
pub(super) fn host_client(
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
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use serde_json::{Value, json};
    use superglue::graph::{GraphCall, GraphError};

    use super::{EDIT_VISITS, code_edit_graph, edit_error_report};

    fn client() -> superglue::Client {
        superglue::Client::builder()
            .api_key("test")
            .build()
            .expect("client")
    }

    struct ScriptEdit {
        calls: AtomicUsize,
        stuck: bool,
        evidence: std::sync::Mutex<String>,
    }

    #[async_trait]
    impl GraphCall for ScriptEdit {
        async fn call(
            &self,
            _client: &superglue::Client,
            state: &Value,
        ) -> Result<Value, GraphError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(evidence) = state
                .get("test")
                .and_then(|test| test.get("evidence"))
                .and_then(Value::as_str)
            {
                *self.evidence.lock().expect("evidence") = evidence.to_string();
            }
            let attempt = state
                .get("edit")
                .and_then(|edit| edit.get("attempt"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                + 1;
            let text = if call == 1 { "draft" } else { "fixed" };
            Ok(json!({
                "text": text,
                "attempt": attempt,
                "stuck": self.stuck,
            }))
        }
    }

    struct ScriptTest {
        calls: AtomicUsize,
        /// Fail this many times, then pass. `None` fails until the visit cap.
        fail_first: Option<usize>,
    }

    #[async_trait]
    impl GraphCall for ScriptTest {
        async fn call(
            &self,
            _client: &superglue::Client,
            state: &Value,
        ) -> Result<Value, GraphError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let attempt = state
                .get("edit")
                .and_then(|edit| edit.get("attempt"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let pass = self.fail_first.is_some_and(|fails| call > fails);
            let stop = !pass && attempt >= u64::from(EDIT_VISITS);
            Ok(json!({
                "pass": pass,
                "stop": stop,
                "evidence": if pass { "" } else { "fail" },
            }))
        }
    }

    #[tokio::test]
    async fn passing_test_runs_one_edit() {
        let edit = Arc::new(ScriptEdit {
            calls: AtomicUsize::new(0),
            stuck: false,
            evidence: std::sync::Mutex::new(String::new()),
        });
        let test = Arc::new(ScriptTest {
            calls: AtomicUsize::new(0),
            fail_first: Some(0),
        });
        let graph = code_edit_graph(Arc::clone(&edit) as Arc<dyn GraphCall>, test).unwrap();
        let run = client().run_graph_traced(&graph, json!({})).await.unwrap();
        assert_eq!(run.value(), &json!("draft"));
        assert_eq!(edit.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_test_then_pass_shows_the_evidence() {
        let edit = Arc::new(ScriptEdit {
            calls: AtomicUsize::new(0),
            stuck: false,
            evidence: std::sync::Mutex::new(String::new()),
        });
        let test = Arc::new(ScriptTest {
            calls: AtomicUsize::new(0),
            fail_first: Some(1),
        });
        let graph = code_edit_graph(
            Arc::clone(&edit) as Arc<dyn GraphCall>,
            Arc::clone(&test) as Arc<dyn GraphCall>,
        )
        .unwrap();
        let run = client().run_graph_traced(&graph, json!({})).await.unwrap();
        assert_eq!(run.value(), &json!("fixed"));
        assert_eq!(edit.calls.load(Ordering::SeqCst), 2);
        assert_eq!(test.calls.load(Ordering::SeqCst), 2);
        assert_eq!(edit.evidence.lock().expect("evidence").as_str(), "fail");
    }

    #[tokio::test]
    async fn three_failures_report_without_visit_limit() {
        let edit = Arc::new(ScriptEdit {
            calls: AtomicUsize::new(0),
            stuck: false,
            evidence: std::sync::Mutex::new(String::new()),
        });
        let test = Arc::new(ScriptTest {
            calls: AtomicUsize::new(0),
            fail_first: None,
        });
        let graph = code_edit_graph(edit, test).unwrap();
        let run = client()
            .run_graph_traced(&graph, json!({}))
            .await
            .expect("cap routes to report");
        assert_eq!(run.value(), &json!("fixed\n\nfail"));
    }

    #[tokio::test]
    async fn stuck_edit_skips_the_test() {
        let edit = Arc::new(ScriptEdit {
            calls: AtomicUsize::new(0),
            stuck: true,
            evidence: std::sync::Mutex::new(String::new()),
        });
        let test = Arc::new(ScriptTest {
            calls: AtomicUsize::new(0),
            fail_first: None,
        });
        let graph = code_edit_graph(edit, Arc::clone(&test) as Arc<dyn GraphCall>).unwrap();
        let run = client().run_graph_traced(&graph, json!({})).await.unwrap();
        assert_eq!(run.value(), &json!("draft"));
        assert_eq!(test.calls.load(Ordering::SeqCst), 0);
    }

    struct StopEdit;

    #[async_trait]
    impl GraphCall for StopEdit {
        async fn call(
            &self,
            _client: &superglue::Client,
            _state: &Value,
        ) -> Result<Value, GraphError> {
            Ok(edit_error_report("exceeded max tool rounds (8)", 1))
        }
    }

    #[tokio::test]
    async fn edit_error_is_the_report() {
        let test = Arc::new(ScriptTest {
            calls: AtomicUsize::new(0),
            fail_first: None,
        });
        let graph =
            code_edit_graph(Arc::new(StopEdit), Arc::clone(&test) as Arc<dyn GraphCall>).unwrap();
        let run = client().run_graph_traced(&graph, json!({})).await.unwrap();
        assert_eq!(run.value(), &json!("exceeded max tool rounds (8)"));
        assert_eq!(test.calls.load(Ordering::SeqCst), 0);
    }
}
