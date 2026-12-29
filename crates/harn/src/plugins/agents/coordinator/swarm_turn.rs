use super::enqueue::RecordedSwarm;
use super::ready::branch_has_open_writer;
use super::*;

impl AgentCoordinator {
    /// Open swarm run id for `parent_id`, if one is recorded.
    pub(crate) fn open_swarm_run_id(&self, parent_id: &str) -> Option<String> {
        open_run_id(&self.root, parent_id)
    }

    /// True when `branch` belongs to a task in the open run that is not verified.
    pub(crate) async fn branch_unverified_in_open_run(
        &self,
        parent_id: &str,
        branch: &str,
    ) -> bool {
        let Some(task_id) = branch.strip_prefix("harn/") else {
            return false;
        };
        let _guard = self.runs.lock().await;
        let Some(run_id) = open_run_id(&self.root, parent_id) else {
            return false;
        };
        let Some(run) = load_run(&run_dir(&self.root, parent_id, &run_id)) else {
            return false;
        };
        run.tasks.iter().any(|task| {
            (task.branch == branch || task.id == task_id) && task.status != TaskStatus::Verified
        })
    }

    pub(crate) fn policy_slot(&self) -> Arc<std::sync::RwLock<harn_lua::PolicySpec>> {
        Arc::clone(&self.lua_policy)
    }

    pub(crate) fn lua_policy(&self) -> harn_lua::PolicySpec {
        match self.lua_policy.read() {
            Ok(policy) => policy.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub(crate) fn identity(&self) -> Option<String> {
        self.lua_policy().identity
    }

    /// Mark agents left running by a dead server as interrupted.
    ///
    /// Catalog builds and tests also construct a coordinator. Recovery stays
    /// on the server boot path so those builds cannot stop a live agent.
    pub(crate) fn recover_interrupted(&self) {
        recover_records(&self.root);
    }

    pub(crate) async fn configure(
        &self,
        mode: CoordinationMode,
        limits: SwarmLimits,
        workspace: PathBuf,
    ) {
        let cap = limits.max_parallel_agents;
        *self.settings.lock().await = SwarmSettings {
            mode,
            limits,
            workspace,
        };
        self.mode_flag.store(mode_flag(mode), Ordering::Release);
        self.cap_flag.store(cap, Ordering::Release);
        *self.server_slots.lock().await = server_slots(cap);
    }

    pub(crate) async fn orchestrates(&self) -> bool {
        self.settings.lock().await.mode == CoordinationMode::Orchestrate
    }

    /// Mode for the tool schema. `spec` cannot wait on the settings lock.
    pub(crate) fn orchestrates_now(&self) -> bool {
        self.mode_flag.load(Ordering::Acquire) == ORCHESTRATE_MODE
    }

    /// Cap for the tool schema. `spec` cannot wait on the settings lock.
    pub(crate) fn parallel_cap_now(&self) -> usize {
        self.cap_flag.load(Ordering::Acquire) as usize
    }

    pub(crate) async fn parallel_cap(&self) -> usize {
        self.settings.lock().await.limits.max_parallel_agents as usize
    }

    /// Load the open run and take the lease. A live lease leaves the run alone.
    pub(crate) async fn begin_turn(
        self: &Arc<Self>,
        parent_id: &str,
        owner: &str,
        request: &str,
    ) -> Result<String, &'static str> {
        self.set_review_closed(parent_id, false);
        let (resume, run_id, mut run) = {
            let _guard = self.runs.lock().await;
            let (run_id, run) = self.open_or_create(parent_id, request)?;
            let resume = run.status == swarm::RunStatus::Active && !finished(&run);
            let (run_id, run) = if resume {
                (run_id, run)
            } else {
                self.fresh_run(parent_id, request)?
            };
            let dir = run_dir(&self.root, parent_id, &run_id);
            take_lease(&dir, owner)?;
            (resume, run_id, run)
        };
        if !resume {
            let workspace = self.conversation_workspace(parent_id).await;
            let _ = swarm::record_run_base(&workspace);
        }
        if let Some(reason) = budget_block(&run, &self.settings.lock().await.limits) {
            let dir = run_dir(&self.root, parent_id, &run_id);
            run.status = swarm::RunStatus::Stopped;
            run.report = format!("Stopped: {reason}.");
            save_run(&dir, &run)?;
            let _ = append_log(
                &dir,
                &format!(r#"{{"event":"stopped","reason":"{reason}"}}"#),
            );
        }
        Ok(summary(&run))
    }

    pub(crate) async fn end_turn(&self, parent_id: &str, owner: &str) {
        self.set_review_closed(parent_id, false);
        let Some(run_id) = open_run_id(&self.root, parent_id) else {
            return;
        };
        release_lease(&run_dir(&self.root, parent_id, &run_id), owner);
    }

    pub(crate) async fn log_text(&self, parent_id: &str) -> String {
        let Some(run_id) = open_run_id(&self.root, parent_id) else {
            return String::new();
        };
        read_log(&run_dir(&self.root, parent_id, &run_id))
    }

    /// Mermaid flowchart for the open swarm run. No open run is the header only.
    pub(crate) async fn graph_text(&self, parent_id: &str) -> String {
        let Some(run_id) = open_run_id(&self.root, parent_id) else {
            return "flowchart TD".to_string();
        };
        match load_run(&run_dir(&self.root, parent_id, &run_id)) {
            Some(run) => dag_mermaid(&run),
            None => "flowchart TD".to_string(),
        }
    }

    pub(crate) async fn set_manager(&self, manager: Weak<ConversationManager>) {
        *self.manager.lock().await = Some(manager);
    }

    pub(super) async fn note_swarm(
        self: &Arc<Self>,
        parent_id: &str,
        task_id: &str,
        report: Option<ChildReport>,
        outcome: ChildOutcome,
        error: &str,
    ) {
        let workspace = self.conversation_workspace(parent_id).await;
        let commit_error = {
            let pending = {
                let _guard = self.runs.lock().await;
                let Some(run_id) = open_run_id(&self.root, parent_id) else {
                    return;
                };
                let Some(run) = load_run(&run_dir(&self.root, parent_id, &run_id)) else {
                    return;
                };
                let wants_commit = outcome == ChildOutcome::Completed && report.is_some();
                let task = run
                    .tasks
                    .iter()
                    .find(|task| task.id == task_id)
                    .filter(|task| {
                        wants_commit
                            && task.brief.role.spec().awaits_verify
                            && task.brief.worktree == swarm::WorktreeMode::Isolated
                            && !task.branch.is_empty()
                    });
                task.map(|task| {
                    (
                        workspace.clone(),
                        PathBuf::from(&task.worktree),
                        task.branch.clone(),
                        format!("harn: {}", task.brief.label),
                        task.brief.scope.clone(),
                    )
                })
            };
            if let Some((workspace, worktree, branch, message, scope)) = pending {
                launch::commit_worktree(workspace, worktree, branch, message, scope)
                    .await
                    .err()
            } else {
                None
            }
        };
        let Some(recorded) = self
            .record_swarm(parent_id, task_id, report, outcome, error, commit_error)
            .await
        else {
            return;
        };
        if recorded.stopped {
            for agent_id in recorded.stopped_agents {
                let _ = self.cancel(parent_id, &agent_id).await;
            }
            return;
        }
        for branch in recorded.branches {
            let _ = self
                .merge_verified(parent_id, &recorded.run_id, &branch)
                .await;
        }
        let _ = self.start_ready(parent_id, &recorded.run_id).await;
    }

    pub(super) async fn record_swarm(
        &self,
        parent_id: &str,
        task_id: &str,
        report: Option<ChildReport>,
        outcome: ChildOutcome,
        error: &str,
        commit_error: Option<String>,
    ) -> Option<RecordedSwarm> {
        let _guard = self.runs.lock().await;
        let run_id = open_run_id(&self.root, parent_id)?;
        let dir = run_dir(&self.root, parent_id, &run_id);
        let mut run = load_run(&dir)?;
        let limits = self.settings.lock().await.limits;
        let mut report = report.unwrap_or(ChildReport {
            outcome,
            text: error.to_string(),
            tools: Vec::new(),
            shell_ok: false,
            shell_failed: true,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 0,
            steps: 0,
        });
        if let Some(error) = commit_error {
            let _ = append_log(
                &dir,
                &format!(r#"{{"event":"commit_failed","task":"{task_id}","error":"{error}"}}"#),
            );
            report.outcome = ChildOutcome::Failed;
            report.shell_failed = true;
            report.last_shell_ok = false;
            report.shell_failures.clear();
            report.text = format!(
                "{}\nHarn could not commit the worktree: {error:?}",
                report.text
            );
        }
        let effect = apply_report(&mut run, task_id, &report, &limits);
        let _ = append_log(
            &dir,
            &format!(
                r#"{{"event":"result","task":"{task_id}","steps":{},"tokens":{}}}"#,
                report.steps, report.prompt_tokens
            ),
        );
        if let GateEffect::Stopped { reason } = &effect {
            let _ = append_log(
                &dir,
                &format!(r#"{{"event":"stopped","reason":"{reason}"}}"#),
            );
        }
        let stopped = run.status == swarm::RunStatus::Stopped;
        let stopped_agents = if stopped {
            let mut ids: Vec<String> = run
                .tasks
                .iter()
                .filter(|task| task.status == TaskStatus::Running && !task.agent_id.is_empty())
                .map(|task| task.agent_id.clone())
                .collect();
            ids.sort();
            ids.dedup();
            ids
        } else {
            Vec::new()
        };
        let branches = if stopped {
            Vec::new()
        } else {
            let mut branches: Vec<String> = run
                .tasks
                .iter()
                .filter(|task| {
                    task.brief.role.spec().awaits_verify
                        && task.status == TaskStatus::Verified
                        && !task.branch.is_empty()
                        && !run.merged.iter().any(|merged| merged == &task.branch)
                        && !branch_has_open_writer(&run, &task.branch)
                })
                .map(|task| task.branch.clone())
                .collect();
            branches.sort();
            branches.dedup();
            branches
        };
        let _ = save_run(&dir, &run);
        Some(RecordedSwarm {
            run_id,
            branches,
            stopped,
            stopped_agents,
        })
    }
}
