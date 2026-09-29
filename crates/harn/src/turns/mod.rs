//! One in-flight model turn.
//!
//! Lock `inner` before `log`. Do not hold either lock across the model call.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::FutureExt;
use harn_protocol::v1::{self, UiCommand};
use harn_protocol::{
    assistant_with_usage, delta_event, error_event, reasoning_event, user_prompt_event,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

mod gate;
mod model;
mod plugin;

use crate::server::log::{
    CommandOutcome, EventLog, INVALID_COMMAND_ID, INVALID_FIELD, SOURCE_SERVER, valid_command_id,
    valid_token,
};
use plugin::{Hook, ToolPoint, TurnDone, TurnMessage, TurnPrep, TurnRole, run_hook};

pub(crate) use gate::{ToolBus, registry_from};
pub(crate) use model::SuperGlueCompleter;
pub(crate) use plugin::{MAX_PLUGINS, TurnPlugin, catalog, valid_plugin_id};
pub use plugin::{PluginReport, PluginStatus, plugin_report};

const MAX_PROMPT_BYTES: usize = 16 * 1024;
const MAX_REPLY_BYTES: usize = 64 * 1024;
const HISTORY_CAP: usize = 16;
const DELTA_CHARS: usize = 32;
const SYSTEM_PROMPT: &str = "You are Harn. Answer the user.";

const TURN_IN_PROGRESS: &str = "turn in progress";
const INVALID_MODEL: &str = "invalid model";
const INVALID_THINKING: &str = "invalid thinking level";
const NO_TURN: &str = "no turn";
const TURN_CANCELLED: &str = "turn cancelled";
const TURN_FAILED: &str = "turn failed";
const REPLY_TOO_LARGE: &str = "reply too large";
const ENCODE_FAILED: &str = "failed to encode event";

pub(crate) fn read_slot(slot: &std::sync::Mutex<String>) -> String {
    match slot.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

pub(crate) fn write_slot(slot: &std::sync::Mutex<String>, value: &str) {
    match slot.lock() {
        Ok(mut guard) => *guard = value.to_string(),
        Err(poisoned) => *poisoned.into_inner() = value.to_string(),
    }
}

/// Failure from the model call.
///
/// Detail strings are passed through [`crate::fault::safe_error`].
/// They do not carry the prompt, the key, or tool output.
pub(crate) enum CompleterError {
    /// The cancel token fired.
    Cancelled,
    /// The provider key is missing. The string names the provider, not the key.
    Credentials(String),
    /// The provider or tool round failed. The string is the cause.
    Failed(String),
    /// [`plugin::Hook::BeforeTool`] rejected the call.
    Plugin(String),
}

/// One streamed piece from the model or a tool call.
pub(crate) enum StreamPiece {
    /// Visible reply text.
    Text(String),
    /// Model reasoning. This is not part of the reply.
    Reasoning(String),
    /// A tool call, result, or block. `drive` stores this after the text ahead of it.
    Tool(ToolPiece),
}

/// One tool notice waiting on the turn lane.
pub(crate) struct ToolPiece {
    /// Tool name.
    pub(crate) name: String,
    /// Call, result, or blocked.
    pub(crate) point: ToolPoint,
    /// `true` when `point` is a successful result.
    pub(crate) ok: bool,
    /// Short reason when the call is blocked or the result is not ok.
    pub(crate) error: String,
    /// JSON arguments the model passed.
    pub(crate) arguments: String,
}

/// Ordered pieces for one turn. The turn loop is the only publisher.
pub(crate) struct PieceLane {
    pieces: std::sync::Mutex<Vec<StreamPiece>>,
    notify: tokio::sync::Notify,
}

impl PieceLane {
    pub(crate) fn new() -> Self {
        Self {
            pieces: std::sync::Mutex::new(Vec::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Append `piece` and wake the turn loop.
    pub(crate) fn push(&self, piece: StreamPiece) {
        match self.pieces.lock() {
            Ok(mut guard) => guard.push(piece),
            Err(poisoned) => poisoned.into_inner().push(piece),
        }
        self.notify.notify_one();
    }

    /// Take every piece pushed since the last take.
    pub(crate) fn take(&self) -> Vec<StreamPiece> {
        match self.pieces.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        }
    }

    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Token counts from the latest model call. Absent fields mean the provider sent none.
pub(crate) struct TokenCounts {
    pub prompt_tokens: u32,
    pub cached_tokens: u32,
}

/// One finished model call.
pub(crate) struct ModelReply {
    pub text: String,
    pub usage: Option<TokenCounts>,
}

/// Streams one reply. Tests supply a fake. Production uses SuperGlue.
pub(crate) trait Completer: Send + Sync {
    /// Push pieces on `lane`, then return the full reply.
    ///
    /// An empty `tools` registry uses a completion with no tool round.
    /// `usage` is the latest call, not a sum across tool rounds.
    fn complete<'a>(
        &'a self,
        system_prompt: &'a str,
        messages: &'a [TurnMessage],
        tools: &'a superglue::tools::ToolRegistry,
        cancel: CancellationToken,
        lane: Arc<PieceLane>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>>;
}

struct ActiveTurn {
    command_id: String,
    cancel: CancellationToken,
}

struct TurnInner {
    history: Vec<TurnMessage>,
    active: Option<ActiveTurn>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
}

enum TurnStop {
    Static(&'static str),
    Detail(String),
}

impl TurnStop {
    fn as_str(&self) -> &str {
        match self {
            Self::Static(text) => text,
            Self::Detail(text) => text,
        }
    }
}

impl From<&'static str> for TurnStop {
    fn from(text: &'static str) -> Self {
        Self::Static(text)
    }
}

struct Job {
    command_id: String,
    prompt: String,
    cancel: CancellationToken,
}

/// Transcript, plugin list, and the single active turn.
pub(crate) struct TurnHub {
    log: Arc<Mutex<EventLog>>,
    inner: Mutex<TurnInner>,
    completer: Arc<dyn Completer>,
    tools: superglue::tools::ToolRegistry,
    bus: Arc<ToolBus>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    model: Arc<std::sync::Mutex<String>>,
    /// Shared with [`SuperGlueCompleter`]. `complete` copies it at the start of the call.
    thinking: Arc<std::sync::Mutex<String>>,
}

impl TurnHub {
    /// Create a hub that shares `log` with the HTTP routes.
    pub(crate) fn new(
        log: Arc<Mutex<EventLog>>,
        completer: Arc<dyn Completer>,
        plugins: Vec<Arc<dyn TurnPlugin>>,
        tools: superglue::tools::ToolRegistry,
        bus: Arc<ToolBus>,
        model: Arc<std::sync::Mutex<String>>,
        thinking: Arc<std::sync::Mutex<String>>,
    ) -> Self {
        Self {
            log,
            inner: Mutex::new(TurnInner {
                history: Vec::new(),
                active: None,
                plugins,
            }),
            completer,
            tools,
            bus,
            model,
            thinking,
        }
    }

    /// Model name used for the next completion.
    pub(crate) fn current_model(&self) -> String {
        read_slot(&self.model)
    }

    /// Thinking level used for the next completion.
    pub(crate) fn current_thinking(&self) -> String {
        read_slot(&self.thinking)
    }

    /// Cancel the active model call. The turn task stores the error event.
    pub(crate) async fn cancel_active(&self) {
        let inner = self.inner.lock().await;
        if let Some(active) = &inner.active {
            active.cancel.cancel();
        }
    }

    /// Number of messages kept after the hard cap.
    #[cfg(test)]
    pub(crate) async fn history_len(&self) -> usize {
        self.inner.lock().await.history.len()
    }

    /// Dispatch submit and cancel. Other commands stay on [`EventLog::apply`].
    pub(crate) async fn handle(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        match &command.command {
            Some(v1::ui_command::Command::Submit(_)) => self.handle_submit(command).await,
            Some(v1::ui_command::Command::Cancel(_)) => self.handle_cancel(command).await,
            Some(v1::ui_command::Command::SetModel(_)) => self.handle_set_model(command).await,
            Some(v1::ui_command::Command::SetThinking(_)) => {
                self.handle_set_thinking(command).await
            }
            _ => CommandOutcome::BadRequest(INVALID_COMMAND_ID),
        }
    }

    async fn handle_submit(self: &Arc<Self>, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        let prompt = match &command.command {
            Some(v1::ui_command::Command::Submit(submit)) => submit.text.clone(),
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

    async fn handle_set_model(&self, command: UiCommand) -> CommandOutcome {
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
        write_slot(&self.model, &model);
        tracing::info!(model = %model, "model set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn handle_set_thinking(&self, command: UiCommand) -> CommandOutcome {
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
        write_slot(&self.thinking, &level);
        tracing::info!(thinking = %level, "thinking set");
        let ack = harn_protocol::v1::CommandAck {
            command_id: command.command_id.clone(),
            accepted: true,
            event_seq: log.last_seq(),
            error: String::new(),
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn handle_cancel(&self, command: UiCommand) -> CommandOutcome {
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
        };
        log.remember_ack(ack.clone());
        CommandOutcome::Ack(ack)
    }

    async fn reject_stored(&self, command_id: &str, reason: &'static str) -> CommandOutcome {
        let mut log = self.log.lock().await;
        if let Some(ack) = log.stored_ack(command_id) {
            return CommandOutcome::Ack(ack);
        }
        if !log.has_ack_room() {
            return CommandOutcome::Ack(log.rejection(command_id, "too many commands"));
        }
        CommandOutcome::Ack(log.store_rejection(command_id, reason))
    }

    async fn run_turn(&self, job: Job) {
        self.bus.set_command(&job.command_id).await;
        self.run_turn_inner(job).await;
        self.bus.clear_command().await;
    }

    async fn run_turn_inner(&self, job: Job) {
        let (plugins, history) = {
            let inner = self.inner.lock().await;
            (inner.plugins.clone(), inner.history.clone())
        };
        let mut prep = TurnPrep {
            messages: history,
            system_prompt: crate::rules::with_rules(SYSTEM_PROMPT, &job.prompt),
        };
        prep.messages.push(TurnMessage {
            role: TurnRole::User,
            text: job.prompt.clone(),
        });
        if let Err(err) = run_hook(&plugins, Hook::BeforeModel(&mut prep)).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        if job.cancel.is_cancelled() {
            self.store_error(&job.command_id, TURN_CANCELLED).await;
            return;
        }
        let reply = match self.drive(&job, &prep).await {
            Ok(reply) => reply,
            Err(reason) => {
                self.store_error(&job.command_id, reason.as_str()).await;
                return;
            }
        };
        let done = TurnDone {
            user_text: &job.prompt,
            assistant_text: &reply.text,
        };
        if let Err(err) = run_hook(&plugins, Hook::AfterModel(&done)).await {
            self.store_error(&job.command_id, err.message).await;
            return;
        }
        tracing::debug!(
            user_bytes = done.user_text.len(),
            assistant_bytes = done.assistant_text.len(),
            "turn reply"
        );
        self.commit(&job.command_id, prep.messages, reply).await;
    }

    async fn drive(&self, job: &Job, prep: &TurnPrep) -> Result<ModelReply, TurnStop> {
        let lane = Arc::new(PieceLane::new());
        self.bus.install_lane(Arc::clone(&lane)).await;
        let outcome = self.read_lane(job, prep, Arc::clone(&lane)).await;
        self.bus.clear_lane().await;
        outcome
    }

    async fn read_lane(
        &self,
        job: &Job,
        prep: &TurnPrep,
        lane: Arc<PieceLane>,
    ) -> Result<ModelReply, TurnStop> {
        let run = self.completer.complete(
            &prep.system_prompt,
            &prep.messages,
            &self.tools,
            job.cancel.clone(),
            Arc::clone(&lane),
        );
        tokio::pin!(run);
        let mut text_buf = DeltaBuf::default();
        let mut reason_buf = DeltaBuf::default();
        let mut result = None;
        loop {
            let notified = lane.notified();
            tokio::pin!(notified);
            let batch = lane.take();
            if batch.is_empty() {
                if result.is_some() {
                    break;
                }
                tokio::select! {
                    () = &mut notified => {}
                    value = &mut run, if result.is_none() => {
                        result = Some(value);
                    }
                }
                if text_buf.too_big {
                    job.cancel.cancel();
                }
                continue;
            }
            for piece in batch {
                self.absorb_piece(&mut text_buf, &mut reason_buf, &job.command_id, piece)
                    .await?;
                if text_buf.too_big {
                    job.cancel.cancel();
                }
            }
        }
        for piece in lane.take() {
            self.absorb_piece(&mut text_buf, &mut reason_buf, &job.command_id, piece)
                .await?;
        }
        self.flush_reasoning(&mut reason_buf, &job.command_id)
            .await?;
        self.flush_text(&mut text_buf, &job.command_id).await?;
        if text_buf.too_big {
            return Err(TurnStop::Static(REPLY_TOO_LARGE));
        }
        let value = match result {
            Some(value) => value,
            None => run.await,
        };
        match value {
            Ok(reply) if reply.text.len() > MAX_REPLY_BYTES => {
                Err(TurnStop::Static(REPLY_TOO_LARGE))
            }
            Ok(reply) => Ok(reply),
            Err(CompleterError::Cancelled) => Err(TurnStop::Static(TURN_CANCELLED)),
            Err(
                CompleterError::Credentials(message)
                | CompleterError::Failed(message)
                | CompleterError::Plugin(message),
            ) => Err(TurnStop::Detail(message)),
        }
    }

    async fn absorb_piece(
        &self,
        text: &mut DeltaBuf,
        reason: &mut DeltaBuf,
        command_id: &str,
        piece: StreamPiece,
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
                if reason.too_big {
                    return Ok(());
                }
                // Reply text already on the lane stays ahead of this thought.
                self.flush_text(text, command_id).await?;
                for piece in reason.push(&chunk) {
                    self.publish_reasoning(command_id, &piece).await?;
                }
                if reason.too_big {
                    tracing::warn!("reasoning truncated");
                }
            }
            StreamPiece::Tool(piece) => {
                // The tool follows the thinking and text that asked for it.
                self.flush_reasoning(reason, command_id).await?;
                self.flush_text(text, command_id).await?;
                self.bus.record_tool(piece).await;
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

    async fn publish_delta(&self, command_id: &str, text: &str) -> Result<(), &'static str> {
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

    async fn commit(&self, command_id: &str, mut messages: Vec<TurnMessage>, reply: ModelReply) {
        messages.push(TurnMessage {
            role: TurnRole::Assistant,
            text: reply.text.clone(),
        });
        while messages.len() > HISTORY_CAP {
            messages.remove(0);
        }
        {
            let mut inner = self.inner.lock().await;
            inner.history = messages;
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

    async fn store_error(&self, command_id: &str, reason: &str) {
        tracing::debug!(command_id, "turn failed");
        tracing::warn!(reason, "turn failed");
        let mut log = self.log.lock().await;
        if log
            .append_stored(SOURCE_SERVER, error_event(reason))
            .is_err()
        {
            tracing::warn!("failed to encode event");
        }
    }

    async fn clear_active(&self, command_id: &str) {
        self.bus.clear_command().await;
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

fn prompt_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_PROMPT_BYTES && !text.as_bytes().contains(&0)
}

#[derive(Default)]
struct DeltaBuf {
    pending: String,
    total: usize,
    too_big: bool,
}

impl DeltaBuf {
    fn push(&mut self, chunk: &str) -> Vec<String> {
        self.total = self.total.saturating_add(chunk.len());
        if self.total > MAX_REPLY_BYTES {
            self.too_big = true;
            return Vec::new();
        }
        self.pending.push_str(chunk);
        let mut out = Vec::new();
        while self.pending.chars().count() >= DELTA_CHARS {
            out.push(take_chars(&mut self.pending, DELTA_CHARS));
        }
        out
    }

    fn flush(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.pending))
        }
    }
}

fn take_chars(buf: &mut String, count: usize) -> String {
    let mut end = buf.len();
    for (seen, (idx, _)) in buf.char_indices().enumerate() {
        if seen == count {
            end = idx;
            break;
        }
    }
    buf.drain(..end).collect()
}

#[cfg(test)]
mod tests;
