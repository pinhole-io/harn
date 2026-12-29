use super::*;

impl TurnHub {
    pub(super) async fn enqueue_or_start(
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
                .push_back(super::super::plugin::TurnMessage {
                    role: super::super::plugin::TurnRole::User,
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

    pub(in super::super) async fn handle_answer(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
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

    pub(in super::super) async fn handle_set_model(&self, command: UiCommand) -> CommandOutcome {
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

    pub(in super::super) async fn handle_set_thinking(&self, command: UiCommand) -> CommandOutcome {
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
}

impl TurnHub {
    pub(in super::super) async fn finish_ok(
        &self,
        command_id: &str,
        reason: &str,
    ) -> CommandOutcome {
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
}
