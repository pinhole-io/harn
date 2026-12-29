use super::child_git::{read_run_base, require_git_root, write_base, write_run_base};
use super::coding_settle::repo_slug;
use super::*;

/// Parent directory and directory-name prefix for sibling task worktrees of `repo`.
pub(crate) fn worktree_prefix(repo: &Path) -> Result<(PathBuf, String), String> {
    let canonical = fs::canonicalize(repo).map_err(|_| "workspace is missing".to_string())?;
    let parent = canonical
        .parent()
        .ok_or_else(|| "workspace has no parent directory".to_string())?
        .to_path_buf();
    let slug = repo_slug(&canonical);
    Ok((parent, format!(".harn-wt-{slug}-")))
}

/// Sibling worktree path `<repo-parent>/.harn-wt-<repo-slug>-<task_id>`.
pub(in super::super) fn worktree_path(repo: &Path, task_id: &str) -> Result<PathBuf, String> {
    if !safe_task(task_id) {
        return Err("refusing a protected branch".to_string());
    }
    let (parent, prefix) = worktree_prefix(repo)?;
    Ok(parent.join(format!("{prefix}{task_id}")))
}

#[cfg(test)]
pub(crate) fn add_worktree(repo: &Path, task_id: &str) -> Result<Worktree, String> {
    add_worktree_with_deps(repo, task_id, &[])
}

/// Create an isolated worktree for `task_id` and seed it with any unmerged `dep_branches`.
///
/// The recorded task base is set to the post-seed `HEAD` so diffs show only this task's work.
pub(crate) fn add_worktree_with_deps(
    repo: &Path,
    task_id: &str,
    dep_branches: &[String],
) -> Result<Worktree, String> {
    require_git_root(repo)?;
    if !safe_task(task_id) {
        return Err("refusing a protected branch".to_string());
    }
    let branch = format!("harn/{task_id}");
    if protected_branch(&branch) {
        return Err("refusing a protected branch".to_string());
    }
    let path = worktree_path(repo, task_id)?;
    static WORKTREE_ADD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = WORKTREE_ADD_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if path.join(".git").exists() {
        return Ok(Worktree { path, branch });
    }
    let head = head_sha(repo)?;
    let output = host_git(repo)
        .args(["worktree", "add", "-b"])
        .arg(&branch)
        .arg(&path)
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(git_error_message("git worktree add failed", &output.stderr));
    }
    let mut seeded = false;
    for dep in dep_branches {
        let valid_dep = dep
            .strip_prefix("harn/")
            .or_else(|| dep.strip_prefix("mancer/"))
            .is_some_and(safe_task);
        if !valid_dep || protected_branch(dep) || !branch_exists(repo, dep) {
            continue;
        }
        if is_ancestor(&path, dep, "HEAD") {
            continue;
        }
        let merge = host_git(&path)
            .args([
                "-c",
                "commit.gpgsign=false",
                "merge",
                "--no-ff",
                "--no-edit",
                "--",
            ])
            .arg(dep)
            .output()
            .map_err(|err| err.to_string());
        let merge_err = match merge {
            Ok(out) if out.status.success() => {
                seeded = true;
                None
            }
            Ok(out) => {
                let in_merge = host_git(&path)
                    .args(["rev-parse", "-q", "--verify", "MERGE_HEAD"])
                    .output()
                    .is_ok_and(|check| check.status.success());
                if in_merge {
                    let _ = host_git(&path).args(["merge", "--abort"]).status();
                    Some(format!(
                        "dependency merge conflict with {dep}; merge aborted"
                    ))
                } else {
                    Some(git_error_message(
                        &format!("dependency merge failed for {dep}"),
                        &out.stderr,
                    ))
                }
            }
            Err(err) => Some(format!("dependency merge failed for {dep}: {err}")),
        };
        if let Some(err) = merge_err {
            let _ = host_git(repo)
                .args(["worktree", "remove", "--force"])
                .arg(&path)
                .output();
            let _ = host_git(repo).args(["branch", "-D", &branch]).output();
            remove_base(repo, task_id);
            return Err(err);
        }
    }
    let base_sha = if seeded {
        head_sha(&path).unwrap_or_else(|_| head.clone())
    } else {
        head.clone()
    };
    write_base(repo, task_id, &base_sha)?;
    if read_run_base(repo).is_empty() {
        write_run_base(repo, &head)?;
    }
    Ok(Worktree { path, branch })
}

pub(super) fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    host_git(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub(in super::super) fn safe_task(task: &str) -> bool {
    !task.is_empty()
        && task
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

pub(super) fn head_sha(repo: &Path) -> Result<String, String> {
    let output = host_git(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        if repository_has_no_commits(repo) {
            return Err("repository has no commits".to_string());
        }
        return Err("git could not read HEAD".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(super) fn repository_has_no_commits(repo: &Path) -> bool {
    let inside = host_git(repo)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output();
    let Ok(inside) = inside else {
        return false;
    };
    if !inside.status.success() {
        return false;
    }
    let verified = host_git(repo)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output();
    matches!(verified, Ok(output) if !output.status.success())
}

/// Comparison base for a task branch.
///
/// A worktree created after a merge starts at the merged `HEAD`, so the
/// recorded task base equals the branch tip. In that case use the run base.
pub(crate) fn worktree_diff_base(repo: &Path, branch: &str) -> String {
    let recorded = branch
        .strip_prefix("harn/")
        .map(|task| read_base(repo, task))
        .filter(|sha| !sha.is_empty())
        .unwrap_or_else(|| "HEAD".to_string());
    if branch_exists(repo, branch) && range_is_empty(repo, &recorded, branch) {
        let run_base = read_run_base(repo);
        if !run_base.is_empty() && run_base != recorded {
            return run_base;
        }
    }
    recorded
}

pub(super) fn range_is_empty(repo: &Path, base: &str, branch: &str) -> bool {
    host_git(repo)
        .args([
            "-c",
            "diff.external=",
            "diff",
            "--no-ext-diff",
            "--quiet",
            &format!("{base}..{branch}"),
        ])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
