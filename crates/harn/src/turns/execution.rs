use std::sync::Arc;

use harn_protocol::{assistant_with_usage, delta_event, error_event_for_command, reasoning_event};
use tokio::sync::Mutex;
use tracing::Instrument;

use super::agent::AgentSpec;
use super::completion::{CompleterError, CompletionRequest, PromptBlocks};
use super::control::FailureTracker;
use super::hub::{Finished, Job, TurnHub, TurnStop};
use super::limits::{DELTA_IDLE_MS, ENCODE_FAILED, TURN_CANCELLED};
use super::plugin::{
    ChildReturnNotice, Hook, TurnDone, TurnMessage, TurnPrep, TurnRole, cancel_prompt, run_hook,
    run_prompt,
};
use super::session::{commit_session, empty_projection, lock_session, phase_name, to_turn};
use super::stream::{DeltaBuf, PieceLane, StreamPiece, ToolPiece};
use crate::plugins::sessions::{AssistantDraft, ToolDraft};
use crate::prompting::{PromptBuilder, PromptContext, PromptSlot, PromptSlots};
use crate::server::log::SOURCE_SERVER;

pub(crate) fn identity_text(
    agent: &AgentSpec,
    agents: Option<&Arc<crate::plugins::agents::AgentCoordinator>>,
) -> String {
    if agent.primary
        && let Some(identity) = agents.and_then(|agents| agents.identity())
    {
        return identity;
    }
    agent.prompt.to_string()
}

struct CancelPrime(Vec<Arc<dyn super::plugin::TurnPlugin>>);

/// Tool-round cap for one [`TurnHub::drive_limited`] call.
pub(crate) struct ToolRoundLimit {
    pub(crate) max_tool_rounds: u32,
    pub(crate) failures: Arc<Mutex<FailureTracker>>,
    pub(crate) answer_after_tool_cap: bool,
}

impl Drop for CancelPrime {
    fn drop(&mut self) {
        cancel_prompt(&self.0);
    }
}

struct ActiveToolState<'a>(&'a super::plugin::RuntimeToolState);

impl Drop for ActiveToolState<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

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

    async fn run_turn_inner(self: &Arc<Self>, job: Job) {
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

    #[allow(clippy::too_many_arguments)]
    async fn read_lane(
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
    async fn absorb_piece(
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

    async fn flush_reasoning(
        &self,
        reason: &mut DeltaBuf,
        command_id: &str,
    ) -> Result<(), &'static str> {
        if let Some(piece) = reason.flush() {
            self.publish_reasoning(command_id, &piece).await?;
        }
        Ok(())
    }

    async fn flush_text(&self, text: &mut DeltaBuf, command_id: &str) -> Result<(), &'static str> {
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

    async fn publish_reasoning(&self, command_id: &str, text: &str) -> Result<(), &'static str> {
        let mut log = self.log.lock().await;
        log.publish_live(SOURCE_SERVER, reasoning_event(text, command_id))
            .map_err(|()| ENCODE_FAILED)?;
        Ok(())
    }

    async fn commit(&self, command_id: &str, finished: &Finished) {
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

    async fn store_tool(&self, piece: &ToolPiece) -> Result<(), &'static str> {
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

    async fn store_client(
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

    async fn store_input(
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};

    use super::identity_text;
    use crate::plugins::agents::AgentCoordinator;
    use crate::plugins::coding::{EXPLORER, HARN};

    #[test]
    fn a_lua_identity_replaces_the_primary_prompt() {
        let policy = Arc::new(RwLock::new(harn_lua::PolicySpec {
            identity: Some("Lua identity.".to_string()),
            ..harn_lua::PolicySpec::default()
        }));
        let agents = AgentCoordinator::with_policy(std::path::PathBuf::from("."), policy);
        assert_eq!(identity_text(&HARN, Some(&agents)), "Lua identity.");
        assert_eq!(identity_text(&EXPLORER, Some(&agents)), EXPLORER.prompt);
    }
}
