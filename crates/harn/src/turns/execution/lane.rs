use super::*;

impl TurnHub {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn read_lane(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
        lane: Arc<PieceLane>,
        max_tool_rounds: u32,
        failures: Arc<Mutex<FailureTracker>>,
        answer_after_tool_cap: bool,
    ) -> Result<Finished, TurnStop> {
        let model = self.current_model();
        let thinking = self.current_thinking();
        let rounds = if max_tool_rounds == 0 {
            0
        } else {
            max_tool_rounds.min(self.max_tool_rounds)
        };
        // A repeated tool failure stops this call. The job token stays active
        // so a plan or code graph can still finish.
        let call_cancel = job.cancel.child_token();
        let run = self.completer.complete(CompletionRequest {
            prompt,
            messages: &prep.messages,
            tools,
            model: &model,
            thinking: &thinking,
            max_tool_rounds: rounds,
            cancel: call_cancel.clone(),
            lane: Arc::clone(&lane),
            steering: Arc::clone(&self.steering),
            answer_after_tool_cap,
        });
        tokio::pin!(run);
        // Reply text and reasoning have no byte cap. A long turn must stay intact.
        let mut text_buf = DeltaBuf::default();
        let mut reason_buf = DeltaBuf::default();
        let mut reasoning = String::new();
        let mut result = None;
        loop {
            let notified = lane.notified();
            tokio::pin!(notified);
            let batch = lane.take();
            if batch.is_empty() {
                if result.is_some() {
                    break;
                }
                let pending = text_buf.has_pending() || reason_buf.has_pending();
                tokio::select! {
                    () = &mut notified => {}
                    () = tokio::time::sleep(std::time::Duration::from_millis(DELTA_IDLE_MS)),
                        if pending => {
                        self.flush_reasoning(&mut reason_buf, &job.command_id)
                            .await?;
                        self.flush_text(&mut text_buf, &job.command_id).await?;
                    }
                    value = &mut run, if result.is_none() => {
                        result = Some(value);
                    }
                }
                continue;
            }
            for piece in batch {
                self.absorb_piece(
                    &mut text_buf,
                    &mut reason_buf,
                    &mut reasoning,
                    &job.command_id,
                    piece,
                    &call_cancel,
                    &failures,
                )
                .await?;
            }
        }
        for piece in lane.take() {
            self.absorb_piece(
                &mut text_buf,
                &mut reason_buf,
                &mut reasoning,
                &job.command_id,
                piece,
                &call_cancel,
                &failures,
            )
            .await?;
        }
        self.flush_reasoning(&mut reason_buf, &job.command_id)
            .await?;
        self.flush_text(&mut text_buf, &job.command_id).await?;
        let value = match result {
            Some(value) => value,
            None => run.await,
        };
        match value {
            Ok(reply) => Ok(Finished { reply, reasoning }),
            Err(CompleterError::Cancelled) if job.cancel.is_cancelled() => {
                self.publish_interaction(&crate::turns::plugin::InteractionEvent::TurnCancelled {
                    stage: "model".into(),
                })
                .await;
                Err(TurnStop::Static(TURN_CANCELLED))
            }
            Err(CompleterError::Cancelled) => {
                Err(TurnStop::Static("stopped: the same tool failure repeated"))
            }
            Err(
                CompleterError::Credentials(message)
                | CompleterError::Failed(message)
                | CompleterError::Plugin(message),
            ) => Err(TurnStop::Detail(message)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn absorb_piece(
        &self,
        text: &mut DeltaBuf,
        reason: &mut DeltaBuf,
        reasoning: &mut String,
        command_id: &str,
        piece: StreamPiece,
        cancel: &tokio_util::sync::CancellationToken,
        failures: &Mutex<FailureTracker>,
    ) -> Result<(), &'static str> {
        match piece {
            StreamPiece::Text(chunk) => {
                // Thinking from this step stays ahead of the reply text.
                self.flush_reasoning(reason, command_id).await?;
                for piece in text.push(&chunk) {
                    self.publish_delta(command_id, &piece).await?;
                }
            }
            StreamPiece::Reasoning(chunk) => {
                reasoning.push_str(&chunk);
                // Reply text already on the lane stays ahead of this thought.
                self.flush_text(text, command_id).await?;
                for piece in reason.push(&chunk) {
                    self.publish_reasoning(command_id, &piece).await?;
                }
            }
            StreamPiece::Tool(piece) => {
                // The tool follows the thinking and text that asked for it.
                self.flush_reasoning(reason, command_id).await?;
                self.flush_text(text, command_id).await?;
                if !piece.ok && piece.name != "agents" {
                    // `agents` uses skip-on-error. The error is data for the lead.
                    // A repeated bad call must not cancel the turn.
                    let stuck =
                        failures
                            .lock()
                            .await
                            .note(&piece.name, &piece.error, &piece.arguments);
                    if stuck {
                        cancel.cancel();
                    }
                }
                self.store_tool(&piece).await?;
                self.bus.record_tool(piece).await;
            }
            StreamPiece::Input(piece) => {
                self.flush_reasoning(reason, command_id).await?;
                self.flush_text(text, command_id).await?;
                self.store_input(&piece.request).await?;
            }
            StreamPiece::Client(piece) => {
                self.flush_reasoning(reason, command_id).await?;
                self.flush_text(text, command_id).await?;
                self.store_client(&piece.request).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn commit(&self, command_id: &str, finished: &Finished) {
        let reply = &finished.reply;
        {
            let inner = self.inner.lock().await;
            let draft = AssistantDraft {
                text: reply.text.clone(),
                model: self.current_model(),
                thinking: self.current_thinking(),
                reasoning: finished.reasoning.clone(),
                prompt_tokens: reply.usage.as_ref().map(|usage| usage.prompt_tokens),
                cached_tokens: reply.usage.as_ref().map(|usage| usage.cached_tokens),
                command_id: command_id.to_string(),
            };
            if let Some(session) = inner.session.clone() {
                if let Err(err) =
                    lock_session(&session).and_then(|mut guard| guard.append_assistant(draft))
                {
                    tracing::warn!(reason = err.client_reason(), "session append failed");
                } else if let Err(err) = commit_session(&session).await {
                    tracing::warn!(reason = err.client_reason(), "session append failed");
                }
            }
        }
        let prompt_tokens = reply.usage.as_ref().map(|usage| usage.prompt_tokens);
        let cached_tokens = reply.usage.as_ref().map(|usage| usage.cached_tokens);
        let event = assistant_with_usage(
            &reply.text,
            command_id,
            prompt_tokens,
            reply.usage.as_ref().map(|usage| usage.cached_tokens),
        );
        let mut log = self.log.lock().await;
        if log.append_stored(SOURCE_SERVER, event).is_err() {
            tracing::warn!("failed to encode event");
        } else {
            tracing::info!(
                event_seq = log.last_seq(),
                prompt_tokens,
                cached_tokens,
                "turn finished"
            );
        }
    }
}
