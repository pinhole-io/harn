use super::enqueue::MergeStop;
use super::ready::branch_has_open_writer;
use super::*;

impl AgentCoordinator {
    /// Close the review when `wave_ids` is a settled reviewer or tester wave.
    pub(crate) async fn close_review_wave(&self, parent_id: &str, wave_ids: &[String]) {
        let _guard = self.runs.lock().await;
        let Some(run_id) = open_run_id(&self.root, parent_id) else {
            return;
        };
        let Some(run) = load_run(&run_dir(&self.root, parent_id, &run_id)) else {
            return;
        };
        let wave: Vec<&swarm::SwarmTask> = run
            .tasks
            .iter()
            .filter(|task| wave_ids.contains(&task.id))
            .collect();
        if wave.is_empty() {
            return;
        }
        let has_review = wave
            .iter()
            .any(|task| matches!(task.brief.role, Role::Reviewer | Role::Tester));
        let has_implementer = wave.iter().any(|task| task.brief.role == Role::Implementer);
        let all_terminal = wave.iter().all(|task| task.status.terminal());
        if has_review && !has_implementer && all_terminal {
            self.set_review_closed(parent_id, true);
        }
    }

    pub(in super::super) async fn wave_snapshot(&self, parent_id: &str) -> Option<SwarmRun> {
        let _guard = self.runs.lock().await;
        let run_id = open_run_id(&self.root, parent_id)?;
        load_run(&run_dir(&self.root, parent_id, &run_id))
    }

    pub(in super::super) async fn ensure_started(self: &Arc<Self>, parent_id: &str) {
        let run_id = {
            let _guard = self.runs.lock().await;
            open_run_id(&self.root, parent_id)
        };
        if let Some(run_id) = run_id {
            let _ = self.start_ready(parent_id, &run_id).await;
        }
    }

    /// Commit each `WorktreeMode::Named(_)` worktree once per wave before verification.
    /// Returns the subset of `awaiting_ids` whose worktree commit succeeded (or did not need one).
    pub(in super::super) async fn commit_named_wave_worktrees(
        self: &Arc<Self>,
        parent_id: &str,
        awaiting_ids: &[String],
    ) -> Vec<String> {
        let _commit = self.named_commit.lock().await;
        let workspace = self.conversation_workspace(parent_id).await;
        let groups: Vec<NamedWaveGroup> = {
            let _guard = self.runs.lock().await;
            let Some(run_id) = open_run_id(&self.root, parent_id) else {
                return awaiting_ids.to_vec();
            };
            let Some(run) = load_run(&run_dir(&self.root, parent_id, &run_id)) else {
                return awaiting_ids.to_vec();
            };
            let mut grouped: Vec<NamedWaveGroup> = Vec::new();
            for impl_id in awaiting_ids {
                let Some(task) = run.tasks.iter().find(|task| {
                    task.id == *impl_id
                        && task.status == TaskStatus::AwaitingVerify
                        && matches!(task.brief.worktree, swarm::WorktreeMode::Named(_))
                        && !task.branch.is_empty()
                        && !task.worktree.is_empty()
                }) else {
                    continue;
                };
                if let Some(group) = grouped
                    .iter_mut()
                    .find(|group| group.worktree == task.worktree && group.branch == task.branch)
                {
                    group.ids.push(task.id.clone());
                    for scope in &task.brief.scope {
                        if !group.scopes.contains(scope) {
                            group.scopes.push(scope.clone());
                        }
                    }
                } else {
                    grouped.push(NamedWaveGroup {
                        worktree: task.worktree.clone(),
                        branch: task.branch.clone(),
                        ids: vec![task.id.clone()],
                        scopes: task.brief.scope.clone(),
                        label: task.brief.label.clone(),
                    });
                }
            }
            grouped
        };
        if groups.is_empty() {
            return awaiting_ids.to_vec();
        }
        let mut failed_ids = HashSet::new();
        let mut failed_errors: Vec<(Vec<String>, String)> = Vec::new();
        for group in groups {
            let message = if group.ids.len() == 1 {
                format!("harn: {}", group.label)
            } else {
                format!("harn: {} ({} tasks)", group.branch, group.ids.len())
            };
            if let Err(err) = launch::commit_worktree(
                workspace.clone(),
                PathBuf::from(&group.worktree),
                group.branch,
                message,
                group.scopes,
            )
            .await
            {
                for id in &group.ids {
                    failed_ids.insert(id.clone());
                }
                failed_errors.push((group.ids, err));
            }
        }
        if !failed_errors.is_empty() {
            let _guard = self.runs.lock().await;
            if let Some(run_id) = open_run_id(&self.root, parent_id) {
                let dir = run_dir(&self.root, parent_id, &run_id);
                if let Some(mut run) = load_run(&dir) {
                    for (ids, err) in &failed_errors {
                        for id in ids {
                            if let Some(task) = run.tasks.iter_mut().find(|task| task.id == *id) {
                                task.status = TaskStatus::Failed;
                                task.failure = format!("Harn could not commit the worktree: {err}");
                                let _ = append_log(
                                    &dir,
                                    &format!(
                                        r#"{{"event":"commit_failed","task":"{id}","error":"{err}"}}"#
                                    ),
                                );
                            }
                        }
                    }
                    swarm::fail_dependents_of_failed_tasks(&mut run);
                    let _ = save_run(&dir, &run);
                }
            }
        }
        awaiting_ids
            .iter()
            .filter(|id| !failed_ids.contains(*id))
            .cloned()
            .collect()
    }

    /// Merge verified branches from `task_ids` and collect `git diff --stat`.
    pub(in super::super) async fn integrate_wave(
        self: &Arc<Self>,
        parent_id: &str,
        task_ids: &[String],
    ) -> IntegrateOutcome {
        let workspace = self.conversation_workspace(parent_id).await;
        let Some((run_id, candidates, has_shared_verified)) = ({
            let _guard = self.runs.lock().await;
            let Some(run_id) = open_run_id(&self.root, parent_id) else {
                return IntegrateOutcome::default();
            };
            let Some(run) = load_run(&run_dir(&self.root, parent_id, &run_id)) else {
                return IntegrateOutcome::default();
            };
            let mut candidates = Vec::new();
            let mut seen = HashSet::new();
            let mut has_shared_verified = false;
            for task in &run.tasks {
                if !task_ids.is_empty() && !task_ids.contains(&task.id) {
                    continue;
                }
                if task.brief.role.spec().awaits_verify && task.status == TaskStatus::Verified {
                    if task.branch.is_empty() {
                        has_shared_verified = true;
                    } else if !branch_has_open_writer(&run, &task.branch)
                        && seen.insert(task.branch.clone())
                    {
                        candidates.push((
                            task.branch.clone(),
                            run.merged.iter().any(|merged| merged == &task.branch),
                        ));
                    }
                }
            }
            Some((run_id, candidates, has_shared_verified))
        }) else {
            return IntegrateOutcome::default();
        };

        let mut outcome = IntegrateOutcome::default();
        for (branch, already_merged) in candidates {
            if already_merged {
                outcome.merged.push((branch, String::new()));
                continue;
            }
            let repo = workspace.clone();
            let branch_for_stat = branch.clone();
            let stat = tokio::task::spawn_blocking(move || {
                swarm::branch_diff_stat(&repo, &branch_for_stat)
            })
            .await
            .unwrap_or_default();
            match self.merge_verified(parent_id, &run_id, &branch).await {
                Ok(created) => {
                    if outcome.integration_branch.is_none() {
                        outcome.integration_branch = created;
                    }
                    outcome.merged.push((branch, stat));
                }
                Err(MergeStop::Refused) => outcome.unapproved.push((branch, stat)),
                Err(MergeStop::Conflict(reason)) => outcome.conflicts.push((branch, reason)),
            }
        }
        if has_shared_verified {
            let repo = workspace.clone();
            outcome.shared_diff_stat =
                tokio::task::spawn_blocking(move || swarm::workspace_diff_stat(&repo))
                    .await
                    .unwrap_or_default();
        }
        if !outcome.merged.is_empty() && outcome.integration_branch.is_none() {
            let expected = swarm::integration_branch_name(&run_id);
            let repo = workspace.clone();
            let head = tokio::task::spawn_blocking(move || swarm::current_head_branch(&repo))
                .await
                .ok()
                .and_then(Result::ok);
            if head.as_deref() == Some(expected.as_str()) {
                outcome.integration_branch = Some(expected);
            }
        }
        outcome
    }

    /// Workspace of the parent conversation. The server workspace is the fallback.
    pub(crate) async fn conversation_workspace(&self, parent_id: &str) -> PathBuf {
        let fallback = self.settings.lock().await.workspace.clone();
        let Ok(manager) = self.manager().await else {
            return fallback;
        };
        let Ok(runtime) = manager.runtime(parent_id).await else {
            return fallback;
        };
        runtime.workspace_path().await.unwrap_or(fallback)
    }
}
