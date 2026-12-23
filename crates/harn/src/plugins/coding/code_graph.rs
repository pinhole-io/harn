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
            .unwrap_or_else(|error| panic!("client: {error:?}"))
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
                *self
                    .evidence
                    .lock()
                    .unwrap_or_else(|error| panic!("evidence: {error:?}")) = evidence.to_string();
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
        let graph = code_edit_graph(Arc::clone(&edit) as Arc<dyn GraphCall>, test)
            .unwrap_or_else(|error| panic!("{error:?}"));
        let run = client()
            .run_graph_traced(&graph, json!({}))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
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
        .unwrap_or_else(|error| panic!("{error:?}"));
        let run = client()
            .run_graph_traced(&graph, json!({}))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(run.value(), &json!("fixed"));
        assert_eq!(edit.calls.load(Ordering::SeqCst), 2);
        assert_eq!(test.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            edit.evidence
                .lock()
                .unwrap_or_else(|error| panic!("evidence: {error:?}"))
                .as_str(),
            "fail"
        );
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
        let graph = code_edit_graph(edit, test).unwrap_or_else(|error| panic!("{error:?}"));
        let run = client()
            .run_graph_traced(&graph, json!({}))
            .await
            .unwrap_or_else(|error| panic!("cap routes to report: {error:?}"));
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
        let graph = code_edit_graph(edit, Arc::clone(&test) as Arc<dyn GraphCall>)
            .unwrap_or_else(|error| panic!("{error:?}"));
        let run = client()
            .run_graph_traced(&graph, json!({}))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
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
        let graph = code_edit_graph(Arc::new(StopEdit), Arc::clone(&test) as Arc<dyn GraphCall>)
            .unwrap_or_else(|error| panic!("{error:?}"));
        let run = client()
            .run_graph_traced(&graph, json!({}))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(run.value(), &json!("exceeded max tool rounds (8)"));
        assert_eq!(test.calls.load(Ordering::SeqCst), 0);
    }

    struct RecordingCompleter {
        seen_messages: std::sync::Mutex<Vec<Vec<crate::turns::TurnMessage>>>,
    }

    impl crate::turns::Completer for RecordingCompleter {
        fn complete<'a>(
            &'a self,
            request: crate::turns::CompletionRequest<'a>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                    > + Send
                    + 'a,
            >,
        > {
            let mut guard = self
                .seen_messages
                .lock()
                .unwrap_or_else(|error| panic!("seen: {error:?}"));
            let attempt = guard.len() + 1;
            guard.push(request.messages.to_vec());
            drop(guard);
            Box::pin(async move {
                Ok(crate::turns::ModelReply {
                    text: format!("attempt-{attempt}"),
                    usage: None,
                })
            })
        }
    }

    struct SequencedTool {
        name: &'static str,
        responses: std::sync::Mutex<std::collections::VecDeque<Value>>,
    }

    #[async_trait]
    impl superglue::tools::Tool for SequencedTool {
        fn spec(&self) -> superglue::tools::ToolSpec {
            superglue::tools::ToolSpec::new(self.name, json!({}))
        }

        async fn call(
            &self,
            _arguments: Value,
        ) -> Result<Value, superglue::tools::ToolInvokeError> {
            let mut guard = self
                .responses
                .lock()
                .unwrap_or_else(|error| panic!("responses: {error:?}"));
            Ok(guard
                .pop_front()
                .unwrap_or_else(|| json!({"ok": true, "exit_code": 0})))
        }
    }

    async fn test_hub(
        completer: Arc<dyn crate::turns::Completer>,
        shell_responses: Vec<Value>,
    ) -> Arc<crate::turns::TurnHub> {
        let log = Arc::new(tokio::sync::Mutex::new(
            crate::server::log::EventLog::new_for("test"),
        ));
        let tools = superglue::tools::ToolRegistry::new();
        tools
            .register(Arc::new(SequencedTool {
                name: "read",
                responses: std::sync::Mutex::new(std::collections::VecDeque::from(vec![
                    json!({"content": "[package]"}),
                    json!({"content": "[package]"}),
                    json!({"content": "[package]"}),
                ])),
            }))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        tools
            .register(Arc::new(SequencedTool {
                name: "shell",
                responses: std::sync::Mutex::new(shell_responses.into()),
            }))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        let bus = Arc::new(crate::turns::ToolBus::new(Arc::clone(&log), "test"));
        let model = Arc::new(std::sync::Mutex::new("test-model".to_string()));
        let thinking = Arc::new(std::sync::Mutex::new("none".to_string()));
        let tool_state = Arc::new(crate::turns::RuntimeToolState::new(
            Arc::clone(&model),
            Arc::clone(&thinking),
        ));
        Arc::new(crate::turns::TurnHub::new_with_session(
            crate::turns::TurnHubConfig {
                log,
                completer,
                plugins: Vec::new(),
                tools,
                unattended_tools: superglue::tools::ToolRegistry::new(),
                bus,
                input: Arc::new(crate::plugins::user_input::InputBroker::new()),
                client: Arc::new(crate::turns::ClientBroker::new()),
                trusted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                tool_state,
                pending: Vec::new(),
                slots: crate::turns::ModelSlots { model, thinking },
                session: None,
                conversation_id: String::new(),
                max_tool_rounds: 8,
                workflows: crate::turns::control::WorkflowRegistry::with_chat(4),
                skip_approvals: true,
                context_windows: crate::turns::ContextWindows::default(),
                coordination: crate::config::CoordinationMode::Single,
                agents: None,
                agent: &crate::plugins::coding::HARN,
                client_prompt: String::new(),
                bind_plugin_session: false,
            },
        ))
    }

    #[tokio::test]
    async fn retry_preserves_prior_attempt_context() {
        let completer = Arc::new(RecordingCompleter {
            seen_messages: std::sync::Mutex::new(Vec::new()),
        });
        let hub = test_hub(
            Arc::clone(&completer) as Arc<dyn crate::turns::Completer>,
            vec![
                json!({"ok": true, "exit_code": 1, "stdout": "", "stderr": "error A"}),
                json!({"ok": true, "exit_code": 0, "stdout": "ok", "stderr": ""}),
            ],
        )
        .await;
        let prep = crate::turns::TurnPrep {
            messages: vec![crate::turns::TurnMessage {
                role: crate::turns::TurnRole::User,
                text: "fix bug".to_string(),
                images: Vec::new(),
            }],
        };
        let job = crate::turns::Job {
            command_id: "cmd-1".to_string(),
            prompt: "fix bug".to_string(),
            images: Vec::new(),
            unattended: false,
            cancel: superglue::cancel::CancellationToken::new(),
        };
        let prompt = crate::turns::PromptBlocks::cached_only("system");
        let workflow = crate::turns::control::WorkflowRegistry::with_chat(4)
            .chat()
            .clone();
        let finished = match hub.run_code_graph(&job, &prep, &prompt, &workflow).await {
            Ok(finished) => finished,
            Err(stop) => panic!("unexpected stop: {}", stop.as_str()),
        };
        assert_eq!(finished.reply.text, "attempt-2");

        let seen = completer
            .seen_messages
            .lock()
            .unwrap_or_else(|error| panic!("seen: {error:?}"));
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].len(), 1);
        assert_eq!(seen[1].len(), 3);
        assert_eq!(seen[1][0].text, "fix bug");
        assert_eq!(seen[1][1].text, "attempt-1");
        assert!(seen[1][2].text.contains("error A"), "{}", seen[1][2].text);
    }

    #[tokio::test]
    async fn identical_verifier_failure_stops_early() {
        let completer = Arc::new(RecordingCompleter {
            seen_messages: std::sync::Mutex::new(Vec::new()),
        });
        let hub = test_hub(
            Arc::clone(&completer) as Arc<dyn crate::turns::Completer>,
            vec![
                json!({"ok": true, "exit_code": 1, "stdout": "", "stderr": "identical panic"}),
                json!({"ok": true, "exit_code": 1, "stdout": "", "stderr": "identical   panic"}),
                json!({"ok": true, "exit_code": 0, "stdout": "ok", "stderr": ""}),
            ],
        )
        .await;
        let prep = crate::turns::TurnPrep {
            messages: vec![crate::turns::TurnMessage {
                role: crate::turns::TurnRole::User,
                text: "fix bug".to_string(),
                images: Vec::new(),
            }],
        };
        let job = crate::turns::Job {
            command_id: "cmd-2".to_string(),
            prompt: "fix bug".to_string(),
            images: Vec::new(),
            unattended: false,
            cancel: superglue::cancel::CancellationToken::new(),
        };
        let prompt = crate::turns::PromptBlocks::cached_only("system");
        let workflow = crate::turns::control::WorkflowRegistry::with_chat(4)
            .chat()
            .clone();
        let finished = match hub.run_code_graph(&job, &prep, &prompt, &workflow).await {
            Ok(finished) => finished,
            Err(stop) => panic!("unexpected stop: {}", stop.as_str()),
        };
        assert_eq!(
            completer
                .seen_messages
                .lock()
                .unwrap_or_else(|error| panic!("seen: {error:?}"))
                .len(),
            2
        );
        assert!(finished.reply.text.contains("identical   panic"));
    }
}
