use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use harn_protocol::v1::{self, UiCommand};
use harn_protocol::{session_changed_event, user_prompt_event};
use tokio_util::sync::CancellationToken;

use super::hub::write_slot;
use super::hub::{ActiveTurn, Job, TurnHub};
use super::limits::{INVALID_MODEL, INVALID_THINKING, NO_TURN, TURN_FAILED, TURN_IN_PROGRESS};
use super::session::{lock_session, prompt_ok};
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
        let (prompt, unattended) = match &command.command {
            Some(v1::ui_command::Command::Submit(submit)) => {
                (submit.text.clone(), submit.unattended)
            }
            _ => return CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        };
        if !valid_token(&command.source) || !prompt_ok(&prompt) {
            return self.reject_stored(&command.command_id, INVALID_FIELD).await;
        }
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
                && let Err(err) = lock_session(session).append_user(&prompt)
            {
                return CommandOutcome::Ack(
                    log.rejection(&command.command_id, err.client_reason()),
                );
            }
            let event = user_prompt_event(&prompt, &command.command_id);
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
