use super::judge::find_record;
use super::*;

impl AgentCoordinator {
    /// The status of a swarm task that has no child record, such as a task
    /// that still waits on its dependencies.
    pub(in super::super) async fn unstarted_task_status(
        &self,
        parent_id: &str,
        id: &str,
    ) -> Option<serde_json::Value> {
        if !self.orchestrates().await {
            return None;
        }
        let run = self.wave_snapshot(parent_id).await?;
        let named = |task: &&swarm::SwarmTask| task.id == id || task.brief.label == id;
        let task = run
            .tasks
            .iter()
            .filter(named)
            .find(|task| !task.status.terminal())
            .or_else(|| run.tasks.iter().rev().find(named))?;
        Some(serde_json::json!({
            "id": task.id,
            "task_id": task.id,
            "label": task.brief.label,
            "role": task.brief.role.as_str(),
            "task_status": task.status.as_str(),
            "depends_on": task.brief.depends_on,
            "error": task.failure,
        }))
    }

    /// Map an agent id, a swarm task id, or a unique label to the record id.
    ///
    /// An open task with no record yet returns `None`. `wait` polls that case.
    pub(super) fn resolve_record_id(&self, parent_id: &str, id: &str) -> Option<String> {
        let records = load_records(&self.root, parent_id);
        if records.iter().any(|record| record.id == id) {
            return Some(id.to_string());
        }
        if let Some(hit) = self.task_hit(parent_id, id)
            && hit.open
        {
            if hit.agent_id.is_empty() {
                return None;
            }
            return Some(hit.agent_id);
        }
        if let Some(record) = records
            .iter()
            .rev()
            .find(|record| record.label == id && !record.state.terminal())
            .or_else(|| records.iter().rev().find(|record| record.label == id))
        {
            return Some(record.id.clone());
        }
        self.task_hit(parent_id, id)
            .filter(|hit| !hit.agent_id.is_empty())
            .map(|hit| hit.agent_id)
    }

    pub(crate) async fn cancel(
        &self,
        parent_id: &str,
        id: &str,
    ) -> Result<AgentRecord, &'static str> {
        let id = self
            .resolve_record_id(parent_id, id)
            .ok_or("agent not found")?;
        let result = {
            let _guard = self.lock_records();
            let mut records = load_records(&self.root, parent_id);
            let record = records
                .iter_mut()
                .find(|record| record.id == id)
                .ok_or("agent not found")?;
            if record.state.terminal() {
                return Ok(record.clone());
            }
            record.state = AgentState::Cancelling;
            record.current_step = "cancelling".to_string();
            record.updated_at = timestamp();
            let result = record.clone();
            save_records(&self.root, parent_id, &records)?;
            result
        };
        if let Some(handle) = self.active.lock().await.get(&id) {
            handle.cancel.cancel();
        }
        self.changed.notify_waiters();
        Ok(result)
    }

    pub(crate) async fn wait(
        &self,
        parent_id: &str,
        id: &str,
    ) -> Result<AgentRecord, &'static str> {
        loop {
            if let Some(resolved) = self.resolve_record_id(parent_id, id) {
                let record = find_record(&load_records(&self.root, parent_id), &resolved)?;
                if record.state.terminal() {
                    return Ok(record);
                }
            } else if !self
                .task_hit(parent_id, id)
                .is_some_and(|hit| hit.open && hit.agent_id.is_empty())
            {
                return Err("agent not found");
            }
            tokio::select! {
                _ = self.changed.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }

    pub(crate) async fn forward_input(&self, parent_id: &str, mut request: v1::InputRequest) {
        let Ok(manager) = self.manager().await else {
            return;
        };
        if let Ok(runtime) = manager.runtime(parent_id).await {
            let (_, command_id, _) = runtime.runtime_metadata().await;
            if !command_id.is_empty() {
                request.command_id = command_id;
            }
            runtime.publish_input_request(request).await;
        }
    }

    pub(crate) async fn answer(
        &self,
        parent_id: &str,
        agent_id: &str,
        request_id: &str,
        answer: Option<v1::answer_input::Answer>,
    ) -> Result<(), &'static str> {
        let record = self.status(parent_id, agent_id).await?;
        let manager = self.manager().await?;
        let runtime = manager
            .agent_runtime(&record.child_id, record.profile.spec())
            .await
            .map_err(|_| "agent runtime unavailable")?;
        runtime.answer_input(request_id, answer).await
    }

    pub(super) async fn waiting(&self, parent_id: &str, agent_id: &str) {
        let Ok(record) = self.status(parent_id, agent_id).await else {
            return;
        };
        self.update(
            &record,
            AgentState::WaitingForApproval,
            "waiting for approval",
            "",
            "",
        )
        .await;
    }

    pub(super) async fn mirror_tool(
        &self,
        parent_id: &str,
        agent_id: &str,
        label: &str,
        tool: &v1::ToolEvent,
    ) {
        if let Ok(manager) = self.manager().await
            && let Ok(runtime) = manager.runtime(parent_id).await
        {
            let (_, command_id, _) = runtime.runtime_metadata().await;
            if let Some(event) = parent_tool(&command_id, agent_id, label, tool) {
                runtime.publish_tool(event).await;
            }
        }
        self.tool_step(parent_id, agent_id, &short_tool_step(tool))
            .await;
    }

    pub(super) async fn tool_step(&self, parent_id: &str, agent_id: &str, tool: &str) {
        let Ok(record) = self.status(parent_id, agent_id).await else {
            return;
        };
        self.update(&record, AgentState::Running, tool, "", "")
            .await;
    }

    pub(super) fn fail_unstarted(
        &self,
        parent_id: &str,
        run_id: &str,
        run: &mut SwarmRun,
        ids: &[String],
        error: &str,
    ) -> Result<(), &'static str> {
        let detail = error.trim();
        let stored = if detail.is_empty() {
            "git worktree add failed"
        } else {
            detail
        };
        swarm::fail_unstarted(run, ids, stored);
        save_run(&run_dir(&self.root, parent_id, run_id), run)?;
        let reason: &'static str = match stored {
            "invalid profile" => "invalid profile",
            "workspace is not a git root" => "workspace is not a git root",
            "agent runtime unavailable" => "agent runtime unavailable",
            "agent manager unavailable" => "agent manager unavailable",
            "refusing a protected branch" => "refusing a protected branch",
            "worktree base cannot be saved" => "worktree base cannot be saved",
            "run base cannot be saved" => "run base cannot be saved",
            "repository has no commits" => "repository has no commits",
            "git could not read HEAD" => "git could not read HEAD",
            _ => {
                tracing::warn!(
                    parent = parent_id,
                    run = run_id,
                    reason = stored,
                    "swarm task failed to start"
                );
                "git worktree add failed"
            }
        };
        Err(reason)
    }

    /// Cancel all specified agents and wait until they reach a terminal state, up to `timeout`.
    pub(crate) async fn cancel_and_drain_agents(
        &self,
        parent_id: &str,
        agent_ids: &[String],
        timeout: Duration,
    ) {
        if agent_ids.is_empty() {
            return;
        }
        for id in agent_ids {
            if !id.is_empty() {
                let _ = self.cancel(parent_id, id).await;
            }
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let records = load_records(&self.root, parent_id);
            let all_terminal = agent_ids.iter().all(|id| {
                records
                    .iter()
                    .find(|record| record.id == *id)
                    .is_none_or(|record| record.state.terminal())
            });
            if all_terminal || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::select! {
                _ = self.changed.notified() => {}
                _ = tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(100))) => {}
            }
        }
    }

    pub(super) fn active_run_agent_ids(&self, parent_id: &str, run: &SwarmRun) -> Vec<String> {
        let records = load_records(&self.root, parent_id);
        let mut ids: Vec<String> = run
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Running && !task.agent_id.is_empty())
            .filter(|task| {
                records
                    .iter()
                    .find(|record| record.id == task.agent_id)
                    .is_some_and(|record| !record.state.terminal())
            })
            .map(|task| task.agent_id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Wait until every `task_id` in `task_ids` leaves `Running` and ready `Pending`.
    pub(in super::super) async fn wait_until_settled(
        &self,
        parent_id: &str,
        task_ids: &[String],
        cancel: &CancellationToken,
    ) -> Result<Option<SwarmRun>, ()> {
        const STOP_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
        if task_ids.is_empty() {
            return Ok(self.wave_snapshot(parent_id).await);
        }
        loop {
            if cancel.is_cancelled() || self.shutdown.is_cancelled() {
                if let Some(run) = self.wave_snapshot(parent_id).await {
                    let active = self.active_run_agent_ids(parent_id, &run);
                    self.cancel_and_drain_agents(parent_id, &active, STOP_DRAIN_TIMEOUT)
                        .await;
                }
                return Err(());
            }
            if let Some(run) = self.wave_snapshot(parent_id).await {
                if run.status != swarm::RunStatus::Active {
                    let active = self.active_run_agent_ids(parent_id, &run);
                    if !active.is_empty() {
                        self.cancel_and_drain_agents(parent_id, &active, STOP_DRAIN_TIMEOUT)
                            .await;
                        return Ok(Some(self.wave_snapshot(parent_id).await.unwrap_or(run)));
                    }
                    return Ok(Some(run));
                }
                let all_settled = task_ids.iter().all(|id| {
                    run.tasks
                        .iter()
                        .find(|task| task.id == *id)
                        .is_none_or(|task| match task.status {
                            TaskStatus::Running => false,
                            TaskStatus::Pending => !swarm::deps_met(&run, task),
                            _ => true,
                        })
                });
                if all_settled {
                    return Ok(Some(run));
                }
            } else {
                return Ok(None);
            }
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = self.shutdown.cancelled() => {}
                _ = self.changed.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }
}

pub(super) fn short_tool_step(tool: &v1::ToolEvent) -> String {
    let value = serde_json::from_str::<serde_json::Value>(&tool.arguments)
        .unwrap_or(serde_json::Value::Null);
    let detail = ["path", "command", "url", "pattern"]
        .into_iter()
        .find_map(|key| {
            let text = value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())?;
            let short = match key {
                "path" => std::path::Path::new(text)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or(text)
                    .to_string(),
                "command" => crate::acp::shell_summary(text),
                _ => text.to_string(),
            };
            (!short.is_empty()).then_some(short)
        });
    match detail {
        Some(detail) => format!("{} {detail}", tool.name),
        None => tool.name.clone(),
    }
}

pub(super) fn valid_parent_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.chars().all(|ch| ch.is_ascii_hexdigit())
}
