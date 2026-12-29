use super::*;

pub(super) async fn start_eval_charlotte(
    plugins: &mut Vec<Arc<dyn TurnPlugin>>,
    include: bool,
    tool_state: &Arc<RuntimeToolState>,
) -> Option<Arc<dyn TurnPlugin>> {
    if !include {
        return None;
    }
    #[cfg(not(feature = "charlotte"))]
    {
        let _ = (plugins, tool_state);
        None
    }
    #[cfg(feature = "charlotte")]
    {
        plugins.retain(|plugin| plugin.id() != crate::plugins::fetch::ID);
        Some(started_charlotte(plugins, Arc::clone(tool_state)).await)
    }
}

#[cfg(feature = "charlotte")]
pub(super) async fn started_charlotte(
    plugins: &mut Vec<Arc<dyn TurnPlugin>>,
    tool_state: Arc<RuntimeToolState>,
) -> Arc<dyn TurnPlugin> {
    use crate::turns::{PluginRegistry, PluginSettings, RuntimePluginContext};

    let metadata = Arc::new(crate::plugins::charlotte::Charlotte::metadata());
    let mut registry = PluginRegistry::new();
    registry
        .register(Arc::clone(&metadata) as Arc<dyn TurnPlugin>)
        .unwrap_or_else(|error| panic!("charlotte metadata: {error:?}"));
    let resolved = registry
        .resolve_settings(&PluginSettings::new())
        .unwrap_or_else(|error| panic!("charlotte settings: {error:?}"));
    let settings = resolved
        .get(crate::plugins::charlotte::ID)
        .unwrap_or_else(|| panic!("charlotte settings"));
    let started = crate::plugins::charlotte::Charlotte::start(settings)
        .await
        .unwrap_or_else(|reason| panic!("charlotte: {reason}"));
    let owner = Arc::new(started);
    let runtime = match owner
        .start_runtime(&RuntimePluginContext {
            parent_id: PARENT.to_string(),
            primary_conversation: true,
            tool_state,
            client: Arc::new(crate::turns::ClientSession::inactive(Arc::new(
                crate::turns::ClientBroker::new(),
            ))),
            workspace: PathBuf::from("."),
            host_bins: harn_sandbox::HostBins::none(),
            shell_host: false,
            input: Arc::new(InputBroker::new()),
            owns_session: false,
        })
        .await
    {
        Ok(crate::turns::StartedRuntime::Replace(runtime)) => runtime,
        Ok(crate::turns::StartedRuntime::Keep | crate::turns::StartedRuntime::Skip) => {
            panic!("charlotte runtime")
        }
        Err(error) => panic!("charlotte: {}", error.message),
    };
    plugins.push(runtime);
    owner
}

pub(super) async fn registry(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
    policy: &ApprovalPolicy,
    input: &Arc<InputBroker>,
    shell: bool,
    unattended: bool,
) -> superglue::tools::ToolRegistry {
    let excluded: &[&str] = match (shell, unattended) {
        (true, false) => &[],
        (true, true) => &["ask_user"],
        (false, false) => &["shell"],
        (false, true) => &["shell", "ask_user"],
    };
    let gate = Arc::new(policy.gate(Arc::clone(input), !unattended));
    match registry_from_selected(plugins, bus, gate, ToolSelection::AllExcept(excluded)).await {
        Ok(tools) => tools,
        Err(error) => panic!("registry: {}", error.message),
    }
}

pub(in super::super) fn decode_live(event: &LiveEvent) -> AgentEventEnvelope {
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

pub(in super::super) fn event_kind(envelope: &AgentEventEnvelope) -> &'static str {
    match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Assistant(_)) => "assistant",
        Some(v1::agent_event::Event::Error(_)) => "error",
        Some(v1::agent_event::Event::InputRequest(_)) => "input",
        _ => "other",
    }
}

pub(in super::super) fn approval_answer(
    command_id: &str,
    request_id: &str,
    allow: bool,
) -> v1::UiCommand {
    let decision = if allow {
        v1::ApprovalDecision::Allow as i32
    } else {
        v1::ApprovalDecision::Deny as i32
    };
    v1::UiCommand {
        command_id: command_id.to_string(),
        source: "eval".to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Approval(v1::ApprovalAnswer {
                decision,
                scope: v1::ApprovalScope::Once as i32,
            })),
            agent_id: String::new(),
        })),
    }
}

pub(in super::super) fn steer_command(command_id: &str, text: &str) -> v1::UiCommand {
    v1::UiCommand {
        command_id: command_id.to_string(),
        source: "eval".to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::SteerPrompt(v1::SteerPrompt {
            text: text.to_string(),
            images: Vec::new(),
        })),
    }
}
