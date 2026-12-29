use super::*;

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

pub(super) fn script(chunks: &[&str]) -> (Arc<Script>, Arc<AtomicUsize>, Arc<Mutex<String>>) {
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

pub(super) async fn hub(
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

pub(super) async fn hub_with_input(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    input: Arc<crate::plugins::user_input::InputBroker>,
) -> (Arc<TurnHub>, broadcast::Receiver<LiveEvent>) {
    hub_with_options(completer, plugins, input, false).await
}

pub(super) async fn hub_with_options(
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
    let bus = Arc::new(super::super::ToolBus::new(Arc::clone(&log), String::new()));
    let tools = match super::super::registry_from(&plugins, Arc::clone(&bus)).await {
        Ok(tools) => tools,
        Err(err) => panic!("registry: {}", err.message),
    };
    let unattended_tools = match super::super::registry_from_excluding(
        &plugins,
        Arc::clone(&bus),
        &["ask_user"],
    )
    .await
    {
        Ok(tools) => tools,
        Err(err) => panic!("unattended registry: {}", err.message),
    };
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let tool_state = Arc::new(super::super::RuntimeToolState::new(
        Arc::clone(&model),
        Arc::clone(&thinking),
    ));
    let workflows = match super::super::registry_from_plugins(&plugins, 4) {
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
        client: Arc::new(super::super::ClientBroker::new()),
        trusted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tool_state,
        pending: Vec::new(),
        slots: ModelSlots { model, thinking },
        session: None,
        conversation_id: String::new(),
        max_tool_rounds: 10_000,
        workflows,
        skip_approvals,
        context_windows: super::super::ContextWindows::new(),
        coordination: crate::config::CoordinationMode::Single,
        agents: None,
        agent: &crate::plugins::coding::HARN,
        client_prompt: String::new(),
        bind_plugin_session: true,
    }));
    (hub, live)
}

pub(super) async fn wait_kind(
    rx: &mut broadcast::Receiver<LiveEvent>,
    kind: &str,
) -> AgentEventEnvelope {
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

pub(super) fn decode_live(event: &LiveEvent) -> AgentEventEnvelope {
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

pub(super) fn event_kind(envelope: &AgentEventEnvelope) -> &'static str {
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

pub(super) fn turn_label(envelope: &AgentEventEnvelope) -> Option<String> {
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

pub(super) async fn turn_labels(rx: &mut broadcast::Receiver<LiveEvent>) -> Vec<String> {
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

pub(super) fn ack_of(outcome: CommandOutcome) -> harn_protocol::v1::CommandAck {
    match outcome {
        CommandOutcome::Ack(ack) => ack,
        CommandOutcome::BadRequest(reason) => panic!("bad request: {reason}"),
    }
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
