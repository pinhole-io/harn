use super::*;

impl TurnHub {
    pub(super) const MAX_PENDING_PROMPTS: usize = 8;

    pub(super) const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

    pub(in super::super) async fn handle_queue_prompt(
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

    pub(in super::super) async fn handle_steer_prompt(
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

    pub(in super::super) async fn handle_cancel_pending(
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

    pub(in super::super) async fn handle_set_mode(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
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

    pub(in super::super) async fn handle_client_response(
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

    pub(super) async fn start_prompt_turn(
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

    pub(super) fn spawn_job(self: &Arc<Self>, job: Job) {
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

    pub(in super::super) async fn handle_cancel(&self, command: UiCommand) -> CommandOutcome {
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

    pub(in super::super) async fn reject_stored(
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
