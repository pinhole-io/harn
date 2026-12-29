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

mod charlotte_started;
mod manager_wire;

pub(super) use charlotte_started::{approval_answer, decode_live, event_kind, steer_command};
pub(super) use manager_wire::{Answer, open};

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
