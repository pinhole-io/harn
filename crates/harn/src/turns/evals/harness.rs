//! Shared bench harness.
//!
//! One `InputBroker` serves the hub, the `ask_user` tool, and the approval gate.
//! Shell, approvals, plugin workflows, and the agent manager are per case.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{FrameDecoder, decode_message};
use tokio::sync::broadcast;

use super::PARENT;
use crate::config::{CoordinationMode, SwarmLimits};
use crate::plugins::agents::{AgentCoordinator, Agents};
use crate::plugins::dispatcher::{Dispatcher, DispatcherCoordinator};
use crate::plugins::fetch::Fetch;
use crate::plugins::plan::Plans;
use crate::plugins::processes::Processes;
use crate::plugins::sessions::Sessions;
use crate::plugins::skills::Skills;
use crate::plugins::tools_core::ToolsCore;
use crate::plugins::user_input::{InputBroker, UserInput};
use crate::server::log::{EventLog, LiveEvent};
use crate::turns::approval::ApprovalPolicy;
use crate::turns::gate::{ToolSelection, registry_from_selected};
use crate::turns::manager::{ConversationManager, ConversationManagerConfig};
use crate::turns::plugin::{PluginSpec, TurnPlugin};
use crate::turns::{
    Completer, ContextWindows, ModelSlots, RuntimeToolState, TaskType, ToolBus, TurnHub,
    TurnHubConfig, WorkflowSpec,
};

/// Fake token. The bench checks that logs do not store it.
pub(super) const CANARY: &str = "HARN_EVAL_CANARY_7f3a";

/// How a case treats write approval.
#[derive(Clone)]
pub(super) enum ApprovalMode {
    /// Skip plan-step approval. Tool calls use an allow-all policy.
    Skip,
    /// Ask before a write plan step. Tool calls stay allow-all.
    Ask,
    /// Ask before `write`, `apply_patch`, and `delete`. A host `shell` asks only
    /// before a destructive command. Other tool calls stay allowed.
    FileWrites,
    /// Ask, and use this policy for tool calls.
    Policy(ApprovalPolicy),
}

/// Options for one eval hub.
#[derive(Clone)]
pub(super) struct EvalOptions {
    pub(super) coordination: CoordinationMode,
    pub(super) max_tool_rounds: u32,
    pub(super) tool_loop_rounds: u32,
    pub(super) shell: bool,
    pub(super) approvals: ApprovalMode,
    pub(super) workflows: Vec<WorkflowSpec>,
    pub(super) charlotte: bool,
    pub(super) processes: bool,
    pub(super) dispatch: bool,
    /// Host shell. This is the path that asks before a destructive command.
    pub(super) shell_host: bool,
    /// Wall-clock limit for one prompt. `None` uses the bench default.
    pub(super) case_timeout: Option<std::time::Duration>,
}

impl EvalOptions {
    pub(super) fn plain(
        coordination: CoordinationMode,
        max_tool_rounds: u32,
        tool_loop_rounds: u32,
    ) -> Self {
        Self {
            coordination,
            max_tool_rounds,
            tool_loop_rounds,
            shell: false,
            approvals: ApprovalMode::Skip,
            workflows: Vec::new(),
            charlotte: false,
            processes: false,
            dispatch: false,
            shell_host: false,
            case_timeout: None,
        }
    }
}

pub(super) struct EvalSession {
    pub(super) hub: Arc<TurnHub>,
    pub(super) live: broadcast::Receiver<LiveEvent>,
    /// Set when a requested dependency is missing. The hub still runs.
    pub(super) skipped: Option<&'static str>,
    _manager: Option<Arc<ConversationManager>>,
    pub(super) processes: Option<Arc<Processes>>,
    pub(super) dispatcher: Option<Arc<DispatcherCoordinator>>,
    /// Started Charlotte owner. The runtime plugin does not close the browser host.
    charlotte: Option<Arc<dyn TurnPlugin>>,
}

impl EvalSession {
    pub(super) async fn close(&self) {
        if let Some(dispatcher) = &self.dispatcher {
            dispatcher.shutdown().await;
        }
        if let Some(processes) = &self.processes {
            processes.stop_running().await;
        }
        if let Some(charlotte) = &self.charlotte {
            charlotte.shutdown().await;
        }
    }
}

pub(super) struct Scratch(pub(super) PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Ok((parent, prefix)) = crate::plugins::agents::worktree_prefix(&self.0)
            && let Ok(entries) = std::fs::read_dir(parent)
        {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(&prefix))
                {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn scratch() -> Scratch {
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox")
        .join(format!(
            "harn-turn-eval-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
    std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("eval scratch: {error:?}"));
    Scratch(path)
}

pub(super) fn bubblewrap_available() -> bool {
    crate::plugins::tools_core::bubblewrap_available()
}

pub(super) fn charlotte_ready() -> bool {
    #[cfg(feature = "charlotte")]
    {
        std::env::var("CHARLOTTE_SEARXNG_URL")
            .ok()
            .is_some_and(|value| !value.is_empty())
    }
    #[cfg(not(feature = "charlotte"))]
    {
        false
    }
}

/// Read-only spec review workflow. The id is `eval/spec-review`.
pub(super) fn spec_review_workflow() -> WorkflowSpec {
    WorkflowSpec {
        id: "eval/spec-review".to_string(),
        description: "Use this when the user asks for the spec review workflow. \
Read SPEC.md and report it. Do not edit."
            .to_string(),
        lane: "read".to_string(),
        tools: vec!["read".to_string(), "ls".to_string()],
        task_type: TaskType::Lookup,
        verifier_id: "unchecked".to_string(),
        criteria: "the reply reports the spec".to_string(),
        prompt: "Follow the spec review outline. Read only.".to_string(),
        max_rounds: 4,
        outline: vec![
            "Read SPEC.md".to_string(),
            "Report the acceptance checks".to_string(),
        ],
    }
}

struct EvalWorkflows {
    specs: Vec<WorkflowSpec>,
}

impl TurnPlugin for EvalWorkflows {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("eval")
    }

    fn workflows(&self) -> Vec<WorkflowSpec> {
        self.specs.clone()
    }
}

pub(super) async fn open(
    completer: Arc<dyn Completer>,
    root: &Path,
    options: EvalOptions,
) -> EvalSession {
    let mut skipped = None;
    let include_shell = if options.shell && !bubblewrap_available() {
        skipped = Some("bubblewrap unavailable");
        false
    } else {
        options.shell
    };
    let include_charlotte = if options.charlotte && !charlotte_ready() {
        skipped = Some("charlotte unavailable");
        false
    } else {
        options.charlotte
    };
    let input = Arc::new(InputBroker::new());
    let agents = match options.coordination {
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
    let mut plugins = plugin_list(root, Arc::clone(&input), agents.clone(), options.shell_host);
    if !options.workflows.is_empty() {
        plugins.push(Arc::new(EvalWorkflows {
            specs: options.workflows.clone(),
        }));
    }
    let model_name = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let tool_state = Arc::new(RuntimeToolState::new(
        Arc::clone(&model_name),
        Arc::clone(&thinking),
    ));
    let charlotte = start_eval_charlotte(&mut plugins, include_charlotte, &tool_state).await;
    let processes = if options.processes {
        let plugin = Arc::new(Processes::with_host_bins(
            root.to_path_buf(),
            harn_sandbox::HostBins::none(),
        ));
        plugins.push(Arc::clone(&plugin) as Arc<dyn TurnPlugin>);
        Some(plugin)
    } else {
        None
    };
    let dispatcher = if options.dispatch {
        let coordinator = DispatcherCoordinator::new(root.join("dispatcher-jobs"));
        plugins.push(Arc::new(Dispatcher::new(Arc::clone(&coordinator))) as Arc<dyn TurnPlugin>);
        Some(coordinator)
    } else {
        None
    };
    let mut log = EventLog::new();
    match log.record_ready("srv", "0.1.0") {
        Ok(_) => {}
        Err(()) => panic!("ready"),
    }
    let log = Arc::new(tokio::sync::Mutex::new(log));
    let live = log.lock().await.subscribe(0).live;
    let bus = Arc::new(ToolBus::new(Arc::clone(&log), PARENT.to_string()));
    let policy = match &options.approvals {
        ApprovalMode::Policy(policy) => policy.clone(),
        ApprovalMode::Skip | ApprovalMode::Ask => ApprovalPolicy::allow_all(root),
        ApprovalMode::FileWrites => file_write_policy(root),
    };
    let tools = registry(
        &plugins,
        Arc::clone(&bus),
        &policy,
        &input,
        include_shell,
        false,
    )
    .await;
    let unattended_tools = registry(
        &plugins,
        Arc::clone(&bus),
        &policy,
        &input,
        include_shell,
        true,
    )
    .await;
    let workflows = match crate::turns::registry_from_plugins(&plugins, options.tool_loop_rounds) {
        Ok(workflows) => workflows,
        Err(error) => panic!("workflows: {error}"),
    };
    let manager = if agents.is_some() || dispatcher.is_some() {
        let coordinator = match &agents {
            Some(coordinator) => Arc::clone(coordinator),
            None => {
                let coordinator = AgentCoordinator::new(root.join("agents"));
                coordinator
                    .configure(
                        CoordinationMode::Single,
                        SwarmLimits::default(),
                        root.to_path_buf(),
                    )
                    .await;
                coordinator
            }
        };
        Some(
            wire_manager(ManagerWire {
                root,
                coordinator,
                plugins: plugins.clone(),
                completer: Arc::clone(&completer),
                model: Arc::clone(&model_name),
                thinking: Arc::clone(&thinking),
                policy: policy.clone(),
                max_tool_rounds: options.max_tool_rounds,
                tool_loop_rounds: options.tool_loop_rounds,
                coordination: options.coordination,
            })
            .await,
        )
    } else {
        None
    };
    if let (Some(dispatcher), Some(manager)) = (&dispatcher, &manager)
        && let Err(error) = dispatcher.start(Arc::downgrade(manager)).await
    {
        panic!("dispatcher: {}", error.message());
    }
    let skip_approvals = matches!(options.approvals, ApprovalMode::Skip);
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log,
        completer,
        plugins,
        tools,
        unattended_tools,
        bus,
        input,
        client: Arc::new(crate::turns::ClientBroker::new()),
        trusted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tool_state,
        pending: Vec::new(),
        slots: ModelSlots {
            model: model_name,
            thinking,
        },
        session: None,
        conversation_id: PARENT.to_string(),
        max_tool_rounds: options.max_tool_rounds,
        workflows,
        skip_approvals,
        context_windows: ContextWindows::new(),
        coordination: options.coordination,
        agents,
        agent: &crate::plugins::coding::HARN,
        client_prompt: String::new(),
        bind_plugin_session: true,
    }));
    if let Some(manager) = &manager {
        manager.adopt_runtime(Arc::clone(&hub)).await;
    }
    EvalSession {
        hub,
        live,
        skipped,
        _manager: manager,
        processes,
        dispatcher,
        charlotte,
    }
}

fn file_write_policy(root: &Path) -> ApprovalPolicy {
    use crate::turns::approval::{PolicyDecision, Rule};
    let rule = |tool: &str, decision| Rule {
        tool: tool.to_string(),
        resource: "*".to_string(),
        decision,
    };
    // The last matching rule wins, so the write rules follow the allow-all rule.
    ApprovalPolicy::with_rules(
        root,
        vec![
            rule("*", PolicyDecision::Allow),
            rule("write", PolicyDecision::Ask),
            rule("apply_patch", PolicyDecision::Ask),
            rule("delete", PolicyDecision::Ask),
        ],
    )
}

fn plugin_list(
    root: &Path,
    input: Arc<InputBroker>,
    agents: Option<Arc<AgentCoordinator>>,
    shell_host: bool,
) -> Vec<Arc<dyn TurnPlugin>> {
    let mut plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(ToolsCore::new(root.to_path_buf()).with_shell_host(shell_host)),
        Arc::new(Plans::new(root.join("plans.json"))),
        Arc::new(Fetch::new()),
        Arc::new(UserInput::new(input)),
        Arc::new(Skills),
        Arc::new(Sessions::memory(&root.to_string_lossy())),
    ];
    if let Some(coordinator) = agents {
        let agents = Agents::new(coordinator);
        if let Some(runtime) = TurnPlugin::for_runtime(&agents, PARENT) {
            plugins.push(runtime);
        }
    }
    plugins
}

async fn start_eval_charlotte(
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
async fn started_charlotte(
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

async fn registry(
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

struct ManagerWire<'a> {
    root: &'a Path,
    coordinator: Arc<AgentCoordinator>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    completer: Arc<dyn Completer>,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
    policy: ApprovalPolicy,
    max_tool_rounds: u32,
    tool_loop_rounds: u32,
    coordination: CoordinationMode,
}

async fn wire_manager(wire: ManagerWire<'_>) -> Arc<ConversationManager> {
    let ManagerWire {
        root,
        coordinator,
        plugins,
        completer,
        model,
        thinking,
        policy,
        max_tool_rounds,
        tool_loop_rounds,
        coordination,
    } = wire;
    let sessions = root.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("session root: {error:?}"));
    let initial = crate::plugins::sessions::Conversation::disk(&sessions, &root.to_string_lossy());
    let manager = ConversationManager::new(ConversationManagerConfig {
        root: sessions,
        cwd: root.to_string_lossy().into_owned(),
        completer,
        plugins,
        model,
        thinking,
        initial: Some(Arc::new(Mutex::new(initial))),
        approval_policy: Arc::new(policy),
        agent_coordinator: Some(Arc::clone(&coordinator)),
        max_tool_rounds,
        tool_loop_rounds,
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        context_windows: ContextWindows::new(),
        coordination,
        swarm: SwarmLimits::default(),
        delegate_client: false,
    })
    .await
    .unwrap_or_else(|error| panic!("eval manager: {error:?}"));
    let manager = Arc::new(manager);
    coordinator.set_manager(Arc::downgrade(&manager)).await;
    manager
}

pub(super) fn decode_live(event: &LiveEvent) -> AgentEventEnvelope {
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

pub(super) fn event_kind(envelope: &AgentEventEnvelope) -> &'static str {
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

/// One scripted reply to an input request.
#[derive(Clone, Copy)]
pub(super) enum Answer {
    Text(&'static str),
    Select(&'static str),
    Allow,
    Deny,
}

pub(super) fn approval_answer(command_id: &str, request_id: &str, allow: bool) -> v1::UiCommand {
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

pub(super) fn steer_command(command_id: &str, text: &str) -> v1::UiCommand {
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
