use super::*;

impl DispatcherCoordinator {
    /// Record a conversation started by a `lua-` job before its turn runs.
    pub(crate) fn note_lua_conversation(&self, job_id: &str, conversation_id: &str) {
        if !job_id.starts_with("lua-") || conversation_id.is_empty() {
            return;
        }
        let mut ids = self
            .lua_conversations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if ids.len() >= 1_024 && !ids.contains(conversation_id) {
            let Some(stale) = ids.iter().next().cloned() else {
                return;
            };
            ids.remove(&stale);
        }
        ids.insert(conversation_id.to_string());
    }

    /// `true` when `conversation_id` was started by a Lua automation.
    pub(crate) fn lua_conversation(&self, conversation_id: &str) -> bool {
        self.lua_conversations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(conversation_id)
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        manager: Weak<ConversationManager>,
    ) -> Result<(), DispatchError> {
        if self.started.load(Ordering::Acquire) {
            return Ok(());
        }
        let store = Arc::clone(&self.store);
        let loaded = tokio::task::spawn_blocking(move || store.load())
            .await
            .map_err(|_| DispatchError::Store)??;
        let now = now_ms();
        let mut loaded = loaded;
        let mut recovered = false;
        for job in loaded.values_mut() {
            recovered |= job.recover(now)?;
        }
        if recovered {
            Self::save_map(Arc::clone(&self.store), loaded.clone()).await?;
        }
        let mut jobs = self.jobs.lock().await;
        if self.started.load(Ordering::Acquire) {
            return Ok(());
        }
        *jobs = loaded;
        *self.manager.lock().await = Some(manager);
        self.started.store(true, Ordering::Release);
        drop(jobs);
        let coordinator = Arc::clone(self);
        tokio::spawn(async move {
            coordinator.run().await;
        });
        Ok(())
    }

    pub(in super::super) fn conversation_is_dispatcher(&self, conversation_id: &str) -> bool {
        crate::plugins::sessions::Session::load_any(&self.root, conversation_id)
            .is_some_and(|session| session.origin() == ConversationOrigin::Dispatcher)
    }

    pub(crate) async fn shutdown(&self) {
        self.shutdown.cancel();
    }

    pub(crate) async fn dispatch(
        &self,
        request: DispatchRequest,
    ) -> Result<JobView, DispatchError> {
        self.dispatch_with(request, WakePolicy::AllowPast).await
    }

    /// Dispatch from the model tool, which must name a future `wake_at_ms` for a new job.
    pub(in super::super) async fn dispatch_from_tool(
        &self,
        request: DispatchRequest,
    ) -> Result<JobView, DispatchError> {
        self.dispatch_with(request, WakePolicy::Future).await
    }

    pub(super) async fn dispatch_with(
        &self,
        request: DispatchRequest,
        wake: WakePolicy,
    ) -> Result<JobView, DispatchError> {
        if !self.started.load(Ordering::Acquire) {
            return Err(DispatchError::Unavailable);
        }
        let now = now_ms();
        let mut job = request.validate(now)?;
        let immediate = matches!(job.recurrence, Recurrence::OneShot { .. })
            && job.next_run_at_ms.is_some_and(|due| due <= now);
        if immediate {
            job.status = JobStatus::Running;
            job.last_started_at_ms = Some(now);
            job.next_run_at_ms = None;
        }
        let prompt = job.request.prompt.clone();
        let label = job
            .request
            .name
            .clone()
            .unwrap_or_else(|| job.request.id.clone());
        let mut jobs = self.jobs.lock().await;
        if let Some(existing) = jobs.get(&job.request.id) {
            return if existing.request == job.request {
                Ok(existing.view())
            } else {
                Err(DispatchError::Conflict)
            };
        }
        if wake == WakePolicy::Future && job.request.wake_at_ms.is_some_and(|at| at <= now) {
            return Err(DispatchError::PastWake);
        }
        if jobs.len() >= MAX_JOBS {
            return Err(DispatchError::Capacity);
        }
        let id = job.request.id.clone();
        jobs.insert(id.clone(), job);
        if let Err(error) = self.save(&jobs).await {
            jobs.remove(&id);
            return Err(error);
        }
        let view = jobs.get(&id).ok_or(DispatchError::Store)?.view();
        drop(jobs);
        if !immediate {
            self.changed.notify_one();
            return Ok(view);
        }
        let end = self.drive_one_shot(&id, &prompt, &label).await;
        self.finish_one_shot(&id, end).await
    }

    pub(super) async fn start_conversation(
        &self,
        job_id: &str,
        prompt: &str,
    ) -> Result<String, DispatchError> {
        let manager = self
            .manager
            .lock()
            .await
            .as_ref()
            .and_then(Weak::upgrade)
            .ok_or(DispatchError::Unavailable)?;
        let runtime = manager
            .create_with_origin(ConversationVisibility::User, ConversationOrigin::Dispatcher)
            .await
            .map_err(|_| DispatchError::Unavailable)?;
        let (conversation_id, _) = runtime.session_ids().await;
        if conversation_id.is_empty() {
            return Err(DispatchError::Unavailable);
        }
        self.note_lua_conversation(job_id, &conversation_id);
        let command_id = command_id();
        let command = harn_protocol::unattended_submit_command(&command_id, prompt, "dispatcher");
        match runtime.handle(command).await {
            CommandOutcome::Ack(ack) if ack.accepted => Ok(conversation_id),
            CommandOutcome::Ack(_) | CommandOutcome::BadRequest(_) => {
                Err(DispatchError::Unavailable)
            }
        }
    }

    pub(super) async fn save(
        &self,
        jobs: &BTreeMap<String, DispatchJob>,
    ) -> Result<(), DispatchError> {
        Self::save_map(Arc::clone(&self.store), jobs.clone()).await
    }

    pub(super) async fn save_map(
        store: Arc<JobStore>,
        jobs: BTreeMap<String, DispatchJob>,
    ) -> Result<(), DispatchError> {
        tokio::task::spawn_blocking(move || store.save(&jobs))
            .await
            .map_err(|_| DispatchError::Store)?
    }
}
