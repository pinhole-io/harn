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
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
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
    async fn call(&self, _client: &superglue::Client, state: &Value) -> Result<Value, GraphError> {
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
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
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

    async fn call(&self, _arguments: Value) -> Result<Value, superglue::tools::ToolInvokeError> {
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
