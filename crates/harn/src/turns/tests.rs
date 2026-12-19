use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{
    FrameDecoder, answer_text_command, cancel_command, decode_message, set_model_command,
    set_thinking_command, submit_command, unattended_submit_command,
};
use tokio::sync::{Mutex, Notify, broadcast};

use super::limits::{
    DELTA_IDLE_MS, INVALID_MODEL, INVALID_THINKING, TURN_CANCELLED, TURN_IN_PROGRESS,
};
use super::plugin::{Hook, TurnError};
use super::*;
use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::server::log::{CommandOutcome, EventLog, LiveEvent};

struct FailChooser {
    hub: std::sync::Mutex<std::sync::Weak<TurnHub>>,
    lane: Mutex<Option<String>>,
}

impl Completer for FailChooser {
    fn complete<'a>(
        &'a self,
        _request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let hub = self.hub.lock().ok().and_then(|slot| slot.upgrade());
            if let Some(hub) = hub
                && let Some(state) = hub.run_state.lock().await.as_ref()
            {
                *self.lane.lock().await = Some(state.lane.clone());
            }
            Ok(ModelReply {
                text: "still running".to_string(),
                usage: None,
            })
        })
    }

    fn choose<'a>(
        &'a self,
        _request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        Box::pin(async { Err(CompleterError::Failed("chooser down".to_string())) })
    }
}

struct Script {
    chunks: Vec<String>,
    calls: Arc<AtomicUsize>,
    system: Arc<Mutex<String>>,
    thinking: Arc<Mutex<Vec<String>>>,
}

fn chooser_messages(request: &CompletionRequest<'_>) -> bool {
    request
        .messages
        .iter()
        .any(|message| super::is_chooser_prompt(&message.text))
}

const CHOOSER_FALLBACK: &str = r#"{"workflow_id":"chat"}"#;

impl Completer for Script {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let thinking_level = request.thinking.to_string();
        let CompletionRequest { prompt, lane, .. } = request;
        let chunks = self.chunks.clone();
        let calls = Arc::clone(&self.calls);
        let system = Arc::clone(&self.system);
        let thinking = Arc::clone(&self.thinking);
        let system_prompt = prompt.joined();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            {
                let mut slot = system.lock().await;
                *slot = system_prompt;
            }
            thinking.lock().await.push(thinking_level);
            let mut full = String::new();
            for chunk in chunks {
                full.push_str(&chunk);
                lane.push(StreamPiece::Text(chunk));
            }
            Ok(ModelReply {
                text: full,
                usage: None,
            })
        })
    }
}

/// Pushes a short reply, then pauses so the idle flush can publish it.
struct PauseAfterText;

impl Completer for PauseAfterText {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { lane, .. } = request;
        Box::pin(async move {
            lane.push(StreamPiece::Text("hi".to_string()));
            tokio::time::sleep(std::time::Duration::from_millis(
                DELTA_IDLE_MS.saturating_mul(4),
            ))
            .await;
            Ok(ModelReply {
                text: "hi".to_string(),
                usage: None,
            })
        })
    }
}

struct Gate {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Completer for Gate {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { cancel, lane, .. } = request;
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            entered.notify_one();
            tokio::select! {
                () = cancel.cancelled() => Err(CompleterError::Cancelled),
                () = release.notified() => {
                    lane.push(StreamPiece::Text("ok".to_string()));
                    Ok(ModelReply {
                        text: "ok".to_string(),
                        usage: None,
                    })
                }
            }
        })
    }
}

struct Ping;

#[async_trait::async_trait]
impl superglue::tools::Tool for Ping {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new("ping", serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::json!({"ok": true}))
    }
}

struct PingPlugin;

impl TurnPlugin for PingPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("ping")
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![Arc::new(Ping)]
    }
}

struct Steps;

impl Completer for Steps {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { tools, lane, .. } = request;
        Box::pin(async move {
            lane.push(StreamPiece::Reasoning("Think".to_string()));
            lane.push(StreamPiece::Text("I will look".to_string()));
            if let Err(err) = tools.invoke("ping", serde_json::json!({})).await {
                return Err(CompleterError::Failed(crate::fault::safe_error(&err)));
            }
            lane.push(StreamPiece::Reasoning("Next".to_string()));
            lane.push(StreamPiece::Text("Done".to_string()));
            Ok(ModelReply {
                text: "Done".to_string(),
                usage: None,
            })
        })
    }
}

struct AskInput;

impl Completer for AskInput {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { tools, lane, .. } = request;
        Box::pin(async move {
            let answer = tools
                .invoke(
                    "ask_user",
                    serde_json::json!({
                        "prompt": "What is your name?",
                        "kind": "text"
                    }),
                )
                .await
                .map_err(|err| CompleterError::Failed(crate::fault::safe_error(&err)))?;
            let text = answer
                .get("value")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| CompleterError::Failed("missing input value".to_string()))?
                .to_string();
            lane.push(StreamPiece::Text(text.clone()));
            Ok(ModelReply { text, usage: None })
        })
    }
}

struct Suffix;

impl TurnPlugin for Suffix {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("suffix")
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move { slots.add(PromptSlot::StablePlugin, "RULE") })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        Box::pin(async move {
            let _ = hook;
            Ok(())
        })
    }
}

struct FailPlugin;

impl TurnPlugin for FailPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("fail")
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        Box::pin(async move {
            if let Hook::BeforeModel(_) = hook {
                return Err(TurnError {
                    message: "plugin failed",
                });
            }
            Ok(())
        })
    }
}

fn script(chunks: &[&str]) -> (Arc<Script>, Arc<AtomicUsize>, Arc<Mutex<String>>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let system = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(Script {
        chunks: chunks.iter().map(|chunk| (*chunk).to_string()).collect(),
        calls: Arc::clone(&calls),
        system: Arc::clone(&system),
        thinking: Arc::new(Mutex::new(Vec::new())),
    });
    (completer, calls, system)
}

async fn hub(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    hub_with_options(
        completer,
        plugins,
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        false,
    )
    .await
}

async fn hub_with_input(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    input: Arc<crate::plugins::user_input::InputBroker>,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    hub_with_options(completer, plugins, input, false).await
}

async fn hub_with_options(
    completer: Arc<dyn Completer>,
    mut plugins: Vec<Arc<dyn TurnPlugin>>,
    input: Arc<crate::plugins::user_input::InputBroker>,
    skip_approvals: bool,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    plugins.push(Arc::new(crate::plugins::sessions::Sessions::memory("test")));
    let mut log = EventLog::new();
    match log.record_ready("srv", "0.1.0") {
        Ok(_) => {}
        Err(()) => panic!("ready"),
    }
    let log = Arc::new(Mutex::new(log));
    let live = log.lock().await.subscribe(0).live;
    let bus = Arc::new(super::ToolBus::new(Arc::clone(&log), String::new()));
    let tools = match super::registry_from(&plugins, Arc::clone(&bus)).await {
        Ok(tools) => tools,
        Err(err) => panic!("registry: {}", err.message),
    };
    let unattended_tools =
        match super::registry_from_excluding(&plugins, Arc::clone(&bus), &["ask_user"]).await {
            Ok(tools) => tools,
            Err(err) => panic!("unattended registry: {}", err.message),
        };
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let tool_state = Arc::new(super::RuntimeToolState::new(
        Arc::clone(&model),
        Arc::clone(&thinking),
    ));
    let workflows = match super::registry_from_plugins(&plugins, 4) {
        Ok(workflows) => workflows,
        Err(err) => panic!("workflows: {err}"),
    };
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log,
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input,
        client: Arc::new(super::ClientBroker::new()),
        trusted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tool_state,
        pending: Vec::new(),
        slots: ModelSlots { model, thinking },
        session: None,
        conversation_id: String::new(),
        max_tool_rounds: 10_000,
        workflows,
        skip_approvals,
        context_windows: super::ContextWindows::new(),
        coordination: crate::config::CoordinationMode::Single,
        agents: None,
        agent: &crate::plugins::coding::HARN,
        client_prompt: String::new(),
        bind_plugin_session: true,
    }));
    (hub, live)
}

async fn wait_kind(rx: &mut broadcast::Receiver<LiveEvent>, kind: &str) -> AgentEventEnvelope {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let event = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(event)) => event,
            Ok(Err(err)) => panic!("live: {err}"),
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
        Err(err) => panic!("frame: {err}"),
    };
    let payload = match payloads.first() {
        Some(payload) => payload.as_slice(),
        None => panic!("empty frame"),
    };
    match decode_message::<AgentEventEnvelope>(payload) {
        Ok(envelope) => envelope,
        Err(err) => panic!("decode: {err}"),
    }
}

fn event_kind(envelope: &AgentEventEnvelope) -> &'static str {
    match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::UserPrompt(_)) => "user",
        Some(v1::agent_event::Event::Delta(_)) => "delta",
        Some(v1::agent_event::Event::Assistant(_)) => "assistant",
        Some(v1::agent_event::Event::Error(_)) => "error",
        Some(v1::agent_event::Event::InputRequest(_)) => "input",
        _ => "other",
    }
}

fn turn_label(envelope: &AgentEventEnvelope) -> Option<String> {
    match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Delta(delta)) => Some(format!("delta:{}", delta.text)),
        Some(v1::agent_event::Event::Reasoning(reasoning)) => {
            Some(format!("reasoning:{}", reasoning.text))
        }
        Some(v1::agent_event::Event::Tool(tool)) => {
            let phase = match v1::ToolPhase::try_from(tool.phase) {
                Ok(v1::ToolPhase::Call) => "call",
                Ok(v1::ToolPhase::Result) => "result",
                Ok(v1::ToolPhase::Blocked) => "blocked",
                _ => "other",
            };
            Some(format!("tool:{phase}:{}", tool.name))
        }
        Some(v1::agent_event::Event::InputRequest(request)) => {
            Some(format!("input:{}", request.request_id))
        }
        Some(v1::agent_event::Event::Assistant(reply)) => Some(format!("assistant:{}", reply.text)),
        _ => None,
    }
}

async fn turn_labels(rx: &mut broadcast::Receiver<LiveEvent>) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut labels = Vec::new();
    loop {
        let event = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(event)) => event,
            Ok(Err(err)) => panic!("live: {err}"),
            Err(_) => panic!("timed out waiting for assistant, saw {labels:?}"),
        };
        let envelope = decode_live(&event);
        let Some(label) = turn_label(&envelope) else {
            continue;
        };
        let done = label.starts_with("assistant:");
        labels.push(label);
        if done {
            return labels;
        }
    }
}

fn ack_of(outcome: CommandOutcome) -> harn_protocol::v1::CommandAck {
    match outcome {
        CommandOutcome::Ack(ack) => ack,
        CommandOutcome::BadRequest(reason) => panic!("bad request: {reason}"),
    }
}

#[tokio::test]
async fn chooser_failure_finishes_on_tool_loop() {
    let completer = Arc::new(FailChooser {
        hub: std::sync::Mutex::new(std::sync::Weak::new()),
        lane: Mutex::new(None),
    });
    let (hub, mut live) = hub(completer.clone(), Vec::new()).await;
    if let Ok(mut slot) = completer.hub.lock() {
        *slot = Arc::downgrade(&hub);
    }
    let ack = ack_of(
        hub.handle(submit_command("c1", "explain a lifetime", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(event)) => {
            assert_eq!(event.text, "still running");
        }
        _ => panic!("expected assistant"),
    }
    assert_eq!(*completer.lane.lock().await, Some("tool_loop".to_string()));
}

#[tokio::test]
async fn submit_streams_deltas_and_stores_the_reply() {
    let (completer, calls, system) = script(&["hello ", "world"]);
    let (hub, mut live) = hub(completer, vec![Arc::new(Suffix)]).await;
    let ack = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(ack.accepted);
    assert_eq!(ack.event_seq, 2);
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(event)) => {
            assert_eq!(event.text, "hello world");
            assert_eq!(event.command_id, "c1");
        }
        _ => panic!("expected assistant"),
    }
    let seqs = hub.log.lock().await.stored_seqs();
    assert_eq!(seqs, vec![1, 2, assistant.event_seq]);
    assert!(assistant.event_seq > 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let seen = system.lock().await.clone();
    assert!(seen.starts_with("You are Harn, an agent."));
    assert!(seen.contains("Current time: "));
    assert!(seen.contains("machine clock now"));
    assert!(seen.contains("RULE"), "{seen}");
    assert_eq!(hub.history_len().await, 2);
}

#[tokio::test]
async fn short_thoughts_stay_ahead_of_the_tool() {
    let (hub, mut live) = hub(Arc::new(Steps), vec![Arc::new(PingPlugin)]).await;
    let ack = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(ack.accepted);
    assert_eq!(
        turn_labels(&mut live).await,
        vec![
            "reasoning:Think",
            "delta:I will look",
            "tool:call:ping",
            "tool:result:ping",
            "reasoning:Next",
            "delta:Done",
            "assistant:Done",
        ]
    );
}

#[tokio::test]
async fn second_submit_is_busy_until_the_turn_ends() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completer = Arc::new(Gate {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let first = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(first.accepted);
    entered.notified().await;
    let busy = ack_of(hub.handle(submit_command("c2", "other", "cli")).await);
    assert!(!busy.accepted);
    assert_eq!(busy.error, TURN_IN_PROGRESS);
    assert_eq!(hub.log.lock().await.stored_seqs(), vec![1, 2]);
    release.notify_one();
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(hub.history_len().await, 2);
}

#[tokio::test]
async fn user_input_pauses_and_resumes_the_turn() {
    let input = Arc::new(crate::plugins::user_input::InputBroker::new());
    let (hub, mut live) = hub_with_input(
        Arc::new(AskInput),
        vec![Arc::new(crate::plugins::user_input::UserInput::new(
            Arc::clone(&input),
        ))],
        input,
    )
    .await;
    let first = ack_of(hub.handle(submit_command("c1", "ask", "cli")).await);
    assert!(first.accepted);
    let request = wait_kind(&mut live, "input").await;
    let request_id = match request.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::InputRequest(request)) => request.request_id,
        _ => panic!("expected input request"),
    };
    let busy = ack_of(hub.handle(submit_command("c2", "other", "cli")).await);
    assert!(!busy.accepted);
    assert_eq!(busy.error, TURN_IN_PROGRESS);
    let answer = ack_of(
        hub.handle(answer_text_command("a1", &request_id, "Ada", "tui"))
            .await,
    );
    assert!(answer.accepted);
    let duplicate = ack_of(
        hub.handle(answer_text_command("a1", &request_id, "Ada", "tui"))
            .await,
    );
    assert_eq!(duplicate, answer);
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(reply)) => assert_eq!(reply.text, "Ada"),
        _ => panic!("expected assistant"),
    }
}

#[tokio::test]
async fn unattended_submit_does_not_expose_user_input() {
    let input = Arc::new(crate::plugins::user_input::InputBroker::new());
    let (hub, mut live) = hub_with_input(
        Arc::new(AskInput),
        vec![Arc::new(crate::plugins::user_input::UserInput::new(
            Arc::clone(&input),
        ))],
        input,
    )
    .await;
    let ack = ack_of(
        hub.handle(unattended_submit_command("c1", "ask", "cli"))
            .await,
    );
    assert!(ack.accepted);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(error)) => {
            assert!(error.message.contains("unknown tool"));
        }
        _ => panic!("expected error"),
    }
}

#[tokio::test]
async fn set_model_rejects_a_change_during_a_turn() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completer = Arc::new(Gate {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let first = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(first.accepted);
    entered.notified().await;
    let busy = ack_of(
        hub.handle(set_model_command("m1", "openai:other", "cli"))
            .await,
    );
    assert!(!busy.accepted);
    assert_eq!(busy.error, TURN_IN_PROGRESS);
    assert_eq!(hub.current_model(), crate::config::DEFAULT_MODEL);
    release.notify_one();
    let _ = wait_kind(&mut live, "assistant").await;
    let changed = ack_of(
        hub.handle(set_model_command("m2", "openai:other", "cli"))
            .await,
    );
    assert!(changed.accepted);
    assert_eq!(hub.current_model(), "openai:other");
}

#[tokio::test]
async fn set_model_rejects_a_bad_name() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    let bad = ack_of(
        hub.handle(set_model_command("m1", "has space", "cli"))
            .await,
    );
    assert!(!bad.accepted);
    assert_eq!(bad.error, INVALID_MODEL);
    assert_eq!(hub.current_model(), crate::config::DEFAULT_MODEL);
}

#[tokio::test]
async fn luna_accepts_reasoning_levels_over_responses() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    let high = ack_of(hub.handle(set_thinking_command("t0", "high", "cli")).await);
    assert!(high.accepted, "{}", high.error);
    assert_eq!(hub.current_thinking(), "high");
    let model = ack_of(
        hub.handle(set_model_command("m1", "openai:gpt-5.4", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let back = ack_of(
        hub.handle(set_model_command("m2", "openai:gpt-6-luna", "cli"))
            .await,
    );
    assert!(back.accepted, "{}", back.error);
    assert_eq!(hub.current_model(), "openai:gpt-6-luna");
    assert_eq!(hub.current_thinking(), "high");
}

#[tokio::test]
async fn astra_rejects_none_and_snaps_on_model_switch() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    assert_eq!(hub.current_thinking(), "none");
    let switched = ack_of(
        hub.handle(set_model_command("m1", "openai:gpt-6.3-astra", "cli"))
            .await,
    );
    assert!(switched.accepted, "{}", switched.error);
    assert_eq!(hub.current_model(), "openai:gpt-6.3-astra");
    assert_eq!(hub.current_thinking(), "low");
    let rejected = ack_of(hub.handle(set_thinking_command("t1", "none", "cli")).await);
    assert!(!rejected.accepted);
    assert_eq!(rejected.error, INVALID_THINKING);
    assert_eq!(hub.current_thinking(), "low");
}

#[tokio::test]
async fn set_thinking_changes_the_level_for_the_next_turn() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    assert_eq!(hub.current_thinking(), "none");
    let model = ack_of(
        hub.handle(set_model_command("m0", "openai:gpt-5.4", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let changed = ack_of(hub.handle(set_thinking_command("t1", "HIGH", "cli")).await);
    assert!(changed.accepted);
    assert_eq!(hub.current_thinking(), "high");
    let bad = ack_of(hub.handle(set_thinking_command("t2", "maxed", "cli")).await);
    assert!(!bad.accepted);
    assert_eq!(bad.error, INVALID_THINKING);
    assert_eq!(hub.current_thinking(), "high");
}

#[tokio::test]
async fn summary_uses_no_thinking_and_the_turn_keeps_the_selected_level() {
    let (completer, _, _) = script(&["ok"]);
    let (hub, mut live) = hub(Arc::clone(&completer) as Arc<dyn Completer>, Vec::new()).await;
    let model = ack_of(
        hub.handle(set_model_command("m-think", "openai:gpt-5.4", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let mut windows = std::collections::HashMap::new();
    windows.insert(hub.current_model(), 20_000);
    hub.context_windows.replace(windows);
    let changed = ack_of(
        hub.handle(set_thinking_command("t-think", "high", "cli"))
            .await,
    );
    assert!(changed.accepted);
    let first = ack_of(
        hub.handle(submit_command("s1", &"y".repeat(12_000), "cli"))
            .await,
    );
    assert!(first.accepted, "{}", first.error);
    let _ = wait_kind(&mut live, "assistant").await;
    let second = ack_of(
        hub.handle(submit_command("s2", &"x".repeat(4_000), "cli"))
            .await,
    );
    assert!(second.accepted, "{}", second.error);
    let _ = wait_kind(&mut live, "assistant").await;
    let levels = completer.thinking.lock().await.clone();
    assert!(
        levels.iter().any(|level| level == "none"),
        "summary thinking: {levels:?}"
    );
    assert_eq!(levels.last().map(String::as_str), Some("high"));
}

#[tokio::test]
async fn summary_snaps_to_low_on_astra() {
    let (completer, _, _) = script(&["ok"]);
    let (hub, mut live) = hub(Arc::clone(&completer) as Arc<dyn Completer>, Vec::new()).await;
    let model = ack_of(
        hub.handle(set_model_command("m-astra", "openai:gpt-6.3-astra", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let mut windows = std::collections::HashMap::new();
    windows.insert(hub.current_model(), 20_000);
    hub.context_windows.replace(windows);
    let changed = ack_of(
        hub.handle(set_thinking_command("t-astra", "high", "cli"))
            .await,
    );
    assert!(changed.accepted, "{}", changed.error);
    let first = ack_of(
        hub.handle(submit_command("s1", &"y".repeat(12_000), "cli"))
            .await,
    );
    assert!(first.accepted, "{}", first.error);
    let _ = wait_kind(&mut live, "assistant").await;
    let second = ack_of(
        hub.handle(submit_command("s2", &"x".repeat(4_000), "cli"))
            .await,
    );
    assert!(second.accepted, "{}", second.error);
    let _ = wait_kind(&mut live, "assistant").await;
    let levels = completer.thinking.lock().await.clone();
    assert!(
        !levels.iter().any(|level| level == "none"),
        "astra summary must not send none: {levels:?}"
    );
    assert!(
        levels.iter().any(|level| level == "low"),
        "astra summary must snap to low: {levels:?}"
    );
    assert_eq!(levels.last().map(String::as_str), Some("high"));
}

#[tokio::test]
async fn cancel_stores_an_error_and_skips_history() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completer = Arc::new(Gate {
        entered: Arc::clone(&entered),
        release,
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    entered.notified().await;
    let ack = ack_of(hub.handle(cancel_command("stop", "cli")).await);
    assert!(ack.accepted);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, TURN_CANCELLED);
        }
        _ => panic!("expected error"),
    }
    assert_eq!(hub.history_len().await, 1);
}

#[tokio::test]
async fn turns_stay_on_the_active_path() {
    let (completer, _, _) = script(&["a"]);
    let (hub, mut live) = hub(completer, Vec::new()).await;
    for idx in 0..9 {
        let id = format!("c{idx}");
        let _ = ack_of(hub.handle(submit_command(&id, "p", "cli")).await);
        let _ = wait_kind(&mut live, "assistant").await;
    }
    assert_eq!(hub.history_len().await, 18);
}

#[tokio::test]
async fn plugin_error_skips_the_model() {
    let (completer, calls, _) = script(&["a"]);
    let (hub, mut live) = hub(completer, vec![Arc::new(FailPlugin)]).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, "plugin failed");
        }
        _ => panic!("expected error"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(hub.history_len().await, 1);
}

#[tokio::test]
async fn long_chunk_is_split_and_not_stored() {
    let chunk = "abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    assert_eq!(chunk.chars().count(), 40);
    let (completer, _, _) = script(&[chunk]);
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    let first = wait_kind(&mut live, "delta").await;
    match first.event.as_ref().and_then(|event| event.event.as_ref()) {
        Some(v1::agent_event::Event::Delta(event)) => {
            assert_eq!(event.text.chars().count(), 32)
        }
        _ => panic!("expected delta"),
    }
    let assistant = wait_kind(&mut live, "assistant").await;
    let seqs = hub.log.lock().await.stored_seqs();
    assert_eq!(seqs, vec![1, 2, assistant.event_seq]);
}

#[tokio::test]
async fn short_delta_flushes_while_the_model_pauses() {
    let (hub, mut live) = hub(Arc::new(PauseAfterText), Vec::new()).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    let started = tokio::time::Instant::now();
    let first = wait_kind(&mut live, "delta").await;
    let elapsed = started.elapsed();
    match first.event.as_ref().and_then(|event| event.event.as_ref()) {
        Some(v1::agent_event::Event::Delta(event)) => assert_eq!(event.text, "hi"),
        _ => panic!("expected delta"),
    }
    assert!(
        elapsed < std::time::Duration::from_millis(DELTA_IDLE_MS.saturating_mul(4)),
        "delta waited for the model pause: {elapsed:?}"
    );
    let _ = wait_kind(&mut live, "assistant").await;
}

struct Probe {
    calls: Arc<AtomicUsize>,
    last_tool_count: Arc<AtomicUsize>,
    last_rounds: Arc<AtomicUsize>,
    reply: String,
}

impl Completer for Probe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let calls = Arc::clone(&self.calls);
        let last_tool_count = Arc::clone(&self.last_tool_count);
        let last_rounds = Arc::clone(&self.last_rounds);
        let reply = self.reply.clone();
        let tools = request.tools;
        let rounds = request.max_tool_rounds;
        let lane = Arc::clone(&request.lane);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            last_tool_count.store(tools.list_specs().await.len(), Ordering::SeqCst);
            last_rounds.store(rounds as usize, Ordering::SeqCst);
            lane.push(StreamPiece::Text(reply.clone()));
            Ok(ModelReply {
                text: reply,
                usage: None,
            })
        })
    }
}

struct ChooserProbe {
    inner: Probe,
    chooser_reply: String,
}

impl Completer for ChooserProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            let reply = self.chooser_reply.clone();
            Box::pin(async move {
                Ok(ModelReply {
                    text: reply,
                    usage: None,
                })
            })
        } else {
            self.inner.complete(request)
        }
    }
}

struct LookupWorkflowPlugin;

impl TurnPlugin for LookupWorkflowPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("lookup")
    }

    fn workflows(&self) -> Vec<super::WorkflowSpec> {
        vec![super::WorkflowSpec {
            id: "files".to_string(),
            description: "Look up files with read tools.".to_string(),
            lane: "tool_loop".to_string(),
            tools: vec!["ping".to_string()],
            task_type: super::TaskType::Lookup,
            verifier_id: "unchecked".to_string(),
            criteria: "the file was found".to_string(),
            prompt: "Prefer the read tools.".to_string(),
            max_rounds: 2,
            outline: Vec::new(),
        }]
    }
}

struct MigrateWorkflowPlugin;

impl TurnPlugin for MigrateWorkflowPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("demo")
    }

    fn workflows(&self) -> Vec<super::WorkflowSpec> {
        vec![super::WorkflowSpec {
            id: "migrate".to_string(),
            description: "Multi-step migration.".to_string(),
            lane: "plan_execute".to_string(),
            tools: Vec::new(),
            task_type: super::TaskType::Config,
            verifier_id: "unchecked".to_string(),
            criteria: "config matches intent".to_string(),
            prompt: String::new(),
            max_rounds: 1,
            outline: vec![
                "read current config".to_string(),
                "write new config".to_string(),
                "validate config".to_string(),
            ],
        }]
    }
}

#[test]
fn omitted_chooser_lane_uses_the_workflow_lane() {
    let registry = super::WorkflowRegistry::with_chat(4);
    let drivers = super::catalog();
    let decision = super::triage(
        &registry,
        Some(&super::ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: None,
        }),
        &[],
        &drivers,
    );
    assert_eq!(decision.state.lane, "tool_loop");
    assert_eq!(decision.state.workflow_id, "chat");
}

struct NamedTool {
    name: &'static str,
}

#[async_trait::async_trait]
impl superglue::tools::Tool for NamedTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.name, serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::json!({"ok": true}))
    }
}

struct WorkspaceToolsPlugin;

impl TurnPlugin for WorkspaceToolsPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("workspace-tools")
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![
            Arc::new(NamedTool { name: "read" }),
            Arc::new(NamedTool { name: "ls" }),
            Arc::new(NamedTool { name: "write" }),
            Arc::new(NamedTool { name: "web_search" }),
            Arc::new(NamedTool {
                name: "agentic_crawl",
            }),
        ]
    }
}

struct AgentsToolPlugin;

impl TurnPlugin for AgentsToolPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("agents-fixture")
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![Arc::new(NamedTool { name: "agents" })]
    }
}

struct ToolNameProbe {
    calls: Arc<AtomicUsize>,
    last_names: Arc<Mutex<Vec<String>>>,
    last_prompt: Arc<Mutex<String>>,
    chooser_reply: &'static str,
    reply: String,
}

impl Completer for ToolNameProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            let reply = self.chooser_reply.to_string();
            return Box::pin(async {
                Ok(ModelReply {
                    text: reply,
                    usage: None,
                })
            });
        }
        let calls = Arc::clone(&self.calls);
        let last_names = Arc::clone(&self.last_names);
        let last_prompt = Arc::clone(&self.last_prompt);
        let reply = self.reply.clone();
        let tools = request.tools;
        let prompt = request.prompt.joined();
        let lane = Arc::clone(&request.lane);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut names: Vec<String> = tools
                .list_specs()
                .await
                .into_iter()
                .map(|spec| spec.name)
                .collect();
            names.sort();
            *last_names.lock().await = names;
            *last_prompt.lock().await = prompt;
            lane.push(StreamPiece::Text(reply.clone()));
            Ok(ModelReply {
                text: reply,
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn answer_lane_uses_empty_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_tool_count = Arc::new(AtomicUsize::new(99));
    let last_rounds = Arc::new(AtomicUsize::new(99));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::clone(&last_tool_count),
            last_rounds: Arc::clone(&last_rounds),
            reply: "ownership is exclusive access".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"chat","lane":"answer"}"#.to_string(),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is a mutex", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_tool_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn tool_loop_keeps_the_conversation_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::new(Mutex::new(String::new())),
        chooser_reply: r#"{"workflow_id":"chat","lane":"tool_loop"}"#,
        reply: "harn is a coding agent".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(WorkspaceToolsPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is this project", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec![
            "agentic_crawl".to_string(),
            "ls".to_string(),
            "read".to_string(),
            "web_search".to_string(),
            "write".to_string(),
        ]
    );
}

struct LaneProbe {
    calls: Arc<AtomicUsize>,
    last_names: Arc<Mutex<Vec<String>>>,
    last_prompt: Arc<Mutex<String>>,
    chooser_reply: String,
    reply: String,
}

impl Completer for LaneProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            let reply = self.chooser_reply.clone();
            return Box::pin(async move {
                Ok(ModelReply {
                    text: reply,
                    usage: None,
                })
            });
        }
        let calls = Arc::clone(&self.calls);
        let last_names = Arc::clone(&self.last_names);
        let last_prompt = Arc::clone(&self.last_prompt);
        let reply = self.reply.clone();
        let tools = request.tools;
        let prompt = request.prompt.joined();
        let lane = Arc::clone(&request.lane);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut names: Vec<String> = tools
                .list_specs()
                .await
                .into_iter()
                .map(|spec| spec.name)
                .collect();
            names.sort();
            *last_names.lock().await = names;
            *last_prompt.lock().await = prompt;
            lane.push(StreamPiece::Text(reply.clone()));
            Ok(ModelReply {
                text: reply,
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn read_lane_keeps_read_only_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(LaneProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"read"}"#.to_string(),
        reply: "README.md describes the project.".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(WorkspaceToolsPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is this project", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec!["ls".to_string(), "read".to_string()]
    );
    assert!(
        last_prompt
            .lock()
            .await
            .contains("Inspect the workspace with read-only tools.")
    );
}

#[tokio::test]
async fn code_lane_without_shell_skips_the_test_instruction() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(LaneProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"code"}"#.to_string(),
        reply: "updated the parser".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(WorkspaceToolsPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "fix the parser", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec![
            "agentic_crawl".to_string(),
            "ls".to_string(),
            "read".to_string(),
            "web_search".to_string(),
            "write".to_string(),
        ]
    );
    let prompt = last_prompt.lock().await;
    assert!(prompt.contains("The shell tool is not on this turn."));
    assert!(prompt.contains("Say that tests were not run"));
    assert!(!prompt.contains("Run this project's tests before you say the work is done."));
}

#[tokio::test]
async fn research_lane_keeps_read_and_lookup_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"research"}"#,
        reply: "cited the sources".to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(WorkspaceToolsPlugin), Arc::new(AgentsToolPlugin)],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "compare the two designs", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec![
            "agentic_crawl".to_string(),
            "ls".to_string(),
            "read".to_string(),
            "web_search".to_string(),
        ]
    );
    assert!(
        !last_names.lock().await.iter().any(|name| name == "agents"),
        "research lane must not expose agents"
    );
    let prompt = last_prompt.lock().await.clone();
    assert!(prompt.contains("Cite each file path and URL"), "{prompt}");
    assert!(
        prompt.contains("call `web_search` on this turn"),
        "{prompt}"
    );
    assert!(
        prompt.contains("`agentic_crawl` opens the headed browser"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Do not spawn agents for that search"),
        "{prompt}"
    );
}

#[tokio::test]
async fn tool_loop_caps_rounds_and_keeps_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_tool_count = Arc::new(AtomicUsize::new(0));
    let last_rounds = Arc::new(AtomicUsize::new(0));
    let completer = Arc::new(Probe {
        calls: Arc::clone(&calls),
        last_tool_count: Arc::clone(&last_tool_count),
        last_rounds: Arc::clone(&last_rounds),
        reply: "looked".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(PingPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "look at the file README", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(last_tool_count.load(Ordering::SeqCst) >= 1);
    assert_eq!(last_rounds.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn unattended_tool_loop_still_runs() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_rounds = Arc::new(AtomicUsize::new(0));
    let completer = Arc::new(Probe {
        calls: Arc::clone(&calls),
        last_tool_count: Arc::new(AtomicUsize::new(0)),
        last_rounds: Arc::clone(&last_rounds),
        reply: "done".to_string(),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(
        hub.handle(unattended_submit_command(
            "c1",
            "run the build command",
            "cli",
        ))
        .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_rounds.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn unknown_chooser_id_falls_back_to_chat() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_tool_count = Arc::new(AtomicUsize::new(99));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::clone(&last_tool_count),
            last_rounds: Arc::new(AtomicUsize::new(0)),
            reply: "fallback".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"missing/thing","lane":"answer"}"#.to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(LookupWorkflowPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is a trait object", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_tool_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn plugin_workflow_is_selected_by_chooser() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_rounds = Arc::new(AtomicUsize::new(99));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::new(AtomicUsize::new(0)),
            last_rounds: Arc::clone(&last_rounds),
            reply: "found".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"lookup/files","lane":"tool_loop"}"#.to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(LookupWorkflowPlugin), Arc::new(PingPlugin)],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "find the config file", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_rounds.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn plan_execute_runs_outline_steps_with_skip_approvals() {
    let calls = Arc::new(AtomicUsize::new(0));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::new(AtomicUsize::new(0)),
            last_rounds: Arc::new(AtomicUsize::new(0)),
            reply: "step done".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"demo/migrate","lane":"plan_execute"}"#.to_string(),
    });
    let (hub, mut live) = hub_with_options(
        completer,
        vec![Arc::new(MigrateWorkflowPlugin)],
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        true,
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command(
            "c1",
            "migrate the config then deploy the service",
            "cli",
        ))
        .await,
    );
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(reply)) => {
            assert!(reply.text.contains("step done"), "{}", reply.text);
            assert!(reply.text.contains("Plan summary:"), "{}", reply.text);
        }
        _ => panic!("expected assistant"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn answer_lane_keeps_only_the_plan_tool() {
    let path = std::env::temp_dir().join(format!(
        "harn-answer-plan-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"answer"}"#,
        reply: "a mutex gives exclusive access".to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(crate::plugins::plan::Plans::new(path))],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is a mutex", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(*last_names.lock().await, vec!["plan".to_string()]);
    let prompt = last_prompt.lock().await.clone();
    assert!(prompt.contains("The only tool is `plan`"), "{prompt}");
}

#[tokio::test]
async fn answer_lane_keeps_plan_and_skill_tools() {
    let path = std::env::temp_dir().join(format!(
        "harn-answer-skill-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"answer"}"#,
        reply: "done".to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![
            Arc::new(crate::plugins::plan::Plans::new(path)),
            Arc::new(crate::plugins::skills::Skills::new()),
        ],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "create a pirate-story skill", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let mut names = last_names.lock().await.clone();
    names.sort();
    assert_eq!(names, vec!["plan".to_string(), "skill".to_string()]);
    let prompt = last_prompt.lock().await.clone();
    assert!(
        prompt.contains("The tools are `plan` and `skill`"),
        "{prompt}"
    );
}

#[tokio::test]
async fn invented_plan_id_is_marked_unsaved() {
    let path = std::env::temp_dir().join(format!(
        "harn-invented-plan-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::new(AtomicUsize::new(0)),
            last_tool_count: Arc::new(AtomicUsize::new(0)),
            last_rounds: Arc::new(AtomicUsize::new(0)),
            reply: "Created plan `K3M9P2QX`.".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(crate::plugins::plan::Plans::new(path))],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "create a plan", "cli"))
            .await,
    );
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(reply)) => {
            assert!(reply.text.contains("K3M9P2QX"), "{}", reply.text);
            assert!(
                reply.text.contains("not in the plan registry"),
                "{}",
                reply.text
            );
        }
        _ => panic!("expected assistant"),
    }
}
