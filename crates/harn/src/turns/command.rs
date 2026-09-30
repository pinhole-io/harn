use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use harn_protocol::v1::{self, UiCommand};
use harn_protocol::{session_changed_event, user_prompt_event_with_images};
use tokio_util::sync::CancellationToken;

use super::hub::write_slot;
use super::hub::{ActiveTurn, Job, TurnHub};
use super::limits::{
    INVALID_IMAGE, INVALID_MODEL, INVALID_THINKING, NO_TURN, TURN_FAILED, TURN_IN_PROGRESS,
};
use super::session::{lock_session, prompt_ok};
use crate::plugins::sessions::StoredImage;
use crate::server::log::{
    CommandOutcome, INVALID_COMMAND_ID, INVALID_FIELD, SOURCE_SERVER, valid_command_id, valid_token,
};

impl TurnHub {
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
            },
            Err(err) => harn_protocol::v1::CommandAck {
                command_id: command.command_id.clone(),
                accepted: false,
                event_seq: log.last_seq(),
                error: err.message().to_string(),
                conversation_id: String::new(),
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

    pub(super) async fn handle_submit(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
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
        let event_images = images
            .iter()
            .map(|image| harn_protocol::v1::ImageAttachment {
                data: image.data.clone(),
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
            if let Some(session) = inner.session.as_ref()
                && let Err(err) =
                    lock_session(session).append_user_with_images(&prompt, images.clone())
            {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
            let event = user_prompt_event_with_images(&prompt, &command.command_id, &event_images);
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
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let command_id = job.command_id.clone();
            let run = AssertUnwindSafe(hub.run_turn(job));
            let outcome = run.catch_unwind().await;
            hub.clear_active(&command_id).await;
            if outcome.is_err() {
                hub.store_error(&command_id, TURN_FAILED).await;
            }
        });
        CommandOutcome::Ack(ack)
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
        if let Some(session) = inner.session.as_ref()
            && let Err(err) = lock_session(session).append_model(&model)
        {
            return CommandOutcome::Ack(log.rejection(&command.command_id, err.client_reason()));
        }
        write_slot(&self.model, &model);
        tracing::info!(model = %model, "model set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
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
        if let Some(session) = inner.session.as_ref()
            && let Err(err) = lock_session(session).append_thinking(&level)
        {
            return CommandOutcome::Ack(log.rejection(&command.command_id, err.client_reason()));
        }
        write_slot(&self.thinking, &level);
        tracing::info!(thinking = %level, "thinking set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
            conversation_id: String::new(),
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
            data: image.data.clone(),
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
            .map(|session| lock_session(session).id().to_string())
            .unwrap_or_default();
        if log
            .append_stored(SOURCE_SERVER, session_changed_event(&session_id, reason))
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
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    pub(super) async fn clear_active(&self, command_id: &str) {
        self.bus.clear_command().await;
        self.input.end_turn().await;
        let mut inner = self.inner.lock().await;
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.command_id == command_id)
        {
            inner.active = None;
        }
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
