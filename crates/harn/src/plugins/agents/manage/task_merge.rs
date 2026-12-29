use super::*;

pub(super) fn remove_task(repo: &Path, branch: &str, force: bool) -> Result<RemoveOutcome, String> {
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

pub(super) fn remove_many(
    repo: &Path,
    branches: &[String],
    force: bool,
) -> Result<RemoveReport, String> {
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

pub(super) fn task_of(branch: &str) -> Result<&str, String> {
    let Some(task) = branch.strip_prefix("harn/") else {
        return Err("refusing a branch outside a task worktree".to_string());
    };
    if !swarm::safe_task(task) || task == "main" || task == "master" {
        return Err("refusing a branch outside a task worktree".to_string());
    }
    Ok(task)
}

pub(super) fn task_path(repo: &Path, task: &str) -> Result<PathBuf, String> {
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

pub(super) fn safe_rev(rev: &str) -> bool {
    !rev.is_empty()
        && !rev.starts_with('-')
        && !rev.contains("..")
        && rev
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
}

pub(super) fn git_text(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = host_git(repo)
        .args(args)
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(swarm::git_error_message("git diff failed", &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(super) fn required_string<'a>(
    arguments: &'a Value,
    key: &str,
) -> Result<&'a str, ToolInvokeError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| refused("a worktree branch is required"))
}

pub(super) fn optional_string<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(super) fn refused(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("manage_worktrees".to_string()))
}

pub(super) async fn blocking<T, F>(workspace: PathBuf, work: F) -> Result<T, ToolInvokeError>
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
pub(super) async fn merge_approved(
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

pub(super) fn prepare_merge_target(repo: &Path, run_id: Option<&str>) -> Result<(), String> {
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
