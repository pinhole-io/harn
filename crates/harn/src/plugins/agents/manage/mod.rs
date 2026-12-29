//! List, diff, merge, and remove Harn task worktrees.
//!
//! A task worktree is `<repo-parent>/.harn-wt-<repo-slug>-<task>` on branch `harn/<task>`.
//! The base commit is `<git-common-dir>/harn-worktrees/<task>.base`.
//! `list` and `diff` do not change the repo. `merge` and `remove` wait for approval.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};

use super::coordinator::AgentCoordinator;
use super::swarm::{self, host_git};

mod task_merge;

use task_merge::{
    blocking, git_text, merge_approved, optional_string, refused, remove_many, remove_task,
    required_string, safe_rev, task_of, task_path,
};

const DIFF_CAP: usize = 4_096;

pub(crate) struct ManageWorktrees {
    coordinator: Arc<AgentCoordinator>,
    parent_id: String,
}

impl ManageWorktrees {
    pub(crate) fn new(coordinator: Arc<AgentCoordinator>, parent_id: String) -> Self {
        Self {
            coordinator,
            parent_id,
        }
    }
}

#[async_trait]
impl Tool for ManageWorktrees {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "manage_worktrees".to_string(),
            description: Some(
                "List, diff, merge, or remove Harn task worktrees. \
A task branch is `harn/<task>`. \
`list` and `diff` are read-only. \
`merge` and `remove` wait for approval. Push stays denied. \
`remove_group` removes every task worktree in one swarm run. \
`diff`, `merge`, and `remove` require `branch`. `list` ignores `branch`. \
`base_ref` applies only to `diff`. Omit it to use the recorded base, then HEAD. \
`force` applies only to `remove` and `remove_group`. Omit it to refuse an unmerged branch. \
`group_id` applies only to `list` and `remove_group`. Omit it for the open run."
                    .to_string(),
            ),
            static_tool: false,
            parameters_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "diff", "merge", "remove", "remove_group"]
                    },
                    "branch": {
                        "type": "string",
                        "description": "Required for diff, merge, and remove. Task branch `harn/<task>`. Ignored by list and remove_group."
                    },
                    "base_ref": {
                        "type": "string",
                        "description": "Diff only. Omit this to use the recorded base, then HEAD. Ignored by every other action."
                    },
                    "group_id": {
                        "type": "string",
                        "description": "List and remove_group only. Swarm run id. Omit this for the open run. Ignored by diff, merge, and remove."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Remove and remove_group only. True deletes an unmerged branch. Omit or false to refuse an unmerged branch. Ignored by list, diff, and merge."
                    }
                },
                "required": ["action"]
            }),
        }
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .filter(|action| !action.is_empty())
            .ok_or_else(|| refused("action is required"))?;
        let workspace = self
            .coordinator
            .conversation_workspace(&self.parent_id)
            .await;
        match action {
            "list" => {
                let group = optional_string(&arguments, "group_id");
                let rows = blocking(workspace, move |repo| list_rows(&repo)).await?;
                let rows = if let Some(group) = group {
                    let branches = self
                        .coordinator
                        .group_branches(&self.parent_id, Some(group))
                        .map_err(refused)?;
                    rows.into_iter()
                        .filter(|row| branches.contains(&row.branch))
                        .collect()
                } else {
                    rows
                };
                Ok(json!({ "worktrees": rows }))
            }
            "diff" => {
                let branch = required_string(&arguments, "branch")?.to_string();
                let base = optional_string(&arguments, "base_ref").map(str::to_string);
                let text = blocking(workspace, move |repo| {
                    diff_text(&repo, &branch, base.as_deref())
                })
                .await?;
                Ok(json!({ "diff": text }))
            }
            "merge" => {
                let branch = required_string(&arguments, "branch")?.to_string();
                if task_of(&branch).is_err() {
                    return Ok(
                        json!({ "ok": false, "error": "refusing a branch outside a task worktree" }),
                    );
                }
                if self
                    .coordinator
                    .branch_unverified_in_open_run(&self.parent_id, &branch)
                    .await
                {
                    return Ok(json!({
                        "ok": false,
                        "error": "branch is not verified yet; return so the orchestrate graph can run tester and reviewer"
                    }));
                }
                let approved = self
                    .coordinator
                    .approve_merge_branch(&self.parent_id, &branch)
                    .await
                    .map_err(refused)?;
                if !approved {
                    return Ok(json!({ "ok": false, "error": "merge refused" }));
                }
                let run_id = self.coordinator.open_swarm_run_id(&self.parent_id);
                match merge_approved(workspace, branch, run_id).await {
                    Ok(()) => Ok(json!({ "ok": true })),
                    Err(error) => Ok(json!({ "ok": false, "error": error })),
                }
            }
            "remove" => {
                let branch = required_string(&arguments, "branch")?.to_string();
                let force = arguments
                    .get("force")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.remove_branches(workspace, vec![branch], force).await
            }
            "remove_group" => {
                let group = optional_string(&arguments, "group_id");
                let branches = self
                    .coordinator
                    .group_branches(&self.parent_id, group)
                    .map_err(refused)?;
                let force = arguments
                    .get("force")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.remove_branches(workspace, branches, force).await
            }
            _ => Err(refused("unknown worktree action")),
        }
    }
}

impl ManageWorktrees {
    async fn remove_branches(
        &self,
        workspace: PathBuf,
        branches: Vec<String>,
        force: bool,
    ) -> Result<Value, ToolInvokeError> {
        if branches.is_empty() {
            return Ok(json!({ "ok": true, "removed": [], "skipped": [], "errors": [] }));
        }
        let detail = branches.join(", ");
        let approved = self
            .coordinator
            .approve_remove(&self.parent_id, &detail)
            .await
            .map_err(refused)?;
        if !approved {
            return Ok(json!({ "ok": false, "error": "remove refused" }));
        }
        let report = blocking(workspace, move |repo| remove_many(&repo, &branches, force)).await?;
        Ok(json!({
            "ok": report.errors.is_empty(),
            "removed": report.removed,
            "skipped": report.skipped,
            "errors": report.errors,
        }))
    }
}

#[derive(serde::Serialize)]
struct WorktreeRow {
    task: String,
    branch: String,
    path: String,
    base_ref: String,
}

fn list_rows(repo: &Path) -> Result<Vec<WorktreeRow>, String> {
    if !swarm::is_git_root(repo) {
        return Err("workspace is not a git root".to_string());
    }
    let (parent, prefix) = swarm::worktree_prefix(repo)?;
    let entries = match std::fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("worktrees cannot be read".to_string()),
    };
    let mut rows = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(task) = name.strip_prefix(&prefix) else {
            continue;
        };
        if !swarm::safe_task(task) || !entry.path().join(".git").exists() {
            continue;
        }
        rows.push(WorktreeRow {
            branch: format!("harn/{task}"),
            path: entry.path().display().to_string(),
            base_ref: swarm::read_base(repo, task),
            task: task.to_string(),
        });
    }
    rows.sort_by(|left, right| left.task.cmp(&right.task));
    Ok(rows)
}

fn diff_text(repo: &Path, branch: &str, base: Option<&str>) -> Result<String, String> {
    let task = task_of(branch)?;
    let path = task_path(repo, task)?;
    if !path.join(".git").exists() {
        return Err("worktree is missing".to_string());
    }
    let recorded = swarm::worktree_diff_base(repo, branch);
    let base = match base {
        Some(value) if !value.is_empty() => value.to_string(),
        _ if !recorded.is_empty() => recorded,
        _ => "HEAD".to_string(),
    };
    if !safe_rev(&base) {
        return Err("diff base is not a commit".to_string());
    }
    let stat = git_text(repo, &["diff", "--stat", &format!("{base}..{branch}")])?;
    let patch = git_text(repo, &["diff", &format!("{base}..{branch}")])?;
    let mut text = if stat.is_empty() {
        patch
    } else {
        format!("{stat}\n{patch}")
    };
    if text.chars().count() > DIFF_CAP {
        text = text.chars().take(DIFF_CAP).collect();
        text.push_str("\n[truncated]");
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoveOutcome {
    Removed,
    Skipped,
}

struct RemoveReport {
    removed: Vec<String>,
    skipped: Vec<String>,
    errors: Vec<Value>,
}

fn worktree_is_dirty(path: &Path) -> Result<bool, String> {
    let output = host_git(path)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(swarm::git_error_message(
            "git status failed",
            &output.stderr,
        ));
    }
    Ok(!output.stdout.is_empty())
}

fn prune_worktrees(repo: &Path) {
    let _ = host_git(repo).args(["worktree", "prune"]).output();
}

/// Remove a merged task worktree when it is clean. Never force-deletes.
pub(super) fn cleanup_merged_worktree(repo: &Path, branch: &str) -> Result<bool, String> {
    let task = task_of(branch)?;
    let expected = swarm::worktree_path(repo, task)?;
    if expected.exists() {
        let path = task_path(repo, task)?;
        if worktree_is_dirty(&path)? {
            return Ok(false);
        }
    }
    Ok(remove_task(repo, branch, false)? == RemoveOutcome::Removed)
}

#[cfg(test)]
mod tests;
