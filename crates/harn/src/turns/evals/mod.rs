//! Fixed-prompt checks for the turn machine and the real tool validators.
//!
//! The scripted cases do not call a provider. `live` runs the same prompts
//! through the configured model and writes a report.

mod cache;
mod coverage;
mod harness;
mod live;
mod spec;

use harness::{EvalSession, Scratch, decode_live, event_kind, open, scratch};

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{cancel_command, submit_command};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, broadcast};

use super::TurnHub;
use super::completion::{Completer, CompleterError, CompletionRequest, ModelReply};
use super::limits::TURN_CANCELLED;
use crate::config::CoordinationMode;
use crate::server::log::{CommandOutcome, LiveEvent};

const HUB_CAP: u32 = 50;
const WORKFLOW_ROUNDS: u32 = 4;
/// Parent conversation id. `ConversationManager::runtime` accepts only hex ids.
const PARENT: &str = "a11ce0de";

const ANSWER: &str = "A lifetime names the scope of a borrow.";
const READ_PATH: &str = "projects/harn/crates/harn/src/turns/hub.rs";
const PLANS_REPLY: &str = "The saved plans are empty.";
const CODE_REPLY: &str = "The edit is ready.";
const RESEARCH_REPLY: &str = "Source: config.rs sets the default tool rounds.";
const STEP_REPLY: &str = "listed the root";
const LEAD_REPLY: &str = "The lead is ready.";

const PLAN_DRAFT: &str = r#"{"steps":[
{"id":"1","intent":"List the workspace root","tools":["read"],"expected":"names","risk":"read"},
{"id":"2","intent":"Read README.md","tools":["read"],"expected":"text","risk":"read"},
{"id":"3","intent":"Write the note","tools":["read"],"expected":"note","risk":"read"}
]}"#;

enum Script {
    Reply(&'static str),
    Draft {
        body: &'static str,
        step: &'static str,
    },
    ReadFile(&'static str),
    Cite(&'static str),
    PlanCommit,
    AgentBrief,
    Cancel {
        entered: Arc<Notify>,
    },
}

struct EvalModel {
    chooser: String,
    script: Script,
    hub: OnceLock<Weak<TurnHub>>,
    lane: Mutex<Option<String>>,
    tools: Mutex<Vec<String>>,
    rounds: AtomicU32,
    calls: AtomicUsize,
}

impl EvalModel {
    fn new(lane: &str, script: Script) -> Arc<Self> {
        Arc::new(Self {
            chooser: format!(r#"{{"workflow_id":"chat","lane":"{lane}"}}"#),
            script,
            hub: OnceLock::new(),
            lane: Mutex::new(None),
            tools: Mutex::new(Vec::new()),
            rounds: AtomicU32::new(0),
            calls: AtomicUsize::new(0),
        })
    }

    fn bind(self: &Arc<Self>, hub: &Arc<TurnHub>) {
        let _ = self.hub.set(Arc::downgrade(hub));
    }

    async fn note(&self, request: &CompletionRequest<'_>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.rounds.store(request.max_tool_rounds, Ordering::SeqCst);
        if let Some(hub) = self.hub.get().and_then(Weak::upgrade)
            && let Some(state) = hub.run_state.lock().await.as_ref()
        {
            *self.lane.lock().await = Some(state.lane.clone());
        }
        let mut names = Vec::new();
        for spec in request.tools.list_specs().await {
            names.push(spec.name);
        }
        names.sort();
        *self.tools.lock().await = names;
    }
}

fn reply(text: impl Into<String>) -> ModelReply {
    ModelReply {
        text: text.into(),
        usage: None,
    }
}

fn show_tool(result: Result<Value, superglue::tools::ToolInvokeError>) -> String {
    match result {
        Ok(value) => value.to_string(),
        Err(error) => error.to_string(),
    }
}

impl Completer for EvalModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| super::is_chooser_prompt(&message.text))
            {
                return Ok(reply(&self.chooser));
            }
            self.note(&request).await;
            let text = match &self.script {
                Script::Reply(text) => (*text).to_string(),
                Script::Draft { body, step } => {
                    if self.calls.load(Ordering::SeqCst) == 1 {
                        (*body).to_string()
                    } else {
                        (*step).to_string()
                    }
                }
                Script::ReadFile(path) => {
                    show_tool(request.tools.invoke("read", json!({ "path": path })).await)
                }
                Script::Cite(path) => {
                    let read = request.tools.invoke("read", json!({ "path": path })).await;
                    format!("Source: {path}\n{}", show_tool(read))
                }
                Script::PlanCommit => {
                    let missing = request
                        .tools
                        .invoke(
                            "plan",
                            json!({"action": "commit", "title": "Workspace check"}),
                        )
                        .await;
                    let saved = request
                        .tools
                        .invoke(
                            "plan",
                            json!({
                                "action": "commit",
                                "title": "Workspace check",
                                "overview": "Save the plan and stop.",
                                "tasks": [{"title": "List the root"}]
                            }),
                        )
                        .await;
                    format!("{}\n{}", show_tool(missing), show_tool(saved))
                }
                Script::AgentBrief => {
                    let spawned = request
                        .tools
                        .invoke(
                            "agents",
                            json!({
                                "action": "spawn",
                                "tasks": [{
                                    "label": "note",
                                    "objective": "Write the note",
                                    "context": "Write notes from README.md.",
                                    "scope": ["README.md"],
                                    "output_format": "Markdown",
                                    "definition_of_done": "The note exists",
                                    "dependency": "dependent",
                                    "depends_on": []
                                }]
                            }),
                        )
                        .await;
                    show_tool(spawned)
                }
                Script::Cancel { entered } => {
                    entered.notify_one();
                    request.cancel.cancelled().await;
                    return Err(CompleterError::Cancelled);
                }
            };
            Ok(reply(text))
        })
    }
}

async fn open_eval(
    completer: Arc<dyn super::Completer>,
    coordination: CoordinationMode,
    root: &Path,
    max_tool_rounds: u32,
    tool_loop_rounds: u32,
) -> EvalSession {
    open(
        completer,
        root,
        harness::EvalOptions::plain(coordination, max_tool_rounds, tool_loop_rounds),
    )
    .await
}

async fn wait_kind(rx: &mut broadcast::Receiver<LiveEvent>, kind: &str) -> AgentEventEnvelope {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let event = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(event)) => event,
            Ok(Err(error)) => panic!("live: {error}"),
            Err(_) => panic!("timed out waiting for {kind}"),
        };
        let envelope = decode_live(&event);
        if event_kind(&envelope) == kind {
            return envelope;
        }
    }
}

fn ack_of(outcome: CommandOutcome) -> harn_protocol::v1::CommandAck {
    match outcome {
        CommandOutcome::Ack(ack) => ack,
        CommandOutcome::BadRequest(reason) => panic!("bad request: {reason}"),
    }
}

fn assistant_text(envelope: &AgentEventEnvelope) -> String {
    match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Assistant(event)) => event.text.clone(),
        _ => panic!("expected assistant"),
    }
}

async fn finish_prompt(
    model: Arc<EvalModel>,
    coordination: CoordinationMode,
    root: &Path,
    prompt: &str,
) -> String {
    let mut session = open_eval(model.clone(), coordination, root, HUB_CAP, WORKFLOW_ROUNDS).await;
    model.bind(&session.hub);
    let hub = &session.hub;
    let live = &mut session.live;
    let ack = ack_of(hub.handle(submit_command("c1", prompt, "cli")).await);
    assert!(ack.accepted, "{}", ack.error);
    assistant_text(&wait_kind(live, "assistant").await)
}

async fn run_prompt(model: Arc<EvalModel>, coordination: CoordinationMode, prompt: &str) -> String {
    let scratch = scratch();
    finish_prompt(model, coordination, &scratch.0, prompt).await
}

async fn offered(model: &EvalModel) -> Vec<String> {
    model.tools.lock().await.clone()
}

fn has(names: &[String], tool: &str) -> bool {
    names.iter().any(|name| name == tool)
}

#[tokio::test]
async fn behavior_edit_applies_after_turns_evals() {
    let model = EvalModel::new("answer", Script::Reply(ANSWER));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "explain a Rust lifetime",
    )
    .await;
    assert_eq!(text, ANSWER);
    let proposal = scratch();
    let lua_dir = scratch();
    let role = r#"harn.role({
  name = "explorer",
  tools = { "read", "ls", "grep" },
  instructions = "Read the named paths.\ndone: yes",
})
"#;
    harn_lua::write_behavior(&proposal.0, "roles.lua", role)
        .unwrap_or_else(|error| panic!("{error:?}"));
    harn_lua::store_failure(
        &proposal.0,
        &harn_lua::FailureRecord {
            conversation_id: "abc123".to_string(),
            command_id: "c1".to_string(),
            verifier: "pass".to_string(),
            action: "the scripted reply matched".to_string(),
            file: "roles.lua".to_string(),
        },
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let view = harn_lua::read_proposer(&proposal.0).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(view.file, "roles.lua");
    assert!(!view.action.contains(ANSWER));
    assert!(!view.source.contains(ANSWER));
    let Err(blocked) = harn_lua::accept_behavior(&lua_dir.0, &proposal.0) else {
        panic!("accept ran before the suite");
    };
    assert_eq!(blocked.to_string(), "turns/evals has not passed");
    harn_lua::record_eval(&proposal.0, true).unwrap_or_else(|error| panic!("{error:?}"));
    harn_lua::accept_behavior(&lua_dir.0, &proposal.0).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(lua_dir.0.join("behavior/roles.lua").is_file());
    stamp_env_proposal();
}

fn stamp_env_proposal() {
    let Ok(id) = std::env::var("HARN_BEHAVIOR_STAMP") else {
        return;
    };
    if id.is_empty() {
        return;
    }
    let path = crate::behavior::proposal_dir(&crate::behavior::home(), &id)
        .unwrap_or_else(|error| panic!("{error:?}"));
    crate::behavior::record_eval(&path, true).unwrap_or_else(|error| panic!("{error:?}"));
}

#[tokio::test]
async fn answer_keeps_the_scripted_sentence() {
    let model = EvalModel::new("answer", Script::Reply(ANSWER));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "explain a Rust lifetime",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some("answer".to_string()));
    assert!(!has(&names, "read"));
    assert!(!has(&names, "write"));
    assert_eq!(text, ANSWER);
}

#[tokio::test]
async fn read_offers_read_and_returns_the_path() {
    let model = EvalModel::new("read", Script::Reply(READ_PATH));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "where `TurnHub` is defined",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some("read".to_string()));
    assert!(has(&names, "read"));
    assert!(text.contains(READ_PATH));
}

#[tokio::test]
async fn tool_loop_records_the_workflow_budget() {
    let model = EvalModel::new("tool_loop", Script::Reply(PLANS_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "show the saved plans",
    )
    .await;
    let rounds = model.rounds.load(Ordering::SeqCst);
    assert_eq!(*model.lane.lock().await, Some("tool_loop".to_string()));
    assert_eq!(rounds, WORKFLOW_ROUNDS);
    assert!(rounds <= HUB_CAP);
    assert_eq!(text, PLANS_REPLY);
}

#[tokio::test]
async fn code_runs_the_completer_once() {
    let model = EvalModel::new("code", Script::Reply(CODE_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "fix the failing test",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("code".to_string()));
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(text.contains(CODE_REPLY));
}

#[tokio::test]
async fn research_keeps_lookup_tools_and_cites_a_source() {
    let model = EvalModel::new("research", Script::Reply(RESEARCH_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "cite the config default for tool rounds",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some("research".to_string()));
    assert!(!has(&names, "write"));
    assert!(text.contains("Source:"));
}

#[tokio::test]
async fn plan_execute_drafts_steps_and_summarizes() {
    let model = EvalModel::new(
        "plan_execute",
        Script::Draft {
            body: PLAN_DRAFT,
            step: STEP_REPLY,
        },
    );
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "List the workspace root, read README.md, and write notes/plan-lane-check.md.",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("plan_execute".to_string()));
    assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    assert!(text.contains("Plan summary:"));
}

#[tokio::test]
async fn plan_commit_requires_an_overview_then_returns_an_id() {
    let model = EvalModel::new("tool_loop", Script::PlanCommit);
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "save this plan, then stop",
    )
    .await;
    assert!(text.contains("missing overview"));
    assert!(text.contains("plan_id"));
}

#[tokio::test]
async fn agents_brief_rejects_a_dependent_task_without_waits() {
    let model = EvalModel::new("tool_loop", Script::AgentBrief);
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Orchestrate,
        "Write the note with a dependent worker.",
    )
    .await;
    assert!(
        text.contains("a dependent task names the tasks it waits on"),
        "{text}"
    );
}

#[tokio::test]
async fn orchestrate_lead_records_the_hub_cap() {
    let model = EvalModel::new("tool_loop", Script::Reply(LEAD_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Orchestrate,
        "Check the lead round cap.",
    )
    .await;
    assert_eq!(model.rounds.load(Ordering::SeqCst), HUB_CAP);
    assert_eq!(text, LEAD_REPLY);
    let tools = model.tools.lock().await.clone();
    assert!(
        !tools.iter().any(|name| name == "read"),
        "the lead has no workspace tools: {tools:?}"
    );
    assert!(
        tools.iter().any(|name| name == "agents"),
        "the lead can spawn a child: {tools:?}"
    );
}

struct NamedTool(&'static str);

#[async_trait::async_trait]
impl superglue::tools::Tool for NamedTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.0, serde_json::json!({}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::Value::Null)
    }
}

#[tokio::test]
async fn orchestrate_lead_keeps_client_mcp_tools() {
    let model = EvalModel::new("tool_loop", Script::Reply(LEAD_REPLY));
    let scratch = scratch();
    let mut session = open_eval(
        model.clone(),
        CoordinationMode::Orchestrate,
        &scratch.0,
        HUB_CAP,
        WORKFLOW_ROUNDS,
    )
    .await;
    model.bind(&session.hub);
    for name in ["mancer_services", "mcp__other__ping"] {
        session
            .hub
            .tools
            .register(Arc::new(NamedTool(name)))
            .await
            .unwrap_or_else(|error| panic!("register {name}: {error:?}"));
        session
            .hub
            .unattended_tools
            .register(Arc::new(NamedTool(name)))
            .await
            .unwrap_or_else(|error| panic!("register unattended {name}: {error:?}"));
    }
    let hub = &session.hub;
    let live = &mut session.live;
    let ack = ack_of(
        hub.handle(submit_command("c1", "Check the lead desk tools.", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    let text = assistant_text(&wait_kind(live, "assistant").await);
    assert_eq!(text, LEAD_REPLY);
    let tools = model.tools.lock().await.clone();
    assert!(
        tools.iter().any(|name| name == "mancer_services"),
        "the lead keeps desk tools: {tools:?}"
    );
    assert!(
        tools.iter().any(|name| name == "mcp__other__ping"),
        "the lead keeps other client MCP tools: {tools:?}"
    );
    assert!(
        !tools.iter().any(|name| name == "read"),
        "the lead has no workspace tools: {tools:?}"
    );
    assert!(
        !tools.iter().any(|name| name == "shell"),
        "the lead has no shell: {tools:?}"
    );
}

#[tokio::test]
async fn orchestrate_answer_lane_does_not_spawn() {
    let model = EvalModel::new("answer", Script::Reply("Hi! How can I help?"));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Orchestrate,
        "What is the meaning of life?",
    )
    .await;
    assert_eq!(text, "Hi! How can I help?");
    let tools = model.tools.lock().await.clone();
    assert!(
        tools.iter().any(|name| name == "agents"),
        "the lead can spawn when the reply needs work: {tools:?}"
    );
    assert!(
        !tools.iter().any(|name| name == "read"),
        "the lead has no workspace tools: {tools:?}"
    );
}

#[tokio::test]
async fn cancel_stops_the_waiting_turn() {
    let entered = Arc::new(Notify::new());
    let model = EvalModel::new(
        "answer",
        Script::Cancel {
            entered: Arc::clone(&entered),
        },
    );
    let scratch = scratch();
    let mut session = open_eval(
        model.clone(),
        CoordinationMode::Single,
        &scratch.0,
        HUB_CAP,
        WORKFLOW_ROUNDS,
    )
    .await;
    model.bind(&session.hub);
    let hub = &session.hub;
    let live = &mut session.live;
    let ack = ack_of(
        hub.handle(submit_command("c1", "hold this turn", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    entered.notified().await;
    let stop = ack_of(hub.handle(cancel_command("c2", "cli")).await);
    assert!(stop.accepted, "{}", stop.error);
    let error = wait_kind(live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, TURN_CANCELLED);
        }
        _ => panic!("expected error"),
    }
}
