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

fn remove_task(repo: &Path, branch: &str, force: bool) -> Result<RemoveOutcome, String> {
    let task = task_of(branch)?;
    if !swarm::is_git_root(repo) {
        return Err("workspace is not a git root".to_string());
    }
    let expected = swarm::worktree_path(repo, task)?;
    let mut changed = false;
    if expected.exists() {
        let path = task_path(repo, task)?;
        let mut command = host_git(repo);
        command.args(["worktree", "remove"]);
        if force {
            command.arg("--force");
        }
        let output = command.arg(&path).output().map_err(|err| err.to_string())?;
        if !output.status.success() {
            return Err(swarm::git_error_message(
                "git worktree remove failed",
                &output.stderr,
            ));
        }
        changed = true;
    } else {
        prune_worktrees(repo);
    }
    if swarm::branch_exists(repo, branch) {
        let flag = if force { "-D" } else { "-d" };
        let deleted = host_git(repo)
            .args(["branch", flag, branch])
            .output()
            .map_err(|err| err.to_string())?;
        if !deleted.status.success() {
            return Err(swarm::git_error_message(
                "git branch delete failed",
                &deleted.stderr,
            ));
        }
        changed = true;
    }
    let base_existed = !swarm::read_base(repo, task).is_empty();
    swarm::remove_base(repo, task);
    if changed || base_existed {
        Ok(RemoveOutcome::Removed)
    } else {
        Ok(RemoveOutcome::Skipped)
    }
}

fn remove_many(repo: &Path, branches: &[String], force: bool) -> Result<RemoveReport, String> {
    if !swarm::is_git_root(repo) {
        return Err("workspace is not a git root".to_string());
    }
    let mut report = RemoveReport {
        removed: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    for branch in branches {
        match remove_task(repo, branch, force) {
            Ok(RemoveOutcome::Removed) => report.removed.push(branch.clone()),
            Ok(RemoveOutcome::Skipped) => report.skipped.push(branch.clone()),
            Err(error) => report.errors.push(json!({
                "branch": branch,
                "error": error,
            })),
        }
    }
    Ok(report)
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
    if !swarm::safe_task(task) {
        return Err("worktree is not a Harn task worktree".to_string());
    }
    let (parent, prefix) = swarm::worktree_prefix(repo)?;
    let expected_name = format!("{prefix}{task}");
    let path = parent
        .join(&expected_name)
        .canonicalize()
        .map_err(|_| "worktree is missing".to_string())?;
    if path.parent() != Some(parent.as_path())
        || path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str())
    {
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
        return Err(swarm::git_error_message("git diff failed", &output.stderr));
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

/// Switch to the integration branch when needed, then merge.
///
/// Merge refusals stay in the returned string so the tool can emit `ok: false`.
async fn merge_approved(
    workspace: PathBuf,
    branch: String,
    run_id: Option<String>,
) -> Result<(), String> {
    match tokio::task::spawn_blocking(move || {
        prepare_merge_target(&workspace, run_id.as_deref())?;
        swarm::merge_branch(&workspace, &branch)
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err("git failed".to_string()),
    }
}

fn prepare_merge_target(repo: &Path, run_id: Option<&str>) -> Result<(), String> {
    match run_id {
        Some(run_id) => {
            swarm::ensure_integration_branch(repo, run_id)?;
            Ok(())
        }
        None => {
            if swarm::head_is_protected(repo)? {
                Err("no open swarm run for an integration branch".to_string())
            } else {
                Ok(())
            }
        }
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
    use superglue::tools::Tool;

    fn git(dir: &PathBuf, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    }

    #[test]
    fn the_worktree_schema_names_which_action_uses_each_field() {
        let coordinator =
            crate::plugins::agents::coordinator::AgentCoordinator::new(std::env::temp_dir());
        let tool = super::ManageWorktrees::new(coordinator, "aa".to_string());
        let spec = tool.spec();
        let description = spec.description.unwrap_or_default();
        assert!(description.contains("`base_ref` applies only to `diff`."));
        assert!(description.contains("`force` applies only to `remove` and `remove_group`."));
        let schema = spec.parameters_schema;
        let force = schema["properties"]["force"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(force.contains("Ignored by list, diff, and merge."));
    }

    #[test]
    fn a_task_worktree_can_be_committed_diffed_merged_and_removed() {
        let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
        let sandbox = std::env::temp_dir().join(format!("harn-manage-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&sandbox);
        let root = sandbox.join("repo");
        fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
        let root = root
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonical: {error:?}"));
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
        let tree =
            add_worktree(&root, "task1").unwrap_or_else(|error| panic!("worktree: {error:?}"));
        assert_eq!(tree.path.parent(), root.parent());
        fs::write(tree.path.join("note.txt"), "hello")
            .unwrap_or_else(|error| panic!("write: {error:?}"));
        let committed =
            commit_worktree(&root, &tree.path, &tree.branch, "harn sub-agent task1", &[])
                .unwrap_or_else(|error| panic!("commit: {error:?}"));
        assert!(committed);
        let listed = list_rows(&root).unwrap_or_else(|error| panic!("list: {error:?}"));
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].branch, "harn/task1");
        assert!(!listed[0].base_ref.is_empty());
        let diff =
            diff_text(&root, &tree.branch, None).unwrap_or_else(|error| panic!("diff: {error:?}"));
        assert!(diff.contains("note.txt"), "{diff}");
        merge_branch(&root, &tree.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
        assert_eq!(
            fs::read_to_string(root.join("note.txt"))
                .unwrap_or_else(|error| panic!("note: {error:?}")),
            "hello"
        );
        remove_task(&root, &tree.branch, false).unwrap_or_else(|error| panic!("remove: {error:?}"));
        assert!(!tree.path.exists());
        assert!(
            list_rows(&root)
                .unwrap_or_else(|error| panic!("list after remove: {error:?}"))
                .is_empty()
        );
        assert!(remove_task(&root, "main", false).is_err());
        assert!(remove_task(&root, "harn/../other", false).is_err());
        let _ = fs::remove_dir_all(&sandbox);
    }

    struct QuietCompleter;

    impl crate::turns::Completer for QuietCompleter {
        fn complete<'a>(
            &'a self,
            _request: crate::turns::CompletionRequest<'a>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async {
                Ok(crate::turns::ModelReply {
                    text: "ok".to_string(),
                    usage: None,
                })
            })
        }
    }

    async fn manage_fixture(
        branch: &str,
    ) -> (
        PathBuf,
        PathBuf,
        std::sync::Arc<crate::plugins::agents::coordinator::AgentCoordinator>,
        String,
        super::ManageWorktrees,
        std::sync::Arc<crate::turns::ConversationManager>,
    ) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sandbox = std::env::temp_dir().join(format!(
            "harn-manage-merge-{}-{stamp}-{branch}",
            std::process::id()
        ));
        let repo = sandbox.join("repo");
        let sessions = sandbox.join("sessions");
        let _ = fs::remove_dir_all(&sandbox);
        fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
        fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
        let repo = repo
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonical: {error:?}"));
        git(&repo, &["init", "-q", "-b", branch]);
        git(
            &repo,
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
        let coordinator =
            crate::plugins::agents::coordinator::AgentCoordinator::new(sessions.clone());
        coordinator
            .configure(
                crate::config::CoordinationMode::Orchestrate,
                crate::config::SwarmLimits::default(),
                repo.clone(),
            )
            .await;
        let initial =
            crate::plugins::sessions::Conversation::disk(&sessions, &repo.to_string_lossy());
        let manager = std::sync::Arc::new(
            crate::turns::ConversationManager::new(crate::turns::ConversationManagerConfig {
                root: sessions.clone(),
                cwd: repo.to_string_lossy().into_owned(),
                completer: std::sync::Arc::new(QuietCompleter),
                plugins: Vec::new(),
                model: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
                thinking: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
                initial: Some(std::sync::Arc::new(std::sync::Mutex::new(initial))),
                approval_policy: std::sync::Arc::new(
                    crate::turns::ApprovalPolicy::allow_all(&repo).skipping_approvals(),
                ),
                agent_coordinator: Some(std::sync::Arc::clone(&coordinator)),
                max_tool_rounds: 4,
                tool_loop_rounds: 4,
                host_bins: harn_sandbox::HostBins::none(),
                shell_host: false,
                context_windows: crate::turns::ContextWindows::new(),
                coordination: crate::config::CoordinationMode::Orchestrate,
                swarm: crate::config::SwarmLimits::default(),
                delegate_client: false,
            })
            .await
            .unwrap_or_else(|error| panic!("manager: {error:?}")),
        );
        coordinator
            .set_manager(std::sync::Arc::downgrade(&manager))
            .await;
        let hub = manager
            .create_with_client(
                crate::plugins::sessions::ConversationVisibility::User,
                crate::plugins::sessions::ConversationOrigin::User,
                Some(repo.clone()),
                crate::turns::ClientOffer::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("parent: {error:?}"));
        let parent = hub.conversation_id();
        let tool = super::ManageWorktrees::new(std::sync::Arc::clone(&coordinator), parent.clone());
        (sandbox, repo, coordinator, parent, tool, manager)
    }

    fn seed_open_task(
        sessions: &std::path::Path,
        parent: &str,
        task_id: &str,
        status: crate::plugins::agents::swarm::TaskStatus,
    ) {
        let brief = crate::plugins::agents::swarm::parse_brief(&serde_json::json!({
            "label": "Implement",
            "role": "implementer",
            "objective": "Change a file.",
            "context": "Use the known task facts.",
            "scope": ["."],
            "output_format": "Diff",
            "definition_of_done": "Tests pass"
        }))
        .unwrap_or_else(|error| panic!("brief: {error:?}"));
        let mut run = crate::plugins::agents::swarm::new_run("run-1".to_string(), "fix");
        let mut task = crate::plugins::agents::swarm::new_task(task_id.to_string(), brief);
        task.status = status;
        task.branch = format!("harn/{task_id}");
        run.tasks.push(task);
        let dir = crate::plugins::agents::swarm::run_dir(sessions, parent, "run-1");
        crate::plugins::agents::swarm::save_run(&dir, &run)
            .unwrap_or_else(|error| panic!("save: {error:?}"));
        crate::plugins::agents::swarm::set_open_run(sessions, parent, "run-1")
            .unwrap_or_else(|error| panic!("open: {error:?}"));
    }

    #[tokio::test]
    async fn merge_returns_ok_false_for_an_unverified_branch() {
        let (sandbox, _repo, coordinator, parent, tool, _manager) = manage_fixture("dev").await;
        seed_open_task(
            &coordinator_root(&sandbox),
            &parent,
            "task-impl",
            crate::plugins::agents::swarm::TaskStatus::AwaitingVerify,
        );
        let merged = tool
            .call(serde_json::json!({"action": "merge", "branch": "harn/task-impl"}))
            .await
            .unwrap_or_else(|error| panic!("merge json: {error:?}"));
        assert_eq!(merged["ok"], false);
        assert!(
            merged["error"]
                .as_str()
                .unwrap_or("")
                .contains("not verified"),
            "{merged}"
        );
        let _ = coordinator;
        let _ = fs::remove_dir_all(&sandbox);
    }

    fn coordinator_root(sandbox: &std::path::Path) -> PathBuf {
        sandbox.join("sessions")
    }

    #[tokio::test]
    async fn merge_returns_ok_false_when_git_merge_fails() {
        let (sandbox, _repo, _coordinator, parent, tool, _manager) = manage_fixture("dev").await;
        seed_open_task(
            &coordinator_root(&sandbox),
            &parent,
            "missing",
            crate::plugins::agents::swarm::TaskStatus::Verified,
        );
        let merged = tool
            .call(serde_json::json!({"action": "merge", "branch": "harn/missing"}))
            .await
            .unwrap_or_else(|error| panic!("failed merge stays data: {error:?}"));
        assert_eq!(merged["ok"], false);
        assert!(merged.get("error").is_some(), "{merged}");
        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn cleanup_merged_worktree_removes_clean_branch_and_keeps_dirty_one() {
        let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
        let sandbox =
            std::env::temp_dir().join(format!("harn-manage-clean-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&sandbox);
        let root = sandbox.join("repo");
        fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
        let root = root
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonical: {error:?}"));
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
        let clean =
            add_worktree(&root, "clean1").unwrap_or_else(|error| panic!("clean wt: {error:?}"));
        fs::write(clean.path.join("a.txt"), "ok")
            .unwrap_or_else(|error| panic!("write: {error:?}"));
        commit_worktree(&root, &clean.path, &clean.branch, "harn: clean", &[])
            .unwrap_or_else(|error| panic!("commit: {error:?}"));
        merge_branch(&root, &clean.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
        assert!(
            super::cleanup_merged_worktree(&root, &clean.branch)
                .unwrap_or_else(|error| panic!("cleanup: {error:?}"))
        );
        assert!(!clean.path.exists());
        assert!(!crate::plugins::agents::swarm::branch_exists(
            &root,
            &clean.branch
        ));
        assert!(crate::plugins::agents::swarm::read_base(&root, "clean1").is_empty());

        let dirty =
            add_worktree(&root, "dirty1").unwrap_or_else(|error| panic!("dirty wt: {error:?}"));
        fs::write(dirty.path.join("b.txt"), "saved")
            .unwrap_or_else(|error| panic!("write: {error:?}"));
        commit_worktree(&root, &dirty.path, &dirty.branch, "harn: dirty", &[])
            .unwrap_or_else(|error| panic!("commit: {error:?}"));
        merge_branch(&root, &dirty.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
        fs::write(dirty.path.join("uncommitted.txt"), "keep")
            .unwrap_or_else(|error| panic!("uncommitted: {error:?}"));
        assert!(
            !super::cleanup_merged_worktree(&root, &dirty.branch)
                .unwrap_or_else(|error| panic!("skip dirty: {error:?}"))
        );
        assert!(dirty.path.exists());
        assert!(crate::plugins::agents::swarm::branch_exists(
            &root,
            &dirty.branch
        ));

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn remove_many_continues_past_missing_and_reports_errors() {
        let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
        let sandbox =
            std::env::temp_dir().join(format!("harn-manage-many-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&sandbox);
        let root = sandbox.join("repo");
        fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
        let root = root
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonical: {error:?}"));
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
        let merged = add_worktree(&root, "ok1").unwrap_or_else(|error| panic!("ok wt: {error:?}"));
        fs::write(merged.path.join("ok.txt"), "ok")
            .unwrap_or_else(|error| panic!("write: {error:?}"));
        commit_worktree(&root, &merged.path, &merged.branch, "harn: ok", &[])
            .unwrap_or_else(|error| panic!("commit: {error:?}"));
        merge_branch(&root, &merged.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));

        let report = super::remove_many(
            &root,
            &[
                "harn/never-existed".to_string(),
                "main".to_string(),
                merged.branch.clone(),
            ],
            false,
        )
        .unwrap_or_else(|error| panic!("report: {error:?}"));
        assert_eq!(report.skipped, vec!["harn/never-existed".to_string()]);
        assert_eq!(report.removed, vec![merged.branch]);
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert_eq!(report.errors[0]["branch"], "main");
        assert!(!merged.path.exists());
        let _ = fs::remove_dir_all(&sandbox);
    }
}
