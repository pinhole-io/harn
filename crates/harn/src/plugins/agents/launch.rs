//! Git and child-runtime work.
//!
//! These calls must not run while `AgentCoordinator` holds `runs`.
//! `git` runs on `spawn_blocking`.

use std::path::PathBuf;
use std::sync::Arc;

use crate::turns::{AgentSpec, ConversationManager, TurnHub};

use super::swarm::{self, Role, add_worktree_with_deps};

pub(super) struct LaunchJob {
    pub(super) task_id: String,
    pub(super) role: Role,
    pub(super) label: String,
    pub(super) retries: u32,
    pub(super) prompt: String,
    pub(super) spec: &'static AgentSpec,
    pub(super) repo: PathBuf,
    pub(super) worktree: String,
    pub(super) branch: String,
    pub(super) worktree_key: Option<String>,
    pub(super) inherited: Option<(PathBuf, String)>,
    pub(super) dep_branches: Vec<String>,
    pub(super) needs_worktree: bool,
}

pub(super) struct PreparedChild {
    pub(super) task_id: String,
    pub(super) child_id: String,
    pub(super) runtime: Arc<TurnHub>,
    pub(super) prompt: String,
    pub(super) workspace: PathBuf,
    pub(super) branch: String,
    pub(super) role: Role,
    pub(super) label: String,
    pub(super) retries: u32,
}

/// Add worktrees and child runtimes. The first failure stops the batch.
pub(super) async fn prepare(
    manager: &ConversationManager,
    jobs: Vec<LaunchJob>,
) -> Result<Vec<PreparedChild>, String> {
    let mut prepared = Vec::with_capacity(jobs.len());
    for job in jobs {
        let (workspace, branch) = place(&job).await?;
        let (child_id, runtime) = manager
            .create_agent(job.spec, Some(workspace.clone()), Some(job.repo.clone()))
            .await
            .map_err(|_| "agent runtime unavailable".to_string())?;
        prepared.push(PreparedChild {
            task_id: job.task_id,
            child_id,
            runtime,
            prompt: job.prompt,
            workspace,
            branch,
            role: job.role,
            label: job.label,
            retries: job.retries,
        });
    }
    Ok(prepared)
}

async fn place(job: &LaunchJob) -> Result<(PathBuf, String), String> {
    if !job.worktree.is_empty() {
        return Ok((PathBuf::from(&job.worktree), job.branch.clone()));
    }
    if let Some(found) = &job.inherited {
        return Ok(found.clone());
    }
    if !job.needs_worktree {
        return Ok((job.repo.clone(), String::new()));
    }
    let repo = job.repo.clone();
    let key = job
        .worktree_key
        .clone()
        .unwrap_or_else(|| job.task_id.clone());
    let dep_branches = job.dep_branches.clone();
    match tokio::task::spawn_blocking(move || add_worktree_with_deps(&repo, &key, &dep_branches))
        .await
    {
        Ok(Ok(tree)) => Ok((tree.path, tree.branch)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err("git worktree add failed".to_string()),
    }
}

/// Commit one implementer worktree. `git` does not run on the async worker.
pub(super) async fn commit_worktree(
    workspace: PathBuf,
    worktree: PathBuf,
    branch: String,
    message: String,
    scope: Vec<String>,
) -> Result<bool, String> {
    match tokio::task::spawn_blocking(move || {
        super::commit::commit_worktree(&workspace, &worktree, &branch, &message, &scope)
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err("commit failed".to_string()),
    }
}

/// Merge one branch. `git` does not run on the async worker.
pub(super) async fn cleanup_merged_worktree(
    workspace: PathBuf,
    branch: String,
) -> Result<bool, String> {
    match tokio::task::spawn_blocking(move || {
        super::manage::cleanup_merged_worktree(&workspace, &branch)
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err("worktree cleanup failed".to_string()),
    }
}

pub(super) async fn merge_branch(workspace: PathBuf, branch: String) -> Result<(), String> {
    match tokio::task::spawn_blocking(move || swarm::merge_branch(&workspace, &branch)).await {
        Ok(result) => result,
        Err(_) => Err("git merge failed".to_string()),
    }
}
