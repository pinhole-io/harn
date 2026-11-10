//! Fixed-prompt checks for the turn machine and the real tool validators.
//!
//! The scripted cases do not call a provider. `live` runs the same prompts
//! through the configured model and writes a report.

mod live;
mod spec;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{FrameDecoder, cancel_command, decode_message, submit_command};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, broadcast};

use super::completion::{Completer, CompleterError, CompletionRequest, ModelReply};
use super::limits::TURN_CANCELLED;
use super::{Lane, TurnHub, TurnHubConfig, TurnPlugin};
use crate::config::{CoordinationMode, SwarmLimits};
use crate::plugins::agents::{AgentCoordinator, Agents};
use crate::plugins::fetch::Fetch;
use crate::plugins::plan::Plans;
use crate::plugins::sessions::Sessions;
use crate::plugins::skills::Skills;
use crate::plugins::tools_core::ToolsCore;
use crate::plugins::user_input::{InputBroker, UserInput};
use crate::server::log::{CommandOutcome, EventLog, LiveEvent};

const HUB_CAP: u32 = 50;
const WORKFLOW_ROUNDS: u32 = 4;
const PARENT: &str = "eval";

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
    lane: Mutex<Option<Lane>>,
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
        if let Some(hub) = self.hub.get().and_then(Weak::upgrade) {
            if let Some(state) = hub.run_state.lock().await.as_ref() {
                *self.lane.lock().await = Some(state.lane);
            }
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

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch() -> Scratch {
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox")
        .join(format!(
            "harn-turn-eval-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
    std::fs::create_dir_all(&path).expect("eval scratch");
    Scratch(path)
}

fn plugins(root: &Path, agents: Option<Arc<AgentCoordinator>>) -> Vec<Arc<dyn TurnPlugin>> {
    let mut plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(ToolsCore::new(root.to_path_buf())),
        Arc::new(Plans::new(root.join("plans.json"))),
        Arc::new(Fetch::new()),
        Arc::new(UserInput::new(Arc::new(InputBroker::new()))),
        Arc::new(Skills),
        Arc::new(Sessions::memory("test")),
    ];
    if let Some(coordinator) = agents {
        let agents = Agents::new(coordinator);
        if let Some(runtime) = TurnPlugin::for_runtime(&agents, PARENT) {
            plugins.push(runtime);
        }
    }
    plugins
}

async fn open_eval(
    completer: Arc<dyn super::Completer>,
    coordination: CoordinationMode,
    root: &Path,
    max_tool_rounds: u32,
    tool_loop_rounds: u32,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    let agents = match coordination {
        CoordinationMode::Orchestrate => {
            let coordinator = AgentCoordinator::new(root.join("agents"));
            coordinator
                .configure(
                    CoordinationMode::Orchestrate,
                    SwarmLimits::default(),
                    root.to_path_buf(),
                )
                .await;
            Some(coordinator)
        }
        CoordinationMode::Single => None,
    };
    let plugins = plugins(root, agents.clone());
    let mut log = EventLog::new();
    match log.record_ready("srv", "0.1.0") {
        Ok(_) => {}
        Err(()) => panic!("ready"),
    }
    let log = Arc::new(Mutex::new(log));
    let live = log.lock().await.subscribe(0).live;
    let bus = Arc::new(super::ToolBus::new(Arc::clone(&log), PARENT.to_string()));
    let tools = match super::registry_from_excluding(&plugins, Arc::clone(&bus), &["shell"]).await {
        Ok(tools) => tools,
        Err(error) => panic!("registry: {}", error.message),
    };
    let unattended_tools =
        match super::registry_from_excluding(&plugins, Arc::clone(&bus), &["shell", "ask_user"])
            .await
        {
            Ok(tools) => tools,
            Err(error) => panic!("unattended registry: {}", error.message),
        };
    let model_name = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let tool_state = Arc::new(super::RuntimeToolState::new(
        Arc::clone(&model_name),
        Arc::clone(&thinking),
    ));
    let workflows = match super::registry_from_plugins(&plugins, tool_loop_rounds) {
        Ok(workflows) => workflows,
        Err(error) => panic!("workflows: {error}"),
    };
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log,
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input: Arc::new(InputBroker::new()),
        tool_state,
        pending: Vec::new(),
        slots: super::ModelSlots {
            model: model_name,
            thinking,
        },
        session: None,
        conversation_id: PARENT.to_string(),
        max_tool_rounds,
        workflows,
        skip_approvals: true,
        allow_plan_execute: true,
        context_windows: super::ContextWindows::new(),
        coordination,
        agents,
    }));
    (hub, live)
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

fn decode_live(event: &LiveEvent) -> AgentEventEnvelope {
    let mut decoder = FrameDecoder::new();
    let payloads = match decoder.push(&event.frame) {
        Ok(payloads) => payloads,
        Err(error) => panic!("frame: {error}"),
    };
    let payload = match payloads.first() {
        Some(payload) => payload.as_slice(),
        None => panic!("empty frame"),
    };
    match decode_message::<AgentEventEnvelope>(payload) {
        Ok(envelope) => envelope,
        Err(error) => panic!("decode: {error}"),
    }
}

fn event_kind(envelope: &AgentEventEnvelope) -> &'static str {
    match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Assistant(_)) => "assistant",
        Some(v1::agent_event::Event::Error(_)) => "error",
        _ => "other",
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
    let (hub, mut live) =
        open_eval(model.clone(), coordination, root, HUB_CAP, WORKFLOW_ROUNDS).await;
    model.bind(&hub);
    let ack = ack_of(hub.handle(submit_command("c1", prompt, "cli")).await);
    assert!(ack.accepted, "{}", ack.error);
    assistant_text(&wait_kind(&mut live, "assistant").await)
}

async fn fail_prompt(
    model: Arc<EvalModel>,
    coordination: CoordinationMode,
    root: &Path,
    prompt: &str,
) -> String {
    let (hub, mut live) =
        open_eval(model.clone(), coordination, root, HUB_CAP, WORKFLOW_ROUNDS).await;
    model.bind(&hub);
    let ack = ack_of(hub.handle(submit_command("c1", prompt, "cli")).await);
    assert!(ack.accepted, "{}", ack.error);
    error_text(&wait_kind(&mut live, "error").await)
}

fn error_text(envelope: &AgentEventEnvelope) -> String {
    match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Error(event)) => event.message.clone(),
        _ => panic!("expected error"),
    }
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
async fn answer_keeps_the_scripted_sentence() {
    let model = EvalModel::new("answer", Script::Reply(ANSWER));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "explain a Rust lifetime",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some(Lane::Answer));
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
    assert_eq!(*model.lane.lock().await, Some(Lane::Read));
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
    assert_eq!(*model.lane.lock().await, Some(Lane::ToolLoop));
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
    assert_eq!(*model.lane.lock().await, Some(Lane::Code));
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
    assert_eq!(*model.lane.lock().await, Some(Lane::Research));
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
    assert_eq!(*model.lane.lock().await, Some(Lane::PlanExecute));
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
    assert!(text.contains("a dependent task names the tasks it waits on"));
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
    let (hub, mut live) = open_eval(
        model.clone(),
        CoordinationMode::Single,
        &scratch.0,
        HUB_CAP,
        WORKFLOW_ROUNDS,
    )
    .await;
    model.bind(&hub);
    let ack = ack_of(
        hub.handle(submit_command("c1", "hold this turn", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    entered.notified().await;
    let stop = ack_of(hub.handle(cancel_command("c2", "cli")).await);
    assert!(stop.accepted, "{}", stop.error);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, TURN_CANCELLED);
        }
        _ => panic!("expected error"),
    }
}
