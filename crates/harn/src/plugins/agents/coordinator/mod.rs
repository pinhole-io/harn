use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use harn_protocol::v1;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::config::{CoordinationMode, SwarmLimits};
use crate::plugins::coding::{EXPLORER, GENERIC};
use crate::server::log::CommandOutcome;
use crate::turns::{AgentSpec, ConversationManager, TurnHub};

use super::dependencies;
use super::launch::{self, LaunchJob};
use super::swarm::{
    self, Brief, ChildOutcome, ChildReport, Dependency, GateEffect, Role, SwarmRun, TaskStatus,
    append_log, apply_report, budget_block, child_prompt, dag_mermaid, finished, load_run,
    names_task, new_run, new_task, open_run_id, read_log, ready_ids, release_lease, run_dir,
    save_run, scope_within, set_open_run, stop_error, summary, take_lease,
};

mod child;
mod enqueue;
mod judge;
mod merge;
mod ready;
mod shell_loop;
mod swarm_turn;
mod unstarted_cancel;
mod wave;

#[cfg(test)]
use child::run_child;
#[cfg(test)]
use enqueue::ChildLaunch;
pub(super) use enqueue::IntegrateOutcome;
#[cfg(test)]
pub(super) use judge::seed_records_for_test;
use judge::{bounded, load_records, mode_flag, save_records, timestamp};
pub(super) use judge::{validate_label, validate_prompt};
#[cfg(test)]
use ready::{dep_branches, inherited_worktree};
#[cfg(test)]
use unstarted_cancel::short_tool_step;
use unstarted_cancel::valid_parent_id;

const SINGLE_MODE: u8 = 0;
const ORCHESTRATE_MODE: u8 = 1;
const MAX_PROMPT_BYTES: usize = 16 * 1024;
const MAX_RETAINED_AGENTS: usize = 32;

struct TaskHit {
    agent_id: String,
    open: bool,
}

fn server_slots(cap: u32) -> Arc<Semaphore> {
    Arc::new(Semaphore::new(cap as usize))
}

fn clip_judge_context(objectives: &str) -> String {
    let text = format!("Original objectives:\n{objectives}");
    text.chars().take(2_048).collect()
}

/// Reuse a judge only when it covers this group and does not wait on another implementer.
fn judge_matches_group(
    task: &swarm::SwarmTask,
    group: &[swarm::SwarmTask],
    run: &swarm::SwarmRun,
) -> bool {
    let covers = group.iter().all(|impl_task| {
        task.brief
            .depends_on
            .iter()
            .any(|dep| names_task(impl_task, dep))
    });
    if !covers {
        return false;
    }
    task.brief.depends_on.iter().all(|dep| {
        run.tasks.iter().all(|other| {
            !names_task(other, dep)
                || other.brief.role != Role::Implementer
                || group.iter().any(|member| member.id == other.id)
        })
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentProfile {
    Explorer,
    Generic,
}

impl AgentProfile {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "explorer" => Some(Self::Explorer),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    fn agent_id(self) -> &'static str {
        match self {
            Self::Explorer => crate::plugins::coding::EXPLORER_ID,
            Self::Generic => crate::plugins::coding::GENERIC_ID,
        }
    }

    fn spec(self) -> &'static AgentSpec {
        match crate::plugins::coding::get(self.agent_id()) {
            Some(spec) => spec,
            None => match self {
                Self::Explorer => &EXPLORER,
                Self::Generic => &GENERIC,
            },
        }
    }
}

pub(crate) struct AgentTask {
    pub(crate) label: String,
    pub(crate) profile: AgentProfile,
    pub(crate) prompt: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentState {
    Queued,
    Running,
    WaitingForApproval,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl AgentState {
    pub(crate) fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

fn proto_profile(agent_id: &str) -> i32 {
    match agent_id {
        "harn/explorer" => v1::SubAgentProfile::Explorer as i32,
        "harn/generic" => v1::SubAgentProfile::Generic as i32,
        _ => v1::SubAgentProfile::Unspecified as i32,
    }
}

fn proto_summary(record: &AgentRecord) -> v1::SubAgentSummary {
    let agent_id = record.profile.spec().id.to_string();
    v1::SubAgentSummary {
        id: record.id.clone(),
        label: record.label.clone(),
        profile: proto_profile(&agent_id),
        agent_id,
        state: match record.state {
            AgentState::Queued => v1::SubAgentState::Queued as i32,
            AgentState::Running => v1::SubAgentState::Running as i32,
            AgentState::WaitingForApproval => v1::SubAgentState::WaitingForApproval as i32,
            AgentState::Cancelling => v1::SubAgentState::Cancelling as i32,
            AgentState::Completed => v1::SubAgentState::Completed as i32,
            AgentState::Failed => v1::SubAgentState::Failed as i32,
            AgentState::Cancelled => v1::SubAgentState::Cancelled as i32,
            AgentState::Interrupted => v1::SubAgentState::Interrupted as i32,
        },
        run_number: record.run_number,
        current_step: bounded(&record.current_step, 160),
        result: record.result.clone(),
        error: bounded(&record.error, 512),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        resumable: record.state.terminal(),
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct AgentRecord {
    pub(crate) id: String,
    pub(crate) parent_id: String,
    pub(crate) child_id: String,
    pub(crate) label: String,
    pub(crate) profile: AgentProfile,
    pub(crate) state: AgentState,
    pub(crate) run_number: u32,
    pub(crate) current_step: String,
    pub(crate) result: String,
    pub(crate) error: String,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    #[serde(default)]
    pub(crate) delivered: bool,
}

pub(crate) fn public_record(record: &AgentRecord) -> serde_json::Value {
    serde_json::json!({
        "id": record.id,
        "label": record.label,
        "profile": record.profile,
        "state": record.state,
        "run_number": record.run_number,
        "current_step": record.current_step,
        "result": record.result,
        "error": record.error,
        "created_at": record.created_at,
        "updated_at": record.updated_at,
    })
}

fn enrich_orchestrate_record(run: &SwarmRun, record: &AgentRecord) -> serde_json::Value {
    let mut value = public_record(record);
    let task = run
        .tasks
        .iter()
        .rev()
        .find(|task| !task.agent_id.is_empty() && task.agent_id == record.id)
        .or_else(|| {
            run.tasks
                .iter()
                .rev()
                .find(|task| task.agent_id.is_empty() && task.brief.label == record.label)
        });
    if let Some(task) = task
        && let Some(object) = value.as_object_mut()
    {
        object.insert(
            "task_status".to_string(),
            serde_json::json!(task.status.as_str()),
        );
        object.insert("branch".to_string(), serde_json::json!(task.branch));
        let merged =
            !task.branch.is_empty() && run.merged.iter().any(|branch| branch == &task.branch);
        object.insert("merged".to_string(), serde_json::json!(merged));
    }
    value
}

struct AgentHandle {
    cancel: CancellationToken,
}

#[derive(Clone)]
struct SwarmSettings {
    mode: CoordinationMode,
    limits: SwarmLimits,
    workspace: PathBuf,
}

pub(crate) struct AgentCoordinator {
    root: PathBuf,
    manager: Mutex<Option<Weak<ConversationManager>>>,
    active: Mutex<HashMap<String, AgentHandle>>,
    server_slots: Mutex<Arc<Semaphore>>,
    changed: Notify,
    shutdown: CancellationToken,
    settings: Mutex<SwarmSettings>,
    mode_flag: AtomicU8,
    /// Width for the tool schema. `spec` cannot wait on the settings lock.
    cap_flag: AtomicU32,
    runs: Mutex<()>,
    /// Serializes commits of named worktrees.
    named_commit: Mutex<()>,
    /// Serializes read-modify-write updates to `records.json` without holding across `.await`.
    records_lock: std::sync::Mutex<()>,
    lua_policy: Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
    /// Parent ids whose `LeadNode` turn is inside `drive_limited`.
    lead_graph: std::sync::Mutex<HashSet<String>>,
    /// Parent ids whose last settled wave was a finished read-only review.
    review_closed: std::sync::Mutex<HashSet<String>>,
}

/// Holds the graph-managed lead flag for one `LeadNode` visit.
pub(crate) struct LeadGraphGuard {
    coordinator: Arc<AgentCoordinator>,
    parent_id: String,
}

impl Drop for LeadGraphGuard {
    fn drop(&mut self) {
        let mut set = match self.coordinator.lead_graph.lock() {
            Ok(set) => set,
            Err(poisoned) => poisoned.into_inner(),
        };
        set.remove(&self.parent_id);
    }
}

/// One named worktree and the implementer tasks that share it.
struct NamedWaveGroup {
    worktree: String,
    branch: String,
    ids: Vec<String>,
    scopes: Vec<String>,
    label: String,
}

fn recover_records(root: &Path) {
    let Ok(entries) = fs::read_dir(root.join(".agents")) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && entry.file_name().to_str().is_some_and(valid_parent_id)
        {
            let parent_id = entry.file_name();
            let parent_id = parent_id.to_string_lossy().into_owned();
            let mut records = load_records(root, &parent_id);
            let mut changed = false;
            for record in &mut records {
                if !record.state.terminal() {
                    record.state = AgentState::Interrupted;
                    record.current_step = "interrupted after restart".to_string();
                    record.updated_at = timestamp();
                    changed = true;
                }
            }
            if changed {
                let _ = save_records(root, &parent_id, &records);
            }
        }
    }
}

/// A shell tool result is a pass only when the command ran and exited 0.
fn shell_command_ok(ok: bool, result: &str) -> bool {
    if !ok {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(result) else {
        return true;
    };
    let rejected = value.get("ok").and_then(serde_json::Value::as_bool) == Some(false);
    let exit = value.get("exit_code").and_then(serde_json::Value::as_i64);
    !rejected && exit.is_none_or(|code| code == 0)
}

fn parent_tool(
    command_id: &str,
    agent_id: &str,
    label: &str,
    tool: &v1::ToolEvent,
) -> Option<v1::ToolEvent> {
    if command_id.is_empty() || tool.call_id.is_empty() {
        return None;
    }
    Some(v1::ToolEvent {
        command_id: command_id.to_string(),
        name: tool.name.clone(),
        phase: tool.phase,
        ok: tool.ok,
        error: tool.error.clone(),
        arguments: tool.arguments.clone(),
        call_id: format!("agent-{agent_id}-{}", tool.call_id),
        result: tool.result.clone(),
        owner: label.to_string(),
    })
}

#[cfg(test)]
mod tests;
