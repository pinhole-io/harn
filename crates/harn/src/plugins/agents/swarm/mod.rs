//! Disk-backed swarm runs.
//!
//! The conversation transcript is not the queue. A wake loads this directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::SwarmLimits;
use crate::plugins::coding::{EXPLORER, GENERIC, IMPLEMENTER, REVIEWER, TESTER};
use crate::turns::{AgentSpec, DoneCheck};

mod branch;
mod child_git;
mod coding_settle;
mod fail;
mod failure;
mod report;
mod scope;
mod workspace;
mod worktree;

pub(super) use branch::branch_exists;
use branch::protected_branch;
pub(crate) use branch::{
    branch_diff_context, branch_diff_stat, current_head_branch, ensure_integration_branch,
    head_is_protected, integration_branch_name, merge_branch,
};
#[cfg(test)]
use child_git::{MAX_GIT_ERROR_BYTES, clip_chars_ellipsis};
pub(crate) use child_git::{child_place, child_prompt, is_git_root, record_run_base};
pub(super) use child_git::{git_error_message, host_git, read_base, remove_base};
#[cfg(test)]
use coding_settle::LeaseFile;
pub(crate) use coding_settle::{ChildPlace, Worktree, parse_brief_with};
pub(crate) use fail::{
    append_log, budget_block, deps_met, fail_unstarted, finished, load_run, lookup_agent_id,
    names_task, open_run_id, read_log, release_lease, run_dir, save_run, set_open_run, stop_error,
    summary, take_lease,
};
pub(super) use fail::{fail_dependents_of_failed_tasks, names_saved};
#[cfg(test)]
use failure::failure_text;
pub(super) use failure::{MAX_SHELL_FAILURES, format_shell_failure, format_shell_loop};
pub(crate) use report::apply_report;
pub(super) use report::is_judge;
#[cfg(test)]
use report::{done_passed, retry_cap_report};
#[cfg(test)]
pub(crate) use scope::chunk_scope;
#[cfg(test)]
use scope::write_json;
pub(crate) use scope::{
    CHUNK_SCOPE, chunk_scope_for_role, path_in_scope, review_tree, scope_within, scopes_overlap,
    unix_now,
};
pub(crate) use workspace::{
    dag_mermaid, judged_named_mode, new_run, new_task, ready_ids, role_for_workspace,
    workspace_diff_context, workspace_diff_stat,
};
#[cfg(test)]
pub(crate) use worktree::add_worktree;
#[cfg(test)]
use worktree::head_sha;
pub(crate) use worktree::{add_worktree_with_deps, worktree_diff_base, worktree_prefix};
pub(super) use worktree::{safe_task, worktree_path};

const LEASE_TTL_SECS: u64 = 15 * 60;

/// One worker kind. The record selects the prompt, the tools, and the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    Generic,
    Explorer,
    Implementer,
    Tester,
    Reviewer,
}

impl Role {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "generic" => Some(Self::Generic),
            "explorer" => Some(Self::Explorer),
            "implementer" => Some(Self::Implementer),
            "tester" => Some(Self::Tester),
            "reviewer" => Some(Self::Reviewer),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Explorer => "explorer",
            Self::Implementer => "implementer",
            Self::Tester => "tester",
            Self::Reviewer => "reviewer",
        }
    }

    /// Tool sentence shown on the agent type.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Generic => {
                "Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
            }
            Self::Explorer => "Explorer is read-only: read, ls, and grep.",
            Self::Reviewer => "Reviewer uses read, ls, and grep.",
            Self::Tester => "Tester adds shell and does not edit source.",
            Self::Implementer => "Implementer adds write, apply_patch, delete, and shell.",
        }
    }

    fn disk_name(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Explorer => "explorer",
            Self::Implementer => "implementer",
            Self::Tester => "tester",
            Self::Reviewer => "reviewer",
        }
    }

    pub(crate) fn spec(self) -> &'static AgentSpec {
        if let Some(spec) = crate::plugins::coding::spec_for_disk_role(self.disk_name()) {
            return spec;
        }
        match self {
            Self::Generic => &GENERIC,
            Self::Explorer => &EXPLORER,
            Self::Implementer => &IMPLEMENTER,
            Self::Tester => &TESTER,
            Self::Reviewer => &REVIEWER,
        }
    }

    pub(crate) fn launch(self) -> RoleLaunch {
        let spec = self.spec();
        RoleLaunch {
            tools: spec.tools.single_attended.only_names(),
            instructions: spec.instructions,
            worktree: spec.worktree,
        }
    }
}

/// Prompt, tools, and workspace for one role. One spawn path reads this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RoleLaunch {
    pub(crate) tools: &'static [&'static str],
    pub(crate) instructions: &'static str,
    pub(crate) worktree: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Dependency {
    Independent,
    Dependent,
}

impl Dependency {
    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "independent" => Some(Self::Independent),
            "dependent" => Some(Self::Dependent),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskStatus {
    Pending,
    Running,
    AwaitingVerify,
    Verified,
    Failed,
    Stopped,
}

impl TaskStatus {
    pub(crate) fn terminal(self) -> bool {
        matches!(self, Self::Verified | Self::Failed | Self::Stopped)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::AwaitingVerify => "awaiting_verify",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorktreeMode {
    /// Edit the conversation workspace directly. No per-task worktree or auto-commit.
    #[default]
    Shared,
    /// Create a dedicated `harn/<task_id>` worktree for this task.
    Isolated,
    /// Share one named feature worktree `harn/<slug>` across tasks in the same feature.
    Named(String),
}

impl WorktreeMode {
    pub(crate) fn parse(raw: &str) -> Result<Self, &'static str> {
        let trimmed = raw.trim();
        match trimmed {
            "" | "shared" => Ok(Self::Shared),
            "isolated" => Ok(Self::Isolated),
            slug => {
                if !safe_task(slug)
                    || protected_branch(slug)
                    || protected_branch(&format!("harn/{slug}"))
                {
                    return Err("worktree must be 'shared', 'isolated', or a safe branch slug");
                }
                Ok(Self::Named(slug.to_string()))
            }
        }
    }

    pub(crate) fn is_isolated_git(&self) -> bool {
        !matches!(self, Self::Shared)
    }
}

/// True when two tasks target the same shared workspace (disjoint scopes required).
pub(crate) fn same_shared_workspace(left: &WorktreeMode, right: &WorktreeMode) -> bool {
    left == right && !matches!(left, WorktreeMode::Isolated)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Brief {
    pub(crate) label: String,
    pub(crate) role: Role,
    pub(crate) objective: String,
    /// Plan steps, known paths, constraints, and prior findings for this child.
    #[serde(default)]
    pub(crate) context: String,
    pub(crate) scope: Vec<String>,
    pub(crate) allowed_tools: Vec<String>,
    pub(crate) output_format: String,
    pub(crate) definition_of_done: String,
    pub(crate) dependency: Dependency,
    pub(crate) depends_on: Vec<String>,
    #[serde(default)]
    pub(crate) worktree: WorktreeMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SwarmTask {
    pub(crate) id: String,
    pub(crate) brief: Brief,
    pub(crate) status: TaskStatus,
    pub(crate) retries: u32,
    pub(crate) result: String,
    pub(crate) failure: String,
    pub(crate) agent_id: String,
    pub(crate) branch: String,
    pub(crate) worktree: String,
    pub(crate) tokens: u32,
    pub(crate) steps: u32,
    /// Shell evidence for a tester. False when no successful shell result exists.
    pub(crate) shell_ok: bool,
    pub(crate) shell_failed: bool,
    #[serde(default)]
    pub(crate) last_shell_ok: bool,
    #[serde(default)]
    pub(crate) consecutive_same_failure: u32,
    #[serde(default)]
    pub(crate) last_failure_key: String,
    /// Consecutive implementer retries that used no file edit tool.
    #[serde(default)]
    pub(crate) idle_retries: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunStatus {
    Active,
    Stopped,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SwarmRun {
    pub(crate) id: String,
    pub(crate) request: String,
    pub(crate) tasks: Vec<SwarmTask>,
    pub(crate) tokens: u32,
    pub(crate) steps: u32,
    pub(crate) started_unix: u64,
    pub(crate) status: RunStatus,
    pub(crate) report: String,
    pub(crate) merged: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChildOutcome {
    #[default]
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    /// The child repeated the same shell call with the same result.
    Looped,
}

#[derive(Clone, Debug)]
pub(crate) struct ChildReport {
    pub(crate) outcome: ChildOutcome,
    pub(crate) text: String,
    pub(crate) tools: Vec<String>,
    pub(crate) shell_ok: bool,
    pub(crate) shell_failed: bool,
    pub(crate) last_shell_ok: bool,
    pub(crate) shell_failures: Vec<String>,
    pub(crate) prompt_tokens: u32,
    pub(crate) steps: u32,
}

/// What the queue should do after one child returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GateEffect {
    Continue,
    Stopped { reason: String },
}

#[cfg(test)]
pub(crate) fn parse_brief(value: &serde_json::Value) -> Result<Brief, &'static str> {
    parse_brief_with(value, &harn_lua::PolicySpec::default())
}

const MAX_OBJECTIVE_BYTES: usize = 4_096;
const MAX_CONTEXT_BYTES: usize = 4_096;
const MAX_PROMPT_BYTES: usize = 16_384;
const MAX_PREDECESSOR_BYTES: usize = 4_000;
const MAX_PREDECESSORS_BYTES: usize = 6_000;
const PROMPT_TRUNCATED_NOTE: &str = "\n[... prompt truncated to fit limit ...]\n";

fn clip_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Remove NUL bytes and ensure `prompt` fits within `MAX_PROMPT_BYTES`.
pub(crate) fn bound_child_prompt(prompt: &str) -> String {
    let clean = if prompt.as_bytes().contains(&0) {
        prompt.replace('\0', "")
    } else {
        prompt.to_string()
    };
    if clean.len() <= MAX_PROMPT_BYTES {
        return clean;
    }
    let budget = MAX_PROMPT_BYTES.saturating_sub(PROMPT_TRUNCATED_NOTE.len());
    let mut clipped = clip_utf8_bytes(&clean, budget);
    clipped.push_str(PROMPT_TRUNCATED_NOTE);
    clipped
}

#[cfg(test)]
mod tests;
