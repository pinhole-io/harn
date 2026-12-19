use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use harn_protocol::v1::{self, UiCommand};
use harn_protocol::{
    prompt_cancelled_event, prompt_queued_event, prompt_started_event, session_changed_event,
    user_prompt_event_with_images,
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::hub::{ActiveTurn, Job, PendingJob, TurnHub};
use super::hub::{read_slot, write_slot};
use super::limits::{
    INVALID_IMAGE, INVALID_MODEL, INVALID_SKILL, INVALID_THINKING, NO_TURN, TURN_FAILED,
    TURN_IN_PROGRESS,
};
use super::session::{commit_session, lock_session, prompt_ok};
use crate::plugins::sessions::StoredImage;
use crate::server::log::{
    CommandOutcome, INVALID_COMMAND_ID, INVALID_FIELD, SOURCE_SERVER, valid_command_id, valid_token,
};

impl TurnHub {
    const MAX_PENDING_PROMPTS: usize = 8;
    const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

    pub(super) async fn handle_queue_prompt(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
        let Some(v1::ui_command::Command::QueuePrompt(prompt)) = command.command.as_ref() else {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        };
        let submit = UiCommand {
            command_id: command.command_id.clone(),
            source: command.source.clone(),
            conversation_id: command.conversation_id.clone(),
            command: Some(v1::ui_command::Command::Submit(v1::Submit {
                text: prompt.text.clone(),
                unattended: prompt.unattended,
                images: prompt.images.clone(),
            })),
        };
        self.enqueue_or_start(command, submit, v1::PromptMode::Queue, String::new())
            .await
    }

    pub(super) async fn handle_steer_prompt(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
        let Some(v1::ui_command::Command::SteerPrompt(prompt)) = command.command.as_ref() else {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        };
        let submit = UiCommand {
            command_id: command.command_id.clone(),
            source: command.source.clone(),
            conversation_id: command.conversation_id.clone(),
            command: Some(v1::ui_command::Command::Submit(v1::Submit {
                text: prompt.text.clone(),
                unattended: false,
                images: prompt.images.clone(),
            })),
        };
        self.enqueue_or_start(
            command,
            submit,
            v1::PromptMode::Steer,
            self.active_command_id().await.unwrap_or_default(),
        )
        .await
    }

    async fn enqueue_or_start(
        self: &Arc<Self>,
        command: UiCommand,
        submit: UiCommand,
        mode: v1::PromptMode,
        target_command_id: String,
    ) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if self.is_closed() {
            return self
                .reject_stored(&command.command_id, "server is shutting down")
                .await;
        }
        let (text, unattended, raw_images) = match submit.command.as_ref() {
            Some(v1::ui_command::Command::Submit(submit)) => {
                (submit.text.clone(), submit.unattended, &submit.images)
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if raw_images.is_empty() && !prompt_ok(&text) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let images = match validate_images(raw_images) {
            Ok(images) => images,
            Err(reason) => return self.reject_stored(&command.command_id, reason).await,
        };
        let inner = self.inner.lock().await;
        let log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        if inner.active.is_none() && inner.pending.is_empty() {
            drop(log);
            drop(inner);
            return self.handle_submit(submit).await;
        }
        if mode == v1::PromptMode::Steer {
            drop(log);
            drop(inner);
            if self.steering.lock().await.len() >= Self::MAX_PENDING_PROMPTS {
                return self
                    .reject_stored(&command.command_id, "too many commands")
                    .await;
            }
            let event = prompt_queued_event(&command.command_id, mode);
            let ack = {
                let mut log = self.log.lock().await;
                match log.store_acceptance(&command.command_id, &command.source, event) {
                    Ok(ack) => ack,
                    Err(reason) => return CommandOutcome::BadRequest(reason),
                }
            };
            self.steering
                .lock()
                .await
                .push_back(super::plugin::TurnMessage {
                    role: super::plugin::TurnRole::User,
                    text: format!("Follow this new instruction in the reply: {text}"),
                    images,
                });
            return CommandOutcome::Ack(ack);
        }
        if inner.pending.len() >= Self::MAX_PENDING_PROMPTS {
            return CommandOutcome::Ack(
                log.rejection(&command.command_id, "too many pending prompts"),
            );
        }
        let pending_bytes = inner
            .pending
            .iter()
            .map(|item| {
                item.prompt.len()
                    + item
                        .images
                        .iter()
                        .map(|image| image.data.len())
                        .sum::<usize>()
            })
            .sum::<usize>();
        let next_bytes = pending_bytes
            .saturating_add(text.len())
            .saturating_add(images.iter().map(|image| image.data.len()).sum::<usize>());
        if next_bytes > Self::MAX_PENDING_BYTES {
            return CommandOutcome::Ack(
                log.rejection(&command.command_id, "pending prompts too large"),
            );
        }
        let session = inner.session.clone();
        let command_id = command.command_id.clone();
        let source = command.source.clone();
        let pending = PendingJob {
            command_id: command_id.clone(),
            prompt: text,
            images,
            unattended,
            mode,
            target_command_id,
        };
        drop(log);
        drop(inner);
        if let Some(session) = session {
            let stored = lock_session(&session).and_then(|mut guard| {
                guard.append_pending(crate::plugins::sessions::StoredPending {
                    command_id: pending.command_id.clone(),
                    mode: match mode {
                        v1::PromptMode::Steer => "steer".to_string(),
                        _ => "queue".to_string(),
                    },
                    target_command_id: pending.target_command_id.clone(),
                    text: pending.prompt.clone(),
                    images: pending.images.clone(),
                })
            });
            if stored.is_err() || commit_session(&session).await.is_err() {
                let log = self.log.lock().await;
                return CommandOutcome::Ack(
                    log.rejection(&command_id, "failed to persist pending prompt"),
                );
            }
        }
        let mut inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command_id) {
            return CommandOutcome::Ack(ack);
        }
        let event = prompt_queued_event(&command_id, mode);
        let ack = match log.store_acceptance(&command_id, &source, event) {
            Ok(ack) => ack,
            Err(reason) => return CommandOutcome::BadRequest(reason),
        };
        inner.pending.push_back(pending);
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn handle_cancel_pending(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
        let Some(v1::ui_command::Command::CancelPending(cancel)) = command.command.as_ref() else {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        };
        if !valid_command_id(&command.command_id) || !valid_command_id(&cancel.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let mut inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        let Some(index) = inner
            .pending
            .iter()
            .position(|item| item.command_id == cancel.command_id)
        else {
            return CommandOutcome::Ack(
                log.rejection(&command.command_id, "pending prompt not found"),
            );
        };
        inner.pending.remove(index);
        if let Some(session) = inner.session.clone() {
            let _ = lock_session(&session)
                .and_then(|mut guard| guard.finish_pending(&cancel.command_id, true));
            let _ = commit_session(&session).await;
        }
        let event = prompt_cancelled_event(&cancel.command_id);
        let ack = match log.store_acceptance(&command.command_id, &command.source, event) {
            Ok(ack) => ack,
            Err(reason) => return CommandOutcome::BadRequest(reason),
        };
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn handle_answer(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let (request_id, answer) = match &command.command {
            Some(v1::ui_command::Command::AnswerInput(answer)) => {
                (answer.request_id.clone(), answer.answer.clone())
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&request_id) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        {
            let log = self.log.lock().await;
            if let Some(ack) = log.stored_ack(&command.command_id) {
                return CommandOutcome::Ack(ack);
            }
            if !log.has_ack_room() {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, "too many commands"),
                );
            }
        }
        let result: Result<(), crate::plugins::user_input::InputAnswerError> = self
            .input
            .answer(
                self.active_command_id().await.as_deref().unwrap_or(""),
                &request_id,
                answer,
            )
            .await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        let ack = match result {
            Ok(()) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: true,
                event_seq: log.last_seq(),
                error: String::new(),
                conversation_id: String::new(),
                code: 0,
            },
            Err(err) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: false,
                event_seq: log.last_seq(),
                error: err.message().to_string(),
                conversation_id: String::new(),
                code: 0,
            },
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn handle_set_mode(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        let mode = match &command.command {
            Some(v1::ui_command::Command::SetSessionMode(set)) => set.mode,
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        let trusted = if mode == v1::SessionMode::Ask as i32 {
            false
        } else if mode == v1::SessionMode::Trusted as i32 {
            true
        } else {
            return self
                .reject_stored(&command.command_id, "invalid mode")
                .await;
        };
        self.trusted
            .store(trusted, std::sync::atomic::Ordering::Relaxed);
        let mut log = self.log.lock().await;
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
            code: 0,
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn handle_client_response(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        let Some(v1::ui_command::Command::ClientResponse(response)) = &command.command else {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        };
        let result = self
            .client
            .answer(
                self.active_command_id().await.as_deref().unwrap_or(""),
                response,
            )
            .await;
        let mut log = self.log.lock().await;
        let ack = match result {
            Ok(()) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: true,
                event_seq: log.last_seq(),
                error: String::new(),
                conversation_id: String::new(),
                code: 0,
            },
            Err(err) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: false,
                event_seq: log.last_seq(),
                error: err.message().to_string(),
                conversation_id: String::new(),
                code: 0,
            },
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn active_command_id(&self) -> Option<String> {
        self.inner
            .lock()
            .await
            .active
            .as_ref()
            .map(|active| active.command_id.clone())
    }

    /// Expand a skill into a model prompt. The transcript keeps the slash line.
    pub(super) async fn handle_invoke_skill(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let (id, args) = match &command.command {
            Some(v1::ui_command::Command::InvokeSkill(invoke)) => {
                (invoke.id.clone(), invoke.args.clone())
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        let Some(prompt) = crate::prompting::skill_prompt(&id, &args) else {
            return self.reject_stored(&command.command_id, INVALID_SKILL).await;
        };
        if !prompt_ok(&prompt) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let display = crate::prompting::skill_display(&id, &args);
        self.start_prompt_turn(command, display, prompt, Vec::new(), false)
            .await
    }

    pub(super) async fn handle_submit(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if self.is_closed() {
            return self
                .reject_stored(&command.command_id, "server is shutting down")
                .await;
        }
        let (prompt, unattended, raw_images) = match &command.command {
            Some(v1::ui_command::Command::Submit(submit)) => {
                (submit.text.clone(), submit.unattended, &submit.images)
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        if raw_images.is_empty() && !prompt_ok(&prompt) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let images = match validate_images(raw_images) {
            Ok(images) => images,
            Err(reason) => return self.reject_stored(&command.command_id, reason).await,
        };
        let display = prompt.clone();
        self.start_prompt_turn(command, display, prompt, images, unattended)
            .await
    }

    async fn start_prompt_turn(
        self: &Arc<Self>,
        command: UiCommand,
        display: String,
        prompt: String,
        images: Vec<StoredImage>,
        unattended: bool,
    ) -> CommandOutcome {
        let event_images = images
            .iter()
            .map(|image| harn_protocol::v1::ImageAttachment {
                data: image.data.as_ref().to_vec(),
                media_type: image.media_type.clone(),
                filename: image.filename.clone(),
            })
            .collect::<Vec<_>>();
        let (ack, job) = {
            let mut inner = self.inner.lock().await;
            let mut log = self.log.lock().await;
            if let Some(ack) = log.stored_ack(&command.command_id) {
                return CommandOutcome::Ack(ack);
            }
            if !log.has_ack_room() {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, "too many commands"),
                );
            }
            if inner.active.is_some() {
                return CommandOutcome::Ack(log.rejection(&command.command_id, TURN_IN_PROGRESS));
            }
            // A live submit wins over orphaned queued prompts. Those queues can
            // remain after the TUI detached, and would otherwise block forever.
            while let Some(pending) = inner.pending.pop_front() {
                if let Some(session) = inner.session.clone() {
                    let _ = lock_session(&session)
                        .and_then(|mut guard| guard.finish_pending(&pending.command_id, true));
                    let _ = commit_session(&session).await;
                }
                let _ =
                    log.append_stored(SOURCE_SERVER, prompt_cancelled_event(&pending.command_id));
            }
            if let Some(session) = inner.session.clone() {
                let stored = if display == prompt {
                    lock_session(&session).and_then(|mut guard| {
                        guard.append_user_with_images(&display, images.clone(), &command.command_id)
                    })
                } else {
                    lock_session(&session).and_then(|mut guard| {
                        guard.append_user_with_model_text(&display, &prompt, &command.command_id)
                    })
                };
                if let Err(err) = stored {
                    return CommandOutcome::Ack(
                        log.rejection(&command.command_id, err.client_reason()),
                    );
                }
                if let Err(err) = commit_session(&session).await {
                    return CommandOutcome::Ack(
                        log.rejection(&command.command_id, err.client_reason()),
                    );
                }
            }
            let event = user_prompt_event_with_images(&display, &command.command_id, &event_images);
            let ack = match log.store_acceptance(&command.command_id, &command.source, event) {
                Ok(ack) => ack,
                Err(reason) => return CommandOutcome::BadRequest(reason),
            };
            let cancel = CancellationToken::new();
            inner.active = Some(ActiveTurn {
                command_id: command.command_id.clone(),
                cancel: cancel.clone(),
            });
            (
                ack,
                Job {
                    command_id: command.command_id,
                    prompt,
                    images,
                    unattended,
                    cancel,
                },
            )
        };
        self.spawn_job(job);
        CommandOutcome::Ack(ack)
    }

    fn spawn_job(self: &Arc<Self>, job: Job) {
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let command_id = job.command_id.clone();
            let conversation_id = hub.conversation_id();
            let run = AssertUnwindSafe(hub.run_turn(job));
            let outcome = run.catch_unwind().await;
            if outcome.is_err() {
                let span = tracing::info_span!(
                    "turn",
                    conversation_id = conversation_id.as_str(),
                    command_id = command_id.as_str(),
                );
                hub.store_error(&command_id, TURN_FAILED)
                    .instrument(span)
                    .await;
            }
            if let Some(next) = hub.clear_active(&command_id).await {
                hub.spawn_job(next);
            }
        });
    }

    pub(crate) async fn start_pending(self: &Arc<Self>) {
        let Some(job) = self.claim_pending().await else {
            return;
        };
        self.spawn_job(job);
    }

    async fn claim_pending(&self) -> Option<Job> {
        let mut inner = self.inner.lock().await;
        if inner.active.is_some() {
            return None;
        }
        let pending = inner.pending.pop_front()?;
        if let Some(session) = inner.session.clone() {
            let _ = lock_session(&session)
                .and_then(|mut guard| guard.finish_pending(&pending.command_id, false));
            let _ = commit_session(&session).await;
        }
        let images = pending
            .images
            .iter()
            .map(|image| harn_protocol::v1::ImageAttachment {
                data: image.data.as_ref().to_vec(),
                media_type: image.media_type.clone(),
                filename: image.filename.clone(),
            })
            .collect::<Vec<_>>();
        if let Some(session) = inner.session.clone() {
            let stored = lock_session(&session).and_then(|mut guard| {
                guard.append_user_with_images(
                    &pending.prompt,
                    pending.images.clone(),
                    &pending.command_id,
                )
            });
            if stored.is_err() || commit_session(&session).await.is_err() {
                return None;
            }
        }
        let mut log = self.log.lock().await;
        let _ = log.append_stored(
            SOURCE_SERVER,
            prompt_started_event(&pending.command_id, pending.mode),
        );
        let _ = log.append_stored(
            SOURCE_SERVER,
            user_prompt_event_with_images(&pending.prompt, &pending.command_id, &images),
        );
        let cancel = CancellationToken::new();
        inner.active = Some(ActiveTurn {
            command_id: pending.command_id.clone(),
            cancel: cancel.clone(),
        });
        Some(Job {
            command_id: pending.command_id,
            prompt: pending.prompt,
            images: pending.images,
            unattended: pending.unattended,
            cancel,
        })
    }

    pub(super) async fn handle_set_model(&self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let model = match &command.command {
            Some(v1::ui_command::Command::SetModel(set)) => set.model.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !crate::config::valid_model(&model) {
            return self.reject_stored(&command.command_id, INVALID_MODEL).await;
        }
        let thinking = read_slot(&self.thinking);
        let snapped = crate::server::catalog::accepted_thinking(&model, &thinking);
        let inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        if inner.active.is_some() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, TURN_IN_PROGRESS));
        }
        let session = inner.session.clone();
        drop(inner);
        if let Some(session) = session {
            if let Err(err) = lock_session(&session).and_then(|mut guard| {
                guard.append_model(&model)?;
                if snapped != thinking {
                    guard.append_thinking(&snapped)?;
                }
                Ok(())
            }) {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
            if let Err(err) = commit_session(&session).await {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
        }
        write_slot(&self.model, &model);
        if snapped != thinking {
            write_slot(&self.thinking, &snapped);
            tracing::info!(model = %model, thinking = %snapped, "thinking snapped for model");
        }
        tracing::info!(model = %model, "model set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
            code: 0,
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn handle_set_thinking(&self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let raw = match &command.command {
            Some(v1::ui_command::Command::SetThinking(set)) => set.level.clone(),
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        let Some(level) = crate::config::valid_thinking(&raw) else {
            return self
                .reject_stored(&command.command_id, INVALID_THINKING)
                .await;
        };
        let model = self.current_model();
        let allowed = crate::server::catalog::reasoning_levels(&model);
        if !allowed.iter().any(|item| item == &level) {
            return self
                .reject_stored(&command.command_id, INVALID_THINKING)
                .await;
        }
        let inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        if inner.active.is_some() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, TURN_IN_PROGRESS));
        }
        let session = inner.session.clone();
        drop(inner);
        if let Some(session) = session {
            if let Err(err) =
                lock_session(&session).and_then(|mut guard| guard.append_thinking(&level))
            {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
            if let Err(err) = commit_session(&session).await {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
        }
        write_slot(&self.thinking, &level);
        tracing::info!(thinking = %level, "thinking set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
            code: 0,
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn handle_cancel(&self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if !valid_token(&command.source) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
        let inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(&command.command_id, "too many commands"));
        }
        let Some(active) = &inner.active else {
            return CommandOutcome::Ack(log.rejection(&command.command_id, NO_TURN));
        };
        active.cancel.cancel();
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
            code: 0,
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn reject_stored(
        &self,
        command_id: &str,
        reason: &'static str,
    ) -> CommandOutcome {
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(command_id, "too many commands"));
        }
        CommandOutcome::Ack(log.store_rejection(command_id, reason))
    }
}

fn validate_images(images: &[v1::ImageAttachment]) -> Result<Vec<StoredImage>, &'static str> {
    if images.len() > super::limits::MAX_IMAGE_COUNT {
        return Err(INVALID_IMAGE);
    }
    let mut total = 0usize;
    let mut validated = Vec::with_capacity(images.len());
    for image in images {
        if !allowed_media_type(&image.media_type)
            || !valid_filename(&image.filename)
            || !matches_media_type(&image.media_type, &image.data)
        {
            return Err(INVALID_IMAGE);
        }
        total = total.saturating_add(image.data.len());
        if total > super::limits::MAX_IMAGE_BYTES {
            return Err(INVALID_IMAGE);
        }
        let Ok(size) = imagesize::blob_size(&image.data) else {
            return Err(INVALID_IMAGE);
        };
        if size.width.saturating_mul(size.height) > super::limits::MAX_IMAGE_PIXELS {
            return Err(INVALID_IMAGE);
        }
        validated.push(StoredImage {
            data: Arc::from(image.data.clone()),
            media_type: image.media_type.clone(),
            filename: image.filename.clone(),
        });
    }
    Ok(validated)
}

fn allowed_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

fn matches_media_type(media_type: &str, data: &[u8]) -> bool {
    match media_type {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        "image/webp" => data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP",
        _ => false,
    }
}

fn valid_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 96
        && filename
            .chars()
            .all(|ch| !ch.is_control() && ch != '/' && ch != '\\')
}

impl TurnHub {
    pub(super) async fn claim(
        &self,
        command: &UiCommand,
    ) -> Result<CancellationToken, CommandOutcome> {
        if !valid_command_id(&command.command_id) {
            return Err(CommandOutcome::BadRequest(INVALID_COMMAND_ID));
        }
        if !valid_token(&command.source) {
            return Err(self.reject_stored(&command.command_id, INVALID_FIELD).await);
        }
        let mut inner = self.inner.lock().await;
        let log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(&command.command_id) {
            return Err(CommandOutcome::Ack(ack));
        }
        if !log.has_ack_room() {
            return Err(CommandOutcome::Ack(
                log.rejection(&command.command_id, "too many commands"),
            ));
        }
        if inner.active.is_some() {
            return Err(CommandOutcome::Ack(
                log.rejection(&command.command_id, TURN_IN_PROGRESS),
            ));
        }
        let cancel = CancellationToken::new();
        inner.active = Some(ActiveTurn {
            command_id: command.command_id.clone(),
            cancel: cancel.clone(),
        });
        Ok(cancel)
    }

    pub(crate) async fn sessions_enabled(&self) -> bool {
        self.inner.lock().await.session.is_some()
    }

    pub(super) async fn fail_claim(
        &self,
        command_id: &str,
        reason: &'static str,
    ) -> CommandOutcome {
        let mut inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.command_id == command_id)
        {
            inner.active = None;
        }
        if let Some(ack) = log.stored_ack(command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(command_id, "too many commands"));
        }
        CommandOutcome::Ack(log.store_rejection(command_id, reason))
    }

    pub(super) async fn finish_ok(&self, command_id: &str, reason: &str) -> CommandOutcome {
        let mut inner = self.inner.lock().await;
        let mut log = self.log.lock().await;
        let session_id = inner
            .session
            .as_ref()
            .and_then(|session| {
                lock_session(session)
                    .ok()
                    .map(|guard| guard.id().to_string())
            })
            .unwrap_or_default();
        let change = match reason {
            "new" => v1::SessionChangeReason::New,
            "branch" => v1::SessionChangeReason::Branch,
            "fork" => v1::SessionChangeReason::Fork,
            "compact" => v1::SessionChangeReason::Compact,
            _ => v1::SessionChangeReason::Unspecified,
        };
        if log
            .append_stored(SOURCE_SERVER, session_changed_event(&session_id, change))
            .is_err()
        {
            tracing::warn!("failed to encode event");
        }
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.command_id == command_id)
        {
            inner.active = None;
        }
        let ack = harn_protocol::v1::CommandAck {
            command_id: command_id.to_string(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
            code: 0,
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn clear_active(&self, command_id: &str) -> Option<Job> {
        self.bus.clear_command().await;
        self.input.end_turn().await;
        self.client.end_turn().await;
        self.steering.lock().await.clear();
        let (session, pending) = {
            let mut inner = self.inner.lock().await;
            if self.is_closed() {
                inner.pending.clear();
                inner.active = None;
                return None;
            }
            if inner
                .active
                .as_ref()
                .is_none_or(|active| active.command_id != command_id)
            {
                return None;
            }
            inner.active = None;
            let pending = inner.pending.pop_front()?;
            (inner.session.clone(), pending)
        };
        if let Some(session) = session.as_ref() {
            let _ = lock_session(session)
                .and_then(|mut guard| guard.finish_pending(&pending.command_id, false));
            let _ = commit_session(session).await;
        }
        let images = pending
            .images
            .iter()
            .map(|image| harn_protocol::v1::ImageAttachment {
                data: image.data.as_ref().to_vec(),
                media_type: image.media_type.clone(),
                filename: image.filename.clone(),
            })
            .collect::<Vec<_>>();
        if let Some(session) = session.as_ref() {
            let stored = lock_session(session).and_then(|mut guard| {
                guard.append_user_with_images(
                    &pending.prompt,
                    pending.images.clone(),
                    &pending.command_id,
                )
            });
            if stored.is_err() || commit_session(session).await.is_err() {
                return None;
            }
        }
        let mut log = self.log.lock().await;
        let _ = log.append_stored(
            SOURCE_SERVER,
            prompt_started_event(&pending.command_id, pending.mode),
        );
        let _ = log.append_stored(
            SOURCE_SERVER,
            user_prompt_event_with_images(&pending.prompt, &pending.command_id, &images),
        );
        drop(log);
        let cancel = CancellationToken::new();
        let mut inner = self.inner.lock().await;
        if self.is_closed() || inner.active.is_some() {
            return None;
        }
        inner.active = Some(ActiveTurn {
            command_id: pending.command_id.clone(),
            cancel: cancel.clone(),
        });
        Some(Job {
            command_id: pending.command_id,
            prompt: pending.prompt,
            images: pending.images,
            unattended: pending.unattended,
            cancel,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{INVALID_IMAGE, validate_images};
    use harn_protocol::v1;

    fn png(data: Vec<u8>) -> v1::ImageAttachment {
        v1::ImageAttachment {
            data,
            media_type: "image/png".to_string(),
            filename: "image.png".to_string(),
        }
    }

    #[test]
    fn image_validation_rejects_mismatched_data() {
        let err = validate_images(&[png(b"not an image".to_vec())]);
        assert_eq!(err, Err(INVALID_IMAGE));
    }

    #[test]
    fn image_validation_accepts_a_bounded_png() {
        let data = match base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
        ) {
            Ok(data) => data,
            Err(err) => panic!("test image: {err}"),
        };
        let images = match validate_images(&[png(data)]) {
            Ok(images) => images,
            Err(err) => panic!("valid image: {err}"),
        };
        assert_eq!(images.len(), 1);
    }

    #[test]
    fn image_validation_rejects_too_many_images() {
        let images = (0..=super::super::limits::MAX_IMAGE_COUNT)
            .map(|_| png(Vec::new()))
            .collect::<Vec<_>>();
        assert_eq!(validate_images(&images), Err(INVALID_IMAGE));
    }

    #[test]
    fn image_validation_rejects_excess_bytes() {
        let image = png(vec![0; super::super::limits::MAX_IMAGE_BYTES + 1]);
        assert_eq!(validate_images(&[image]), Err(INVALID_IMAGE));
    }
}
