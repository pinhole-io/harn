use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;

use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use harn_protocol::v1;
use harn_protocol::{FrameDecoder, decode_message};

use super::job::{
    DispatchError, DispatchJob, DispatchRequest, JobStatus, JobView, MAX_JOBS, Recurrence, now_ms,
    valid_id,
};
use super::store::JobStore;
use crate::plugins::sessions::{ConversationOrigin, ConversationVisibility};
use crate::server::log::CommandOutcome;
use crate::turns::ConversationManager;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WakePolicy {
    AllowPast,
    Future,
}

struct DueJob {
    id: String,
    prompt: String,
}

enum ShotEnd {
    Reply {
        conversation_id: String,
        text: String,
    },
    Failed {
        conversation_id: Option<String>,
        message: String,
    },
}

pub(crate) struct DispatcherCoordinator {
    root: PathBuf,
    store: Arc<JobStore>,
    jobs: Mutex<BTreeMap<String, DispatchJob>>,
    manager: Mutex<Option<Weak<ConversationManager>>>,
    changed: Notify,
    shutdown: CancellationToken,
    started: AtomicBool,
    lua_conversations: Arc<StdMutex<HashSet<String>>>,
}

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

    pub(super) fn conversation_is_dispatcher(&self, conversation_id: &str) -> bool {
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
    pub(super) async fn dispatch_from_tool(
        &self,
        request: DispatchRequest,
    ) -> Result<JobView, DispatchError> {
        self.dispatch_with(request, WakePolicy::Future).await
    }

    async fn dispatch_with(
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

    async fn drive_one_shot(&self, job_id: &str, prompt: &str, label: &str) -> ShotEnd {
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

    async fn mirror_tool(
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

    async fn finish_one_shot(&self, id: &str, end: ShotEnd) -> Result<JobView, DispatchError> {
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

    async fn change_status(&self, id: &str, status: JobStatus) -> Result<JobView, DispatchError> {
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

    async fn run(self: Arc<Self>) {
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

    async fn next_delay(&self) -> Option<Duration> {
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

    async fn fire_next(&self) -> Result<(), DispatchError> {
        let Some(due) = self.claim_due(now_ms()).await? else {
            return Ok(());
        };
        let result = self.start_conversation(&due.id, &due.prompt).await;
        self.finish(&due.id, result).await
    }

    async fn claim_due(&self, now: u64) -> Result<Option<DueJob>, DispatchError> {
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

    async fn start_conversation(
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

    async fn finish(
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

    async fn save(&self, jobs: &BTreeMap<String, DispatchJob>) -> Result<(), DispatchError> {
        Self::save_map(Arc::clone(&self.store), jobs.clone()).await
    }

    async fn save_map(
        store: Arc<JobStore>,
        jobs: BTreeMap<String, DispatchJob>,
    ) -> Result<(), DispatchError> {
        tokio::task::spawn_blocking(move || store.save(&jobs))
            .await
            .map_err(|_| DispatchError::Store)?
    }
}

fn event_body(frame: &[u8]) -> Option<v1::agent_event::Event> {
    let mut decoder = FrameDecoder::new();
    let payloads = decoder.push(frame).ok()?;
    let payload = payloads.first()?;
    let envelope = decode_message::<v1::AgentEventEnvelope>(payload).ok()?;
    envelope.event.and_then(|event| event.event)
}

fn mirrored_tool(
    command_id: &str,
    job_id: &str,
    label: &str,
    tool: &v1::ToolEvent,
) -> Option<v1::ToolEvent> {
    if command_id.is_empty() || tool.call_id.is_empty() || label.is_empty() {
        return None;
    }
    Some(v1::ToolEvent {
        command_id: command_id.to_string(),
        name: tool.name.clone(),
        phase: tool.phase,
        ok: tool.ok,
        error: tool.error.clone(),
        arguments: tool.arguments.clone(),
        call_id: format!("dispatch-{job_id}-{}", tool.call_id),
        result: tool.result.clone(),
        owner: label.to_string(),
    })
}

fn command_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "dispatch-{:x}-{:x}",
        now_ms(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
