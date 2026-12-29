use super::*;

impl TurnHub {
    pub(super) async fn active_command_id(&self) -> Option<String> {
        self.inner
            .lock()
            .await
            .active
            .as_ref()
            .map(|active| active.command_id.clone())
    }

    /// Expand a skill into a model prompt. The transcript keeps the slash line.
    pub(in super::super) async fn handle_invoke_skill(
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

    pub(in super::super) async fn handle_submit(
        self: &Arc<Self>,
        command: UiCommand,
    ) -> CommandOutcome {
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

    pub(super) async fn claim_pending(&self) -> Option<Job> {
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
}

impl TurnHub {
    pub(in super::super) async fn claim(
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

    pub(in super::super) async fn fail_claim(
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

    pub(in super::super) async fn clear_active(&self, command_id: &str) -> Option<Job> {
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
