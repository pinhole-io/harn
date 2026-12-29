use super::*;

impl DispatcherCoordinator {
    pub(super) async fn drive_one_shot(&self, job_id: &str, prompt: &str, label: &str) -> ShotEnd {
        let parent = crate::turns::tool_parent();
        let manager = match self
            .manager
            .lock()
            .await
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            Some(manager) => manager,
            None => {
                return ShotEnd::Failed {
                    conversation_id: None,
                    message: DispatchError::Unavailable.message().to_string(),
                };
            }
        };
        let runtime = match manager
            .create_with_origin(ConversationVisibility::User, ConversationOrigin::Dispatcher)
            .await
        {
            Ok(runtime) => runtime,
            Err(_) => {
                return ShotEnd::Failed {
                    conversation_id: None,
                    message: DispatchError::Unavailable.message().to_string(),
                };
            }
        };
        let (conversation_id, _) = runtime.session_ids().await;
        if conversation_id.is_empty() {
            return ShotEnd::Failed {
                conversation_id: None,
                message: DispatchError::Unavailable.message().to_string(),
            };
        }
        self.note_lua_conversation(job_id, &conversation_id);
        let mut subscription = runtime.subscribe(0).await;
        let command_id = command_id();
        let command = harn_protocol::unattended_submit_command(&command_id, prompt, "dispatcher");
        match runtime.handle(command).await {
            CommandOutcome::Ack(ack) if ack.accepted => {}
            CommandOutcome::Ack(_) | CommandOutcome::BadRequest(_) => {
                let message = DispatchError::Unavailable.message().to_string();
                runtime.store_error(&command_id, &message).await;
                return ShotEnd::Failed {
                    conversation_id: Some(conversation_id),
                    message,
                };
            }
        }
        let replay = std::mem::take(&mut subscription.replay);
        let mut index = 0;
        loop {
            let event = if index < replay.len() {
                let event = replay[index].clone();
                index += 1;
                event
            } else {
                tokio::select! {
                    () = self.shutdown.cancelled() => {
                        runtime.cancel_active().await;
                        return ShotEnd::Failed {
                            conversation_id: Some(conversation_id),
                            message: "dispatch interrupted by shutdown".to_string(),
                        };
                    }
                    event = subscription.live.recv() => match event {
                        Ok(event) => event,
                        Err(_) => {
                            let message = "child event stream ended".to_string();
                            runtime.store_error(&command_id, &message).await;
                            return ShotEnd::Failed {
                                conversation_id: Some(conversation_id),
                                message,
                            };
                        }
                    }
                }
            };
            let Some(body) = event_body(&event.frame) else {
                continue;
            };
            match body {
                v1::agent_event::Event::Assistant(reply) if reply.command_id == command_id => {
                    return ShotEnd::Reply {
                        conversation_id,
                        text: reply.text,
                    };
                }
                v1::agent_event::Event::Error(error) if error.command_id == command_id => {
                    return ShotEnd::Failed {
                        conversation_id: Some(conversation_id),
                        message: error.message,
                    };
                }
                v1::agent_event::Event::Tool(tool) if tool.command_id == command_id => {
                    self.mirror_tool(&manager, parent.as_ref(), job_id, label, &tool)
                        .await;
                }
                _ => {}
            }
        }
    }

    pub(super) async fn mirror_tool(
        &self,
        manager: &ConversationManager,
        parent: Option<&crate::turns::ToolParent>,
        job_id: &str,
        label: &str,
        tool: &v1::ToolEvent,
    ) {
        let Some(parent) = parent else {
            return;
        };
        let Ok(runtime) = manager.runtime(&parent.conversation_id).await else {
            return;
        };
        let Some(event) = mirrored_tool(&parent.command_id, job_id, label, tool) else {
            return;
        };
        runtime.publish_tool(event).await;
    }

    pub(super) async fn finish_one_shot(
        &self,
        id: &str,
        end: ShotEnd,
    ) -> Result<JobView, DispatchError> {
        let mut jobs = self.jobs.lock().await;
        let Some(previous) = jobs.get(id).cloned() else {
            return Err(DispatchError::NotFound);
        };
        if previous.status != JobStatus::Running {
            return Ok(previous.view());
        }
        let job = jobs.get_mut(id).ok_or(DispatchError::NotFound)?;
        job.updated_at_ms = now_ms();
        let reply = match end {
            ShotEnd::Reply {
                conversation_id,
                text,
            } => {
                job.last_conversation_id = Some(conversation_id);
                job.last_error = None;
                job.status = JobStatus::Completed;
                Some(text)
            }
            ShotEnd::Failed {
                conversation_id,
                message,
                ..
            } => {
                if conversation_id.is_some() {
                    job.last_conversation_id = conversation_id;
                }
                job.last_error = Some(crate::fault::sanitize(&message));
                job.status = JobStatus::Failed;
                None
            }
        };
        if let Err(error) = self.save(&jobs).await {
            jobs.insert(id.to_string(), previous);
            return Err(error);
        }
        let mut view = jobs.get(id).ok_or(DispatchError::Store)?.view();
        view.reply = reply;
        drop(jobs);
        self.changed.notify_one();
        Ok(view)
    }

    pub(crate) async fn list(&self) -> Result<Vec<JobView>, DispatchError> {
        if !self.started.load(Ordering::Acquire) {
            return Err(DispatchError::Unavailable);
        }
        Ok(self
            .jobs
            .lock()
            .await
            .values()
            .map(DispatchJob::view)
            .collect())
    }

    pub(crate) async fn pause(&self, id: &str) -> Result<JobView, DispatchError> {
        self.change_status(id, JobStatus::Paused).await
    }

    pub(crate) async fn resume(&self, id: &str) -> Result<JobView, DispatchError> {
        if !self.started.load(Ordering::Acquire) {
            return Err(DispatchError::Unavailable);
        }
        if !valid_id(id) {
            return Err(DispatchError::InvalidId);
        }
        let now = now_ms();
        let mut jobs = self.jobs.lock().await;
        let previous = jobs.get(id).cloned().ok_or(DispatchError::NotFound)?;
        if previous.status != JobStatus::Paused {
            return Err(DispatchError::InvalidState);
        }
        let job = jobs.get_mut(id).ok_or(DispatchError::NotFound)?;
        job.status = JobStatus::Scheduled;
        job.updated_at_ms = now;
        if job.next_run_at_ms.is_none_or(|next| next <= now) {
            job.next_run_at_ms = Some(now);
        }
        if let Err(error) = self.save(&jobs).await {
            jobs.insert(id.to_string(), previous);
            return Err(error);
        }
        let view = jobs.get(id).ok_or(DispatchError::Store)?.view();
        drop(jobs);
        self.changed.notify_one();
        Ok(view)
    }

    pub(crate) async fn cancel(&self, id: &str) -> Result<JobView, DispatchError> {
        if !self.started.load(Ordering::Acquire) {
            return Err(DispatchError::Unavailable);
        }
        if !valid_id(id) {
            return Err(DispatchError::InvalidId);
        }
        let mut jobs = self.jobs.lock().await;
        let removed = jobs.remove(id).ok_or(DispatchError::NotFound)?;
        if let Err(error) = self.save(&jobs).await {
            jobs.insert(id.to_string(), removed);
            return Err(error);
        }
        let view = removed.view();
        drop(jobs);
        self.changed.notify_one();
        Ok(view)
    }

    pub(super) async fn change_status(
        &self,
        id: &str,
        status: JobStatus,
    ) -> Result<JobView, DispatchError> {
        if !self.started.load(Ordering::Acquire) {
            return Err(DispatchError::Unavailable);
        }
        if !valid_id(id) {
            return Err(DispatchError::InvalidId);
        }
        let mut jobs = self.jobs.lock().await;
        let previous = jobs.get(id).cloned().ok_or(DispatchError::NotFound)?;
        if previous.status != JobStatus::Scheduled {
            return Err(DispatchError::InvalidState);
        }
        let job = jobs.get_mut(id).ok_or(DispatchError::NotFound)?;
        job.status = status;
        job.updated_at_ms = now_ms();
        if let Err(error) = self.save(&jobs).await {
            jobs.insert(id.to_string(), previous);
            return Err(error);
        }
        Ok(jobs.get(id).ok_or(DispatchError::Store)?.view())
    }

    pub(super) async fn run(self: Arc<Self>) {
        loop {
            let delay = self.next_delay().await;
            match delay {
                Some(delay) => {
                    tokio::select! {
                        () = self.shutdown.cancelled() => return,
                        () = self.changed.notified() => {}
                        () = tokio::time::sleep(delay) => {
                            if let Err(error) = self.fire_next().await {
                                tracing::warn!(error = error.message(), "dispatcher job failed");
                            }
                        }
                    }
                }
                None => {
                    tokio::select! {
                        () = self.shutdown.cancelled() => return,
                        () = self.changed.notified() => {}
                    }
                }
            }
        }
    }

    pub(super) async fn next_delay(&self) -> Option<Duration> {
        let now = now_ms();
        self.jobs
            .lock()
            .await
            .values()
            .filter(|job| job.status == JobStatus::Scheduled)
            .filter_map(|job| job.next_run_at_ms)
            .min()
            .map(|due| Duration::from_millis(due.saturating_sub(now)))
    }

    pub(super) async fn fire_next(&self) -> Result<(), DispatchError> {
        let Some(due) = self.claim_due(now_ms()).await? else {
            return Ok(());
        };
        let result = self.start_conversation(&due.id, &due.prompt).await;
        self.finish(&due.id, result).await
    }
}
