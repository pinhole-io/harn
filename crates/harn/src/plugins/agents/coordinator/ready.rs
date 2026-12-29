use super::judge::{prune_records, unique_id};
use super::*;

impl AgentCoordinator {
    pub(super) fn task_hit(&self, parent_id: &str, id: &str) -> Option<TaskHit> {
        let run_id = open_run_id(&self.root, parent_id)?;
        let run = load_run(&run_dir(&self.root, parent_id, &run_id))?;
        let run_open = matches!(run.status, swarm::RunStatus::Active);
        let task = run
            .tasks
            .iter()
            .filter(|task| task.id == id || task.brief.label == id)
            .find(|task| run_open && !task.status.terminal())
            .or_else(|| {
                run.tasks
                    .iter()
                    .find(|task| task.id == id || task.brief.label == id)
            })?;
        Some(TaskHit {
            agent_id: task.agent_id.clone(),
            open: run_open && !task.status.terminal(),
        })
    }

    pub(crate) async fn start_many(
        self: &Arc<Self>,
        parent_id: &str,
        tasks: Vec<AgentTask>,
    ) -> Result<Vec<AgentRecord>, &'static str> {
        let cap = self.parallel_cap().await;
        if tasks.is_empty() || tasks.len() > cap {
            return Err("spawn exceeds the parallel cap");
        }
        let mut labels = HashSet::with_capacity(tasks.len());
        for task in &tasks {
            validate_label(&task.label)?;
            validate_prompt(&task.prompt)?;
            if !labels.insert(task.label.as_str()) {
                return Err("agent labels must be unique");
            }
        }
        let records = load_records(&self.root, parent_id);
        if tasks.iter().any(|task| {
            records
                .iter()
                .any(|record| record.label == task.label && !record.state.terminal())
        }) {
            return Err("an agent with that label is already active");
        }
        let active = records
            .iter()
            .filter(|record| !record.state.terminal())
            .count();
        if active.saturating_add(tasks.len()) > cap {
            return Err("too many active agents for this conversation");
        }
        let manager = self.manager().await?;
        let parent_workspace = self.conversation_workspace(parent_id).await;
        let now = timestamp();
        let mut prepared = Vec::with_capacity(tasks.len());
        for task in tasks {
            let spec = self.allowed_child(parent_id, task.profile.spec()).await?;
            let (child_id, runtime) = manager
                .create_agent(
                    spec,
                    Some(parent_workspace.clone()),
                    Some(parent_workspace.clone()),
                )
                .await
                .map_err(|_| "agent runtime unavailable")?;
            let record = AgentRecord {
                id: unique_id(),
                parent_id: parent_id.to_string(),
                child_id,
                label: task.label,
                profile: task.profile,
                state: AgentState::Queued,
                run_number: 1,
                current_step: "queued".to_string(),
                result: String::new(),
                error: String::new(),
                created_at: now.clone(),
                updated_at: now.clone(),
                delivered: false,
            };
            prepared.push((record, runtime, task.prompt));
        }
        {
            let _guard = self.lock_records();
            let mut records = load_records(&self.root, parent_id);
            records.extend(prepared.iter().map(|(record, _, _)| record.clone()));
            prune_records(&mut records);
            save_records(&self.root, parent_id, &records)?;
        }
        for (record, runtime, prompt) in &prepared {
            self.launch_child(record.clone(), Arc::clone(runtime), prompt.clone(), None);
        }
        Ok(prepared.into_iter().map(|(record, _, _)| record).collect())
    }

    pub(crate) async fn resume(
        self: &Arc<Self>,
        parent_id: &str,
        id: &str,
        prompt: &str,
    ) -> Result<AgentRecord, &'static str> {
        validate_prompt(prompt)?;
        let id = self
            .resolve_record_id(parent_id, id)
            .ok_or("agent not found")?;
        let records = load_records(&self.root, parent_id);
        let index = records
            .iter()
            .position(|record| record.id == id)
            .ok_or("agent not found")?;
        if !records[index].state.terminal() {
            return Err("agent is still running");
        }
        if records
            .iter()
            .filter(|record| !record.state.terminal())
            .count()
            >= self.parallel_cap().await
        {
            return Err("too many active agents for this conversation");
        }
        let manager = self.manager().await?;
        let profile = records[index].profile;
        let runtime = manager
            .agent_runtime(&records[index].child_id, profile.spec())
            .await
            .map_err(|_| "agent runtime unavailable")?;
        let record = {
            let _guard = self.lock_records();
            let mut records = load_records(&self.root, parent_id);
            let Some(current) = records.iter_mut().find(|item| item.id == id) else {
                return Err("agent not found");
            };
            current.run_number = current.run_number.saturating_add(1);
            current.state = AgentState::Queued;
            current.current_step = "queued".to_string();
            current.result.clear();
            current.error.clear();
            current.delivered = false;
            current.updated_at = timestamp();
            let record = current.clone();
            save_records(&self.root, parent_id, &records)?;
            record
        };
        self.launch_child(record.clone(), runtime, prompt.to_string(), None);
        Ok(record)
    }

    pub(super) async fn start_ready(
        self: &Arc<Self>,
        parent_id: &str,
        run_id: &str,
    ) -> Result<(), &'static str> {
        let settings = self.settings.lock().await.clone();
        let workspace = self.conversation_workspace(parent_id).await;
        self.commit_before_judges(parent_id, run_id, settings.limits.max_parallel_agents)
            .await;
        let (dir, mut jobs, ids) = {
            let _guard = self.runs.lock().await;
            let dir = run_dir(&self.root, parent_id, run_id);
            let Some(mut run) = load_run(&dir) else {
                return Ok(());
            };
            let ids = ready_ids(&run, settings.limits.max_parallel_agents);
            if ids.is_empty() {
                save_run(&dir, &run)?;
                return Ok(());
            }
            let mut jobs = Vec::new();
            for id in &ids {
                let Some(task) = run.tasks.iter().find(|task| task.id == *id) else {
                    continue;
                };
                let spec = task.brief.role.spec();
                let (current_worktree, current_branch) = if !task.worktree.is_empty() {
                    (task.worktree.as_str(), task.branch.as_str())
                } else if let swarm::WorktreeMode::Named(slug) = &task.brief.worktree {
                    let target_branch = format!("harn/{slug}");
                    run.tasks
                        .iter()
                        .find(|other| other.branch == target_branch && !other.worktree.is_empty())
                        .map(|other| (other.worktree.as_str(), other.branch.as_str()))
                        .unwrap_or(("", ""))
                } else {
                    ("", "")
                };
                let placed = swarm::child_place(
                    &workspace,
                    task.brief.role,
                    &task.brief.scope,
                    &task.brief.worktree,
                    current_worktree,
                    current_branch,
                    &task.id,
                );
                jobs.push(LaunchJob {
                    task_id: task.id.clone(),
                    role: task.brief.role,
                    label: task.brief.label.clone(),
                    retries: task.retries,
                    prompt: child_prompt(&run, task, &self.lua_policy()),
                    spec,
                    repo: workspace.clone(),
                    worktree: placed.worktree,
                    branch: placed.branch,
                    worktree_key: placed.worktree_key,
                    inherited: inherited_worktree(&run, task.brief.role, &task.brief.depends_on),
                    dep_branches: dep_branches(&run, task),
                    needs_worktree: placed.needs_worktree,
                });
            }
            for id in &ids {
                if let Some(task) = run.tasks.iter_mut().find(|task| task.id == *id) {
                    task.status = TaskStatus::Running;
                }
            }
            save_run(&dir, &run)?;
            (dir, jobs, ids)
        };
        let manager = match self.manager().await {
            Ok(manager) => manager,
            Err(error) => {
                let _guard = self.runs.lock().await;
                let Some(mut run) = load_run(&dir) else {
                    return Err("swarm store unavailable");
                };
                return self.fail_unstarted(parent_id, run_id, &mut run, &ids, error);
            }
        };
        for job in &jobs {
            if let Err(error) = self.allowed_child(parent_id, job.spec).await {
                let _guard = self.runs.lock().await;
                let Some(mut run) = load_run(&dir) else {
                    return Err("swarm store unavailable");
                };
                return self.fail_unstarted(parent_id, run_id, &mut run, &ids, error);
            }
        }
        for job in &mut jobs {
            if matches!(job.role, Role::Reviewer | Role::Tester) {
                let branch = job
                    .inherited
                    .as_ref()
                    .map(|(_, branch)| branch.clone())
                    .filter(|branch| !branch.is_empty())
                    .or_else(|| (!job.branch.is_empty()).then(|| job.branch.clone()));
                let repo = job.repo.clone();
                let role = job.role;
                let diff = tokio::task::spawn_blocking(move || match branch {
                    Some(branch) => swarm::branch_diff_context(&repo, &branch, role),
                    None => swarm::workspace_diff_context(&repo, role),
                })
                .await
                .unwrap_or_default();
                if !diff.is_empty() {
                    job.prompt.push_str(&diff);
                }
            }
            job.prompt = swarm::bound_child_prompt(&job.prompt);
        }
        let prepared = match launch::prepare(&manager, jobs).await {
            Ok(prepared) => prepared,
            Err(error) => {
                let _guard = self.runs.lock().await;
                let Some(mut run) = load_run(&dir) else {
                    return Err("swarm store unavailable");
                };
                return self.fail_unstarted(parent_id, run_id, &mut run, &ids, &error);
            }
        };
        let _guard = self.runs.lock().await;
        let Some(mut run) = load_run(&dir) else {
            return Err("swarm store unavailable");
        };
        let now = timestamp();
        let mut staged = Vec::with_capacity(prepared.len());
        for item in prepared {
            let record = AgentRecord {
                id: unique_id(),
                parent_id: parent_id.to_string(),
                child_id: item.child_id,
                label: item.label,
                profile: match item.role {
                    Role::Explorer | Role::Reviewer => AgentProfile::Explorer,
                    Role::Generic | Role::Implementer | Role::Tester => AgentProfile::Generic,
                },
                state: AgentState::Queued,
                run_number: item.retries.saturating_add(1),
                current_step: "queued".to_string(),
                result: String::new(),
                error: String::new(),
                created_at: now.clone(),
                updated_at: now.clone(),
                delivered: false,
            };
            if item.role.spec().awaits_verify && !item.branch.is_empty() {
                // A later writer reopens a merged named branch for integration.
                run.merged.retain(|merged| merged != &item.branch);
            }
            if let Some(task) = run.tasks.iter_mut().find(|task| task.id == item.task_id) {
                task.status = TaskStatus::Running;
                task.agent_id = record.id.clone();
                task.worktree = item.workspace.display().to_string();
                task.branch = item.branch;
            }
            staged.push((item.task_id, record, item.runtime, item.prompt));
        }
        save_run(&dir, &run)?;
        {
            let _guard = self.lock_records();
            let mut records = load_records(&self.root, parent_id);
            records.extend(staged.iter().map(|(_, record, _, _)| record.clone()));
            prune_records(&mut records);
            save_records(&self.root, parent_id, &records)?;
        }
        for (task_id, record, runtime, prompt) in staged {
            let _ = append_log(
                &dir,
                &format!(
                    r#"{{"event":"start","task":"{task_id}","agent":"{}"}}"#,
                    record.id
                ),
            );
            self.launch_child(record, runtime, prompt, Some(task_id));
        }
        Ok(())
    }
}

/// True while an implementer of the named branch `branch` has unfinished work.
pub(super) fn branch_has_open_writer(run: &SwarmRun, branch: &str) -> bool {
    let Some(slug) = branch.strip_prefix("harn/") else {
        return false;
    };
    let mut writers = run.tasks.iter().filter(|task| {
        task.brief.role.spec().awaits_verify
            && matches!(&task.brief.worktree, swarm::WorktreeMode::Named(name) if name == slug)
    });
    let open = writers.clone().any(|task| match task.status {
        TaskStatus::Running | TaskStatus::AwaitingVerify => true,
        TaskStatus::Pending => task.branch == branch && swarm::deps_met(run, task),
        _ => false,
    });
    // A later writer that failed leaves unverified work on the branch.
    let last_failed = writers
        .rfind(|task| task.branch == branch)
        .is_some_and(|task| task.status != TaskStatus::Verified);
    open || last_failed
}

pub(super) fn inherited_worktree(
    run: &SwarmRun,
    role: Role,
    depends_on: &[String],
) -> Option<(PathBuf, String)> {
    // Only judges inspect an upstream worktree. Dependent implementers get isolated worktrees.
    if role.spec().awaits_verify {
        return None;
    }
    for id in depends_on {
        let Some(task) = run.tasks.iter().find(|task| swarm::names_task(task, id)) else {
            continue;
        };
        if !task.worktree.is_empty() {
            return Some((PathBuf::from(&task.worktree), task.branch.clone()));
        }
    }
    None
}

pub(super) fn dep_branches(run: &SwarmRun, task: &swarm::SwarmTask) -> Vec<String> {
    if !task.brief.role.spec().awaits_verify {
        return Vec::new();
    }
    let mut branches = Vec::new();
    for dep in &task.brief.depends_on {
        let Some(other) = run.tasks.iter().find(|other| swarm::names_task(other, dep)) else {
            continue;
        };
        if other.branch.is_empty()
            || run.merged.iter().any(|merged| merged == &other.branch)
            || branches.iter().any(|seen| seen == &other.branch)
        {
            continue;
        }
        branches.push(other.branch.clone());
    }
    branches
}
