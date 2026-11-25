//! List, diff, merge, and remove Harn task worktrees.
//!
//! A task worktree is `<repo>/.harn/worktrees/<task>` on branch `harn/<task>`.
//! The base commit is `<repo>/.harn/worktrees/<task>.base`.
//! `list` and `diff` do not change the repo. `merge` and `remove` wait for approval.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};

use super::coordinator::AgentCoordinator;
use super::swarm::{self, host_git};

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
`remove_group` removes every task worktree in one swarm run."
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
                        "description": "Task branch `harn/<task>` for diff, merge, or remove."
                    },
                    "base_ref": {
                        "type": "string",
                        "description": "Diff base. Omit this to use the recorded base, then HEAD."
                    },
                    "group_id": {
                        "type": "string",
                        "description": "Swarm run id for remove_group. Omit this for the open run."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Delete an unmerged branch. Omit this to refuse an unmerged branch."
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
                let approved = self
                    .coordinator
                    .approve_merge_branch(&self.parent_id, &branch)
                    .await
                    .map_err(refused)?;
                if !approved {
                    return Ok(json!({ "ok": false, "error": "merge refused" }));
                }
                blocking(workspace, move |repo| swarm::merge_branch(&repo, &branch)).await?;
                Ok(json!({ "ok": true }))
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
            return Ok(json!({ "ok": true, "removed": [] }));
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
        let removed = blocking(workspace, move |repo| remove_many(&repo, &branches, force)).await?;
        Ok(json!({ "ok": true, "removed": removed }))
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
    let dir = repo.join(".harn").join("worktrees");
    let entries = match std::fs::read_dir(&dir) {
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
        let Some(task) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !swarm::safe_task(&task) || !entry.path().join(".git").exists() {
            continue;
        }
        rows.push(WorktreeRow {
            branch: format!("harn/{task}"),
            path: entry.path().display().to_string(),
            base_ref: swarm::read_base(repo, &task),
            task,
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
    let recorded = swarm::read_base(repo, task);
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

fn remove_task(repo: &Path, branch: &str, force: bool) -> Result<(), String> {
    let task = task_of(branch)?;
    let path = task_path(repo, task)?;
    let mut command = host_git(repo);
    command.args(["worktree", "remove"]);
    if force {
        command.arg("--force");
    }
    let status = command.arg(&path).status().map_err(|err| err.to_string())?;
    if !status.success() {
        return Err("git worktree remove failed".to_string());
    }
    let flag = if force { "-D" } else { "-d" };
    let deleted = host_git(repo)
        .args(["branch", flag, branch])
        .status()
        .map_err(|err| err.to_string())?;
    if !deleted.success() {
        return Err("git branch delete failed".to_string());
    }
    let _ = std::fs::remove_file(
        repo.join(".harn")
            .join("worktrees")
            .join(format!("{task}.base")),
    );
    Ok(())
}

fn remove_many(repo: &Path, branches: &[String], force: bool) -> Result<Vec<String>, String> {
    let mut removed = Vec::new();
    for branch in branches {
        remove_task(repo, branch, force)?;
        removed.push(branch.clone());
    }
    Ok(removed)
}

fn task_of(branch: &str) -> Result<&str, String> {
    let Some(task) = branch.strip_prefix("harn/") else {
        return Err("refusing a branch outside a task worktree".to_string());
    };
    if !swarm::safe_task(task) || task == "main" || task == "master" {
        return Err("refusing a branch outside a task worktree".to_string());
    }
    Ok(task)
}

fn task_path(repo: &Path, task: &str) -> Result<PathBuf, String> {
    if !swarm::is_git_root(repo) {
        return Err("workspace is not a git root".to_string());
    }
    let repo = repo
        .canonicalize()
        .map_err(|_| "workspace is missing".to_string())?;
    let path = repo.join(".harn").join("worktrees").join(task);
    let path = path
        .canonicalize()
        .map_err(|_| "worktree is missing".to_string())?;
    let parent = path
        .parent()
        .ok_or_else(|| "worktree is not a Harn task worktree".to_string())?;
    let expected = repo.join(".harn").join("worktrees");
    let expected = expected.canonicalize().unwrap_or(expected);
    if parent != expected {
        return Err("worktree is not a Harn task worktree".to_string());
    }
    Ok(path)
}

fn safe_rev(rev: &str) -> bool {
    !rev.is_empty()
        && !rev.starts_with('-')
        && !rev.contains("..")
        && rev
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
}

fn git_text(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = host_git(repo)
        .args(args)
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err("git diff failed".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn required_string<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolInvokeError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| refused("a worktree branch is required"))
}

fn optional_string<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn refused(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("manage_worktrees".to_string()))
}

async fn blocking<T, F>(workspace: PathBuf, work: F) -> Result<T, ToolInvokeError>
where
    T: Send + 'static,
    F: FnOnce(PathBuf) -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || work(workspace)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(refused(&error)),
        Err(_) => Err(refused("git failed")),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{diff_text, list_rows, remove_task};
    use crate::plugins::agents::commit::commit_worktree;
    use crate::plugins::agents::swarm::{add_worktree, merge_branch};

    fn git(dir: &PathBuf, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "{args:?}");
    }

    #[test]
    fn a_task_worktree_can_be_committed_diffed_merged_and_removed() {
        let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("harn-manage-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("dir");
        let root = root.canonicalize().expect("canonical");
        git(&root, &["init", "-q", "-b", "dev"]);
        git(
            &root,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        let tree = add_worktree(&root, "task1").expect("worktree");
        fs::write(tree.path.join("note.txt"), "hello").expect("write");
        let committed = commit_worktree(&root, &tree.path, &tree.branch, "harn sub-agent task1")
            .expect("commit");
        assert!(committed);
        let listed = list_rows(&root).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].branch, "harn/task1");
        assert!(!listed[0].base_ref.is_empty());
        let diff = diff_text(&root, &tree.branch, None).expect("diff");
        assert!(diff.contains("note.txt"), "{diff}");
        merge_branch(&root, &tree.branch).expect("merge");
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).expect("note"),
            "hello"
        );
        remove_task(&root, &tree.branch, false).expect("remove");
        assert!(!tree.path.exists());
        assert!(list_rows(&root).expect("list after remove").is_empty());
        assert!(remove_task(&root, "main", false).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
