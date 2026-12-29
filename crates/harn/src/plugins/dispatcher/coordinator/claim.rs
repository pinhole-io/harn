use super::*;

impl DispatcherCoordinator {
    pub(crate) fn new(root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            root: root.clone(),
            store: Arc::new(JobStore::new(&root)),
            jobs: Mutex::new(BTreeMap::new()),
            manager: Mutex::new(None),
            changed: Notify::new(),
            shutdown: CancellationToken::new(),
            started: AtomicBool::new(false),
            lua_conversations: Arc::new(StdMutex::new(HashSet::new())),
        })
    }

    pub(super) async fn claim_due(&self, now: u64) -> Result<Option<DueJob>, DispatchError> {
        let mut jobs = self.jobs.lock().await;
        let Some(id) = jobs
            .values()
            .filter(|job| job.status == JobStatus::Scheduled)
            .filter(|job| job.next_run_at_ms.is_some_and(|due| due <= now))
            .min_by_key(|job| job.next_run_at_ms)
            .map(|job| job.request.id.clone())
        else {
            return Ok(None);
        };
        let previous = jobs.get(&id).cloned().ok_or(DispatchError::NotFound)?;
        let next_run_at_ms = previous.next_after(now)?;
        let job = jobs.get_mut(&id).ok_or(DispatchError::NotFound)?;
        job.status = JobStatus::Running;
        job.last_started_at_ms = job.next_run_at_ms;
        job.updated_at_ms = now;
        job.last_error = None;
        job.next_run_at_ms = next_run_at_ms;
        let prompt = job.request.prompt.clone();
        if let Err(error) = self.save(&jobs).await {
            jobs.insert(id, previous);
            return Err(error);
        }
        Ok(Some(DueJob { id, prompt }))
    }

    pub(super) async fn finish(
        &self,
        id: &str,
        result: Result<String, DispatchError>,
    ) -> Result<(), DispatchError> {
        let mut jobs = self.jobs.lock().await;
        let Some(previous) = jobs.get(id).cloned() else {
            return Ok(());
        };
        if previous.status != JobStatus::Running {
            return Ok(());
        }
        let job = jobs.get_mut(id).ok_or(DispatchError::NotFound)?;
        job.updated_at_ms = now_ms();
        match result {
            Ok(conversation_id) => {
                job.last_conversation_id = Some(conversation_id);
                job.last_error = None;
                job.status = if job.next_run_at_ms.is_some() {
                    JobStatus::Scheduled
                } else {
                    JobStatus::Completed
                };
            }
            Err(error) => {
                job.last_error = Some(error.message().to_string());
                job.status = match &job.recurrence {
                    Recurrence::OneShot { .. } => JobStatus::Failed,
                    _ if job.next_run_at_ms.is_some() => JobStatus::Scheduled,
                    _ => JobStatus::Failed,
                };
            }
        }
        if let Err(error) = self.save(&jobs).await {
            jobs.insert(id.to_string(), previous);
            return Err(error);
        }
        drop(jobs);
        self.changed.notify_one();
        Ok(())
    }
}
