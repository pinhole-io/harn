use super::*;

impl TurnHub {
    pub(crate) async fn run_turn(self: &Arc<Self>, job: Job) {
        let command_id = job.command_id.clone();
        let conversation_id = self.conversation_id();
        let span = tracing::info_span!(
            "turn",
            conversation_id = conversation_id.as_str(),
            command_id = command_id.as_str(),
        );
        async {
            self.tool_state.begin(job.cancel.clone());
            let _tool_state = ActiveToolState(self.tool_state.as_ref());
            self.bus.set_command(&job.command_id).await;
            self.input
                .begin_turn(&job.command_id, job.cancel.clone())
                .await;
            self.client
                .begin_turn(&job.command_id, job.cancel.clone())
                .await;
            self.run_turn_inner(job).await;
            self.bus.clear_command().await;
        }
        .instrument(span)
        .await;
    }

    pub(super) async fn run_turn_inner(self: &Arc<Self>, job: Job) {
        let plugins = self.inner.lock().await.plugins.clone();
        for plugin in &plugins {
            plugin.prime_prompt(&job.prompt);
        }
        let _cancel_prime = CancelPrime(plugins.clone());
        if let Err(reason) = self.maybe_compact(&job.cancel).await {
            self.store_error(&job.command_id, reason.as_str()).await;
            return;
        }
        let (projection, tools) = {
            let inner = self.inner.lock().await;
            let projection = inner
                .session
                .as_ref()
                .and_then(|session| lock_session(session).ok().map(|guard| guard.projection()))
                .unwrap_or_else(empty_projection);
            let tools = if job.unattended {
                &self.unattended_tools
            } else {
                &self.tools
            };
            (projection, tools)
        };
        let context = PromptContext {
            user_text: &job.prompt,
            system_note: &projection.system_note,
            current_time: jiff::Timestamp::now(),
        };
        let identity = identity_text(self.agent, self.agents.as_ref());
        let mut prompt_slots = PromptSlots::with_identity(&identity);
        if let Err(reason) = prompt_slots.add(PromptSlot::StablePlugin, &self.client_prompt) {
            self.store_error(&job.command_id, reason).await;
            return;
        }
        let parent = self.conversation_id();
        if let Some(agents) = &self.agents
            && let Some(text) = agents.pending_result_prompt(&parent)
        {
            let child_ids = agents.pending_result_child_ids(&parent);
            let child = ChildReturnNotice {
                parent_id: &parent,
                child_text: &text,
                child_ids,
            };
            if let Err(err) = run_hook(&plugins, Hook::BeforeSubagentReturn(&child)).await {
                self.store_error(&job.command_id, err.message).await;
                return;
            }
        }
        if let Err(err) = run_prompt(&plugins, &context, &mut prompt_slots).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        let prompt = match PromptBuilder::new(context, prompt_slots).build() {
            Ok(prompt) => prompt,
            Err(reason) => {
                self.store_error(&job.command_id, reason).await;
                return;
            }
        };
        let mut prep = TurnPrep {
            messages: projection.messages.into_iter().map(to_turn).collect(),
        };
        if prep.messages.is_empty() && !job.images.is_empty() {
            prep.messages.push(TurnMessage {
                role: TurnRole::User,
                text: job.prompt.clone(),
                images: job.images.clone(),
            });
        }
        if let Err(err) = run_hook(&plugins, Hook::BeforeModel(&mut prep)).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        if job.cancel.is_cancelled() {
            self.publish_interaction(&crate::turns::plugin::InteractionEvent::TurnCancelled {
                stage: "before_model".into(),
            })
            .await;
            self.store_error(&job.command_id, TURN_CANCELLED).await;
            return;
        }
        let mut finished = match self.run_control(&job, &prep, &prompt, tools).await {
            Ok(finished) => finished,
            Err(reason) => {
                self.store_error(&job.command_id, reason.as_str()).await;
                return;
            }
        };
        for plugin in &plugins {
            let Some(note) = plugin.correct_reply(&finished.reply.text).await else {
                continue;
            };
            if finished.reply.text.contains(note.as_str()) {
                continue;
            }
            let addition = format!("\n\n{note}");
            finished.reply.text.push_str(&addition);
            if self
                .publish_delta(&job.command_id, &addition)
                .await
                .is_err()
            {
                tracing::warn!("failed to publish reply correction");
            }
        }
        let mut done = TurnDone {
            user_text: job.prompt.clone(),
            assistant_text: std::mem::take(&mut finished.reply.text),
        };
        if let Err(err) = run_hook(&plugins, Hook::AfterModel(&mut done)).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        tracing::debug!(
            user_bytes = done.user_text.len(),
            assistant_bytes = done.assistant_text.len(),
            "turn reply"
        );
        finished.reply.text = done.assistant_text;
        self.commit(&job.command_id, &finished).await;
    }

    /// Ask the user and publish the question on the live log.
    ///
    /// Plan approval runs after the draft model call has cleared its lane.
    /// This installs a lane only for the question, stores the request, then waits.
    pub(crate) async fn ask(
        &self,
        question: crate::plugins::user_input::InputQuestion,
    ) -> Result<crate::plugins::user_input::InputAnswer, &'static str> {
        let lane = Arc::new(PieceLane::new());
        self.input.install_lane(Arc::clone(&lane)).await;
        let outcome = async {
            let request = self.input.request(question);
            tokio::pin!(request);
            let primed = std::future::poll_fn(|cx| match request.as_mut().poll(cx) {
                std::task::Poll::Ready(result) => std::task::Poll::Ready(Some(result)),
                std::task::Poll::Pending => std::task::Poll::Ready(None),
            })
            .await;
            for piece in lane.take() {
                if let StreamPiece::Input(piece) = piece {
                    self.store_input(&piece.request)
                        .await
                        .map_err(|_| "input unavailable")?;
                }
            }
            let result = match primed {
                Some(result) => result,
                None => request.await,
            };
            result.map_err(|_| "input unavailable")
        }
        .await;
        self.input.clear_lane().await;
        outcome
    }

    /// One Act call with an explicit tool-round cap and failure tracker.
    pub(crate) async fn drive_limited(
        &self,
        job: &Job,
        prep: &TurnPrep,
        prompt: &PromptBlocks,
        tools: &superglue::tools::ToolRegistry,
        limit: ToolRoundLimit,
    ) -> Result<Finished, TurnStop> {
        let lane = Arc::new(PieceLane::new());
        self.bus.install_lane(Arc::clone(&lane)).await;
        self.input.install_lane(Arc::clone(&lane)).await;
        self.client.install_lane(Arc::clone(&lane)).await;
        let outcome = self
            .read_lane(
                job,
                prep,
                prompt,
                tools,
                Arc::clone(&lane),
                limit.max_tool_rounds,
                limit.failures,
                limit.answer_after_tool_cap,
            )
            .await;
        self.bus.clear_lane().await;
        self.input.clear_lane().await;
        self.client.clear_lane().await;
        outcome
    }

    pub(super) async fn flush_reasoning(
        &self,
        reason: &mut DeltaBuf,
        command_id: &str,
    ) -> Result<(), &'static str> {
        if let Some(piece) = reason.flush() {
            self.publish_reasoning(command_id, &piece).await?;
        }
        Ok(())
    }

    pub(super) async fn flush_text(
        &self,
        text: &mut DeltaBuf,
        command_id: &str,
    ) -> Result<(), &'static str> {
        if let Some(piece) = text.flush() {
            self.publish_delta(command_id, &piece).await?;
        }
        Ok(())
    }

    pub(crate) async fn publish_delta(
        &self,
        command_id: &str,
        text: &str,
    ) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.publish_live(SOURCE_SERVER, delta_event(text, command_id))
            .map_err(|()| ENCODE_FAILED)?;
        Ok(())
    }

    pub(super) async fn publish_reasoning(
        &self,
        command_id: &str,
        text: &str,
    ) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.publish_live(SOURCE_SERVER, reasoning_event(text, command_id))
            .map_err(|()| ENCODE_FAILED)?;
        Ok(())
    }
}
