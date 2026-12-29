use super::enqueue::MergeStop;
use super::*;

impl AgentCoordinator {
    pub(super) async fn merge_verified(
        self: &Arc<Self>,
        parent_id: &str,
        run_id: &str,
        branch: &str,
    ) -> Result<Option<String>, MergeStop> {
        let workspace = self.conversation_workspace(parent_id).await;
        let approved = match self.manager().await {
            Ok(manager) => match manager.runtime(parent_id).await {
                Ok(runtime) => runtime.approve_merge(branch).await.unwrap_or(false),
                Err(_) => false,
            },
            Err(_) => false,
        };
        let dir = run_dir(&self.root, parent_id, run_id);
        if !approved {
            let _ = append_log(&dir, r#"{"event":"merge_refused"}"#);
            return Err(MergeStop::Refused);
        }
        let switched = {
            let repo = workspace.clone();
            let run = run_id.to_string();
            match tokio::task::spawn_blocking(move || swarm::ensure_integration_branch(&repo, &run))
                .await
            {
                Ok(result) => result,
                Err(_) => Err("git failed".to_string()),
            }
        };
        let integration_branch = match switched {
            Ok(branch) => branch,
            Err(error) => {
                let _ = append_log(
                    &dir,
                    &format!(
                        r#"{{"event":"merge_failed","error":"{}"}}"#,
                        error.replace('"', "'")
                    ),
                );
                return Err(MergeStop::Conflict(error));
            }
        };
        match launch::merge_branch(workspace.clone(), branch.to_string()).await {
            Ok(()) => {
                let branch_in_use = {
                    let _guard = self.runs.lock().await;
                    let mut in_use = false;
                    if let Some(mut run) = load_run(&dir) {
                        if !run.merged.iter().any(|merged| merged == branch) {
                            run.merged.push(branch.to_string());
                            let _ = save_run(&dir, &run);
                        }
                        let branch_tasks: Vec<(String, String, String)> = run
                            .tasks
                            .iter()
                            .filter(|task| task.branch == branch)
                            .map(|task| {
                                (
                                    task.id.clone(),
                                    task.brief.label.clone(),
                                    task.agent_id.clone(),
                                )
                            })
                            .collect();
                        in_use = run.tasks.iter().any(|task| {
                            matches!(task.status, TaskStatus::Pending | TaskStatus::Running)
                                && (task.branch == branch
                                    || task.brief.depends_on.iter().any(|dep| {
                                        branch_tasks.iter().any(|(id, label, agent_id)| {
                                            swarm::names_saved(id, label, agent_id, dep)
                                        })
                                    }))
                        });
                    }
                    in_use
                };
                let _ = append_log(
                    &dir,
                    &format!(r#"{{"event":"merged","branch":"{branch}"}}"#),
                );
                if !branch_in_use
                    && let Err(error) =
                        launch::cleanup_merged_worktree(workspace, branch.to_string()).await
                {
                    tracing::warn!(
                        parent = parent_id,
                        run = run_id,
                        branch,
                        error,
                        "failed to clean up merged worktree"
                    );
                }
                Ok(integration_branch)
            }
            Err(error) => {
                let _ = append_log(
                    &dir,
                    &format!(
                        r#"{{"event":"merge_failed","error":"{}"}}"#,
                        error.replace('"', "'")
                    ),
                );
                Err(MergeStop::Conflict(error))
            }
        }
    }

    pub(in super::super) async fn current_limits(&self) -> SwarmLimits {
        self.settings.lock().await.limits
    }

    pub(crate) async fn approve_merge_branch(
        &self,
        parent_id: &str,
        branch: &str,
    ) -> Result<bool, &'static str> {
        let runtime = self
            .manager()
            .await?
            .runtime(parent_id)
            .await
            .map_err(|_| "agent runtime unavailable")?;
        runtime.approve_merge(branch).await
    }

    pub(crate) async fn approve_remove(
        &self,
        parent_id: &str,
        detail: &str,
    ) -> Result<bool, &'static str> {
        let runtime = self
            .manager()
            .await?
            .runtime(parent_id)
            .await
            .map_err(|_| "agent runtime unavailable")?;
        runtime.approve_worktree(detail).await
    }

    pub(crate) fn group_branches(
        &self,
        parent_id: &str,
        group_id: Option<&str>,
    ) -> Result<Vec<String>, &'static str> {
        if let Some(id) = group_id
            && !id.chars().all(|ch| ch.is_ascii_alphanumeric())
        {
            return Err("unknown worktree group");
        }
        let run_id = match group_id {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => open_run_id(&self.root, parent_id).ok_or("no open worktree group")?,
        };
        let run =
            load_run(&run_dir(&self.root, parent_id, &run_id)).ok_or("swarm store unavailable")?;
        let mut branches: Vec<String> = run
            .tasks
            .into_iter()
            .map(|task| task.branch)
            .filter(|branch| !branch.is_empty())
            .collect();
        branches.sort();
        branches.dedup();
        Ok(branches)
    }

    pub(super) async fn manager(&self) -> Result<Arc<ConversationManager>, &'static str> {
        self.manager
            .lock()
            .await
            .as_ref()
            .and_then(Weak::upgrade)
            .ok_or("agent manager unavailable")
    }

    pub(super) async fn update(
        &self,
        record: &AgentRecord,
        state: AgentState,
        step: &str,
        result: &str,
        error: &str,
    ) {
        self.mutate(record, state, step, result, error).await;
    }

    pub(super) async fn finish(
        &self,
        record: &AgentRecord,
        state: AgentState,
        result: &str,
        error: &str,
    ) {
        self.mutate(record, state, "", result, error).await;
        self.active.lock().await.remove(&record.id);
        self.changed.notify_waiters();
    }

    pub(super) async fn mutate(
        &self,
        record: &AgentRecord,
        state: AgentState,
        step: &str,
        result: &str,
        error: &str,
    ) {
        let summary = {
            let _guard = self.lock_records();
            let mut records = load_records(&self.root, &record.parent_id);
            let summary =
                if let Some(current) = records.iter_mut().find(|item| item.id == record.id) {
                    current.state = state;
                    if !step.is_empty() {
                        current.current_step = bounded(step, 160);
                    }
                    current.result = result.to_string();
                    current.error = bounded(error, 512);
                    current.updated_at = timestamp();
                    Some(proto_summary(current))
                } else {
                    None
                };
            if summary.is_some() {
                let _ = save_records(&self.root, &record.parent_id, &records);
            }
            summary
        };
        if let Some(summary) = summary
            && let Some(manager) = self.manager.lock().await.as_ref().and_then(Weak::upgrade)
            && let Ok(runtime) = manager.runtime(&record.parent_id).await
        {
            runtime.publish_sub_agent_update(summary).await;
        }
        self.changed.notify_waiters();
    }
}
