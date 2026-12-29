use super::*;

impl TurnHub {
    pub(crate) async fn store_error(&self, command_id: &str, reason: &str) {
        let reason = crate::fault::sanitize(reason);
        tracing::warn!(reason, "turn failed");
        {
            let inner = self.inner.lock().await;
            if let Some(session) = inner.session.clone()
                && lock_session(&session)
                    .and_then(|mut guard| guard.append_failure(&reason, command_id))
                    .is_ok()
            {
                let _ = commit_session(&session).await;
            }
        }
        let mut log = self.log.lock().await;
        if log
            .append_stored(SOURCE_SERVER, error_event_for_command(&reason, command_id))
            .is_err()
        {
            tracing::warn!("failed to encode event");
        }
    }

    pub(super) async fn store_tool(&self, piece: &ToolPiece) -> Result<(), &'static str> {
        let inner = self.inner.lock().await;
        let Some(session) = inner.session.clone() else {
            return Ok(());
        };
        let command_id = self.bus.command().await.unwrap_or_default();
        lock_session(&session)
            .and_then(|mut guard| {
                guard.append_tool(ToolDraft {
                    name: piece.name.clone(),
                    phase: phase_name(piece.point).to_string(),
                    ok: piece.ok,
                    error: piece.error.clone(),
                    arguments: piece.arguments.clone(),
                    command_id,
                    call_id: piece.call_id.clone(),
                    result: crate::fault::redact_secrets(&piece.result),
                })
            })
            .map_err(|err| err.client_reason())?;
        commit_session(&session)
            .await
            .map_err(|err| err.client_reason())?;
        Ok(())
    }

    pub(super) async fn store_client(
        &self,
        request: &harn_protocol::v1::ClientRequest,
    ) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.append_stored(
            SOURCE_SERVER,
            harn_protocol::client_request_event(request.clone()),
        )
        .map_err(|_| ENCODE_FAILED)?;
        Ok(())
    }

    pub(super) async fn store_input(
        &self,
        request: &harn_protocol::v1::InputRequest,
    ) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.append_stored(
            SOURCE_SERVER,
            harn_protocol::input_request_event(request.clone()),
        )
        .map_err(|_| ENCODE_FAILED)?;
        Ok(())
    }
}
