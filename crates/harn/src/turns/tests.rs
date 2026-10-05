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

use super::limits::{INVALID_MODEL, INVALID_THINKING, TURN_CANCELLED, TURN_IN_PROGRESS};
use super::plugin::{Hook, TurnError};
use super::*;
use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::server::log::{CommandOutcome, EventLog, LiveEvent};

struct Script {
    chunks: Vec<String>,
    calls: Arc<AtomicUsize>,
    system: Arc<Mutex<String>>,
}

impl Completer for Script {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        let CompletionRequest { prompt, lane, .. } = request;
        let chunks = self.chunks.clone();
        let calls = Arc::clone(&self.calls);
        let system = Arc::clone(&self.system);
        let system_prompt = prompt.joined();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            {
                let mut slot = system.lock().await;
                *slot = system_prompt;
            }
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

struct Gate {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Completer for Gate {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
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
    fn id(&self) -> &'static str {
        "ping"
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
    fn id(&self) -> &'static str {
        "suffix"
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
    fn id(&self) -> &'static str {
        "fail"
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
    });
    (completer, calls, system)
}

async fn hub(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    hub_with_input(
        completer,
        plugins,
        Arc::new(crate::plugins::user_input::InputBroker::new()),
    )
    .await
}

async fn hub_with_input(
    completer: Arc<dyn Completer>,
    mut plugins: Vec<Arc<dyn TurnPlugin>>,
    input: Arc<crate::plugins::user_input::InputBroker>,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    plugins.push(Arc::new(crate::plugins::sessions::Sessions::memory("test")));
    let mut log = EventLog::new();
    match log.record_ready("srv", "0.1.0") {
        Ok(_) => {}
        Err(()) => panic!("ready"),
    }
    let log = Arc::new(Mutex::new(log));
    let live = log.lock().await.subscribe(0).live;
    let bus = Arc::new(super::ToolBus::new(Arc::clone(&log)));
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
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log,
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input,
        tool_state,
        pending: Vec::new(),
        slots: ModelSlots { model, thinking },
        session: None,
        max_tool_rounds: 10_000,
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
    assert!(seen.starts_with("You are Harn, a general-purpose agent."));
    assert!(seen.contains("Current date and time: "));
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
async fn set_thinking_changes_the_level_for_the_next_turn() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    assert_eq!(hub.current_thinking(), "none");
    let changed = ack_of(hub.handle(set_thinking_command("t1", "HIGH", "cli")).await);
    assert!(changed.accepted);
    assert_eq!(hub.current_thinking(), "high");
    let bad = ack_of(hub.handle(set_thinking_command("t2", "maxed", "cli")).await);
    assert!(!bad.accepted);
    assert_eq!(bad.error, INVALID_THINKING);
    assert_eq!(hub.current_thinking(), "high");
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
