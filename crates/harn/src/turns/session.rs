use std::sync::Arc;

use harn_protocol::v1::{self, UiCommand};
use tokio_util::sync::CancellationToken;

use super::completion::{CompleterError, CompletionRequest, PromptBlocks};
use super::hub::write_slot;
use super::hub::{TurnHub, TurnStop};
use super::limits::{
    COMPACT_FAILED, COMPACT_PASSES, CONTEXT_TOO_LARGE, MAX_PROMPT_BYTES, NOTHING_TO_COMPACT,
    SESSIONS_DISABLED, SUMMARY_SYSTEM, TURN_CANCELLED,
};
use super::plugin::SessionHandle;
use super::plugin::{ToolPoint, TurnMessage, TurnRole};
use super::stream::PieceLane;
use crate::plugins::sessions::{
    ProjectedMessage, ProjectedRole, Projection, Session, SessionError,
};
use crate::server::log::{CommandOutcome, INVALID_COMMAND_ID, INVALID_FIELD, valid_token};

impl TurnHub {
    pub(super) async fn maybe_compact(&self, cancel: &CancellationToken) -> Result<(), TurnStop> {
        let model = self.current_model();
        let budget = super::limits::model_budget(&model, self.context_windows.get(&model));
        for _ in 0..COMPACT_PASSES {
            let cut = {
                let inner = self.inner.lock().await;
                let Some(session) = inner.session.as_ref() else {
                    return Ok(());
                };
                let Ok(session) = lock_session(session) else {
                    return Err(TurnStop::Static(SessionError::Store.client_reason()));
                };
                if !session.over_budget(budget) {
                    return Ok(());
                }
                match session.plan_cut() {
                    Ok(cut) => cut,
                    Err(SessionError::NothingToCompact) => {
                        return Err(TurnStop::Static(CONTEXT_TOO_LARGE));
                    }
                    Err(err) => return Err(TurnStop::Static(err.client_reason())),
                }
            };
            if cancel.is_cancelled() {
                return Err(TurnStop::Static(TURN_CANCELLED));
            }
            let summary = self.summarize(&cut.older_text, "", cancel).await?;
            let inner = self.inner.lock().await;
            let Some(session) = inner.session.as_ref() else {
                return Ok(());
            };
            let session = session.clone();
            if let Err(err) = lock_session(&session).and_then(|mut guard| {
                guard.append_compaction(&summary, cut.first_kept_id.as_deref(), cut.tokens_before)
            }) {
                return Err(TurnStop::Static(err.client_reason()));
            }
            if let Err(err) = commit_session(&session).await {
                return Err(TurnStop::Static(err.client_reason()));
            }
        }
        let inner = self.inner.lock().await;
        if inner.session.as_ref().is_some_and(|session| {
            lock_session(session)
                .map(|guard| guard.over_budget(budget))
                .unwrap_or(true)
        }) {
            return Err(TurnStop::Static(CONTEXT_TOO_LARGE));
        }
        Ok(())
    }

    async fn summarize(
        &self,
        older: &str,
        instructions: &str,
        cancel: &CancellationToken,
    ) -> Result<String, TurnStop> {
        let mut text = String::from("Summarize the earlier conversation.\n\n");
        if !instructions.is_empty() {
            text.push_str("Focus:\n");
            text.push_str(instructions);
            text.push_str("\n\n");
        }
        text.push_str(older);
        let messages = [TurnMessage {
            role: TurnRole::User,
            text,
            images: Vec::new(),
        }];
        let prompt = PromptBlocks::cached_only(SUMMARY_SYSTEM);
        let tools = superglue::tools::ToolRegistry::new();
        let lane = Arc::new(PieceLane::new());
        let model = self.current_model();
        let thinking = crate::server::catalog::accepted_thinking(&model, "none");
        let reply = self
            .completer
            .complete(CompletionRequest {
                prompt: &prompt,
                messages: &messages,
                tools: &tools,
                model: &model,
                thinking: &thinking,
                max_tool_rounds: 0,
                cancel: cancel.clone(),
                lane,
                steering: Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::new())),
                answer_after_tool_cap: false,
            })
            .await;
        match reply {
            Ok(reply) if reply.text.is_empty() => Err(TurnStop::Static(COMPACT_FAILED)),
            Ok(reply) => Ok(reply.text),
            Err(CompleterError::Cancelled) => Err(TurnStop::Static(TURN_CANCELLED)),
            Err(
                CompleterError::Credentials(message)
                | CompleterError::Failed(message)
                | CompleterError::Plugin(message),
            ) => {
                tracing::warn!(reason = %message, "summary failed");
                Err(TurnStop::Static(COMPACT_FAILED))
            }
        }
    }

    pub(super) async fn handle_new_session(&self, command: UiCommand) -> CommandOutcome {
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        if let Err(outcome) = self.claim(&command).await {
            return outcome;
        }
        {
            let inner = self.inner.lock().await;
            if let Some(session) = inner.session.as_ref() {
                let Ok(mut session) = lock_session(session) else {
                    drop(inner);
                    return self
                        .fail_claim(&command.command_id, SessionError::Store.client_reason())
                        .await;
                };
                session.start_new();
                let id = session.id().to_string();
                apply_slots(
                    &self.model,
                    &self.thinking,
                    &self.boot_model,
                    &self.boot_thinking,
                    Some(&session),
                );
                drop(session);
                if let Ok(mut slot) = self.conversation_id.lock() {
                    *slot = id;
                }
            }
        }
        self.finish_ok(&command.command_id, "new").await
    }

    pub(super) async fn handle_branch(&self, command: UiCommand) -> CommandOutcome {
        let (entry_id, summarize) = match &command.command {
            Some(v1::ui_command::Command::Branch(branch)) => {
                (branch.entry_id.clone(), branch.summarize)
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&entry_id) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        let cancel = match self.claim(&command).await {
            Ok(cancel) => cancel,
            Err(outcome) => return outcome,
        };
        {
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let summary = if summarize {
                let abandoned = {
                    let result = {
                        lock_session(&session).and_then(|guard| guard.abandoned_text(&entry_id))
                    };
                    match result {
                        Ok(text) => text,
                        Err(err) => {
                            let reason = err.client_reason();
                            return self.fail_claim(&command.command_id, reason).await;
                        }
                    }
                };
                if abandoned.is_empty() {
                    None
                } else {
                    match self.summarize(&abandoned, "", &cancel).await {
                        Ok(summary) => Some(summary),
                        Err(stop) => {
                            return self
                                .fail_claim(&command.command_id, stop.static_reason())
                                .await;
                        }
                    }
                }
            } else {
                None
            };
            let result = lock_session(&session)
                .and_then(|mut session| session.branch_to(&entry_id, summary.as_deref()));
            if let Err(err) = result {
                let reason = err.client_reason();
                return self.fail_claim(&command.command_id, reason).await;
            }
            if let Err(err) = commit_session(&session).await {
                return self
                    .fail_claim(&command.command_id, err.client_reason())
                    .await;
            }
            let Ok(session) = lock_session(&session) else {
                return self
                    .fail_claim(&command.command_id, SessionError::Store.client_reason())
                    .await;
            };
            apply_slots(
                &self.model,
                &self.thinking,
                &self.boot_model,
                &self.boot_thinking,
                Some(&session),
            );
        }
        self.finish_ok(&command.command_id, "branch").await
    }

    pub(super) async fn handle_fork(&self, command: UiCommand) -> CommandOutcome {
        let entry_id = match &command.command {
            Some(v1::ui_command::Command::Fork(fork)) => fork.entry_id.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !entry_id.is_empty() && !valid_token(&entry_id) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        if let Err(outcome) = self.claim(&command).await {
            return outcome;
        }
        {
            let target = if entry_id.is_empty() {
                None
            } else {
                Some(entry_id.as_str())
            };
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let result = lock_session(&session).and_then(|mut session| session.fork(target));
            if let Err(err) = result {
                let reason = err.client_reason();
                return self.fail_claim(&command.command_id, reason).await;
            }
            if let Err(err) = commit_session(&session).await {
                return self
                    .fail_claim(&command.command_id, err.client_reason())
                    .await;
            }
            let Ok(session) = lock_session(&session) else {
                return self
                    .fail_claim(&command.command_id, SessionError::Store.client_reason())
                    .await;
            };
            apply_slots(
                &self.model,
                &self.thinking,
                &self.boot_model,
                &self.boot_thinking,
                Some(&session),
            );
        }
        self.finish_ok(&command.command_id, "fork").await
    }

    pub(super) async fn handle_compact(&self, command: UiCommand) -> CommandOutcome {
        let instructions = match &command.command {
            Some(v1::ui_command::Command::Compact(compact)) => compact.instructions.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if instructions.len() > MAX_PROMPT_BYTES || instructions.as_bytes().contains(&0) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if !self.sessions_enabled().await {
            return self
                .reject_stored(&command.command_id, SESSIONS_DISABLED)
                .await;
        }
        let cancel = match self.claim(&command).await {
            Ok(cancel) => cancel,
            Err(outcome) => return outcome,
        };
        let cut = {
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let result = { lock_session(&session).and_then(|guard| guard.plan_cut()) };
            match result {
                Ok(cut) => cut,
                Err(SessionError::NothingToCompact) => {
                    return self
                        .fail_claim(&command.command_id, NOTHING_TO_COMPACT)
                        .await;
                }
                Err(err) => {
                    let reason = err.client_reason();
                    return self.fail_claim(&command.command_id, reason).await;
                }
            }
        };
        let summary = match self
            .summarize(&cut.older_text, &instructions, &cancel)
            .await
        {
            Ok(summary) => summary,
            Err(stop) => {
                return self
                    .fail_claim(&command.command_id, stop.static_reason())
                    .await;
            }
        };
        {
            let session = self.inner.lock().await.session.clone();
            let Some(session) = session else {
                return self
                    .fail_claim(&command.command_id, SESSIONS_DISABLED)
                    .await;
            };
            let result = {
                lock_session(&session).and_then(|mut guard| {
                    guard.append_compaction(
                        &summary,
                        cut.first_kept_id.as_deref(),
                        cut.tokens_before,
                    )
                })
            };
            if let Err(err) = result {
                let reason = err.client_reason();
                return self.fail_claim(&command.command_id, reason).await;
            }
            if let Err(err) = commit_session(&session).await {
                return self
                    .fail_claim(&command.command_id, err.client_reason())
                    .await;
            }
        }
        self.finish_ok(&command.command_id, "compact").await
    }
}

pub(super) fn apply_slots(
    model_slot: &std::sync::Mutex<String>,
    thinking_slot: &std::sync::Mutex<String>,
    boot_model: &str,
    boot_thinking: &str,
    session: Option<&Session>,
) {
    let projection = session
        .map(Session::projection)
        .unwrap_or_else(empty_projection);
    match projection.model {
        Some(model) if crate::config::valid_model(&model) => write_slot(model_slot, &model),
        Some(_) => {}
        None => write_slot(model_slot, boot_model),
    }
    match projection.thinking.as_deref() {
        Some(level) => {
            if let Some(level) = crate::config::valid_thinking(level) {
                write_slot(thinking_slot, &level);
            }
        }
        None => write_slot(thinking_slot, boot_thinking),
    }
}

pub(super) fn empty_projection() -> Projection {
    Projection {
        messages: Vec::new(),
        system_note: String::new(),
        model: None,
        thinking: None,
    }
}

struct DiskFinish {
    session: SessionHandle,
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for DiskFinish {
    fn drop(&mut self) {
        if self.finished.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = lock_session(&self.session) {
            guard.finish_disk();
        }
    }
}

pub(super) async fn commit_session(
    session: &SessionHandle,
) -> Result<(), crate::plugins::sessions::SessionError> {
    let pending = {
        let mut guard = lock_session(session)?;
        guard.take_pending_disk()
    };
    let Some(pending) = pending else {
        return Ok(());
    };
    let rollback = pending.rollback();
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _guard = DiskFinish {
        session: std::sync::Arc::clone(session),
        finished: std::sync::Arc::clone(&finished),
    };
    let write_session = std::sync::Arc::clone(session);
    let result = tokio::task::spawn_blocking(move || {
        let result = crate::plugins::sessions::apply_pending_disk(pending);
        if let Ok(mut guard) = lock_session(&write_session) {
            if result.is_err() {
                guard.rollback_disk(&rollback);
            }
            guard.finish_disk();
        }
        finished.store(true, std::sync::atomic::Ordering::Release);
        result
    })
    .await
    .unwrap_or(Err(crate::plugins::sessions::SessionError::Store));
    result
}

pub(super) fn lock_session(
    session: &SessionHandle,
) -> Result<std::sync::MutexGuard<'_, Session>, crate::plugins::sessions::SessionError> {
    session
        .lock()
        .map_err(|_| crate::plugins::sessions::SessionError::Store)
}

pub(super) fn to_turn(message: ProjectedMessage) -> TurnMessage {
    TurnMessage {
        role: match message.role {
            ProjectedRole::User => TurnRole::User,
            ProjectedRole::Assistant => TurnRole::Assistant,
        },
        text: message.text,
        images: message.images,
    }
}

pub(super) fn phase_name(point: ToolPoint) -> &'static str {
    match point {
        ToolPoint::Call => "call",
        ToolPoint::Result => "result",
        ToolPoint::Blocked => "blocked",
    }
}

pub(super) fn prompt_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_PROMPT_BYTES && !text.as_bytes().contains(&0)
}
