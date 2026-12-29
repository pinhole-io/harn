//! One Harn conversation for an embedded caller.
//!
//! The HTTP server stays down. Mancer supplies memory. A tool ask is answered
//! once, by the caller.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{FrameDecoder, decode_message, submit_command};
use tokio::sync::Mutex;

use crate::server::log::CommandOutcome;
use crate::server::state::AppState;
use crate::turns::TurnHub;

mod dispatch;
mod line;
mod thread_model;

use line::{cap_lines, clip, lines_from};
#[cfg(test)]
use line::{known_ids, known_plugin_settings, window_plugins};
use thread_model::last_call_usage;

const SOURCE: &str = "mancer";
const ERROR_LIMIT: usize = 400;

/// One tool call that Harn cannot allow or deny by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolAsk {
    /// Tool name, such as `shell` or `write`.
    pub tool: String,
    /// Short text Harn shows for the ask.
    pub detail: String,
    /// Shell command, when the ask names one.
    pub command: Option<String>,
    /// Filesystem path, when the ask names one.
    pub path: Option<String>,
}

/// The caller's decision for one [`ToolAsk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolAnswer {
    /// Let the tool run.
    Allow,
    /// Block the tool.
    Deny,
}

/// Assistant text from one prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptReply {
    /// The full assistant message.
    pub text: String,
    /// True when [`Session::prompt`] already delivered at least one chunk.
    pub streamed: bool,
}

/// Failure while opening a session or running a prompt.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// A short reason. It does not include a secret.
    #[error("{0}")]
    Message(String),
}

impl RuntimeError {
    fn message(text: impl AsRef<str>) -> Self {
        Self::Message(clip(&crate::fault::sanitize(text.as_ref())))
    }
}

/// One row in the thread list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRow {
    /// Conversation id.
    pub id: String,
    /// First user prompt. Empty when the thread has no prompt yet.
    pub preview: String,
    /// UTC timestamp from the conversation store.
    pub updated_at: String,
    /// Absolute directory for this conversation.
    pub folder: String,
}

/// Who produced one transcript line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// The user's prompt.
    User,
    /// The assistant reply.
    Assistant,
    /// Model reasoning for that reply.
    Thinking,
    /// One tool call, result, or block.
    Tool,
}

/// One visible transcript line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadLine {
    /// The kind of line.
    pub kind: LineKind,
    /// Line text. Tool text is one short line.
    pub text: String,
}

/// Context window occupancy for one thread, in tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextUsage {
    /// Tokens currently occupying the model context window.
    pub used: u64,
    /// Total model context window capacity in tokens.
    pub size: u64,
    /// Last-call prompt tokens. Absent when the provider sent no usage.
    pub prompt: Option<u64>,
    /// Last-call cached prompt tokens. Absent when unknown.
    pub cached: Option<u64>,
}

/// Returns the model context window capacity in tokens for `model`.
#[must_use]
pub fn context_window(model: &str) -> u64 {
    u64::from(crate::turns::model_budget(model, None).context_tokens)
}

/// One live piece of a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnTrace {
    /// Assistant text.
    Text(String),
    /// Model reasoning.
    Thinking(String),
    /// A tool call, result, or block.
    Tool(String),
    /// The plan list. An empty list clears it.
    Plan(crate::plan_wire::PlanDraw),
    /// Context window occupancy reported after a model step.
    Usage {
        /// Tokens currently occupying the context window.
        used: u64,
        /// Total context window capacity in tokens.
        size: u64,
        /// Last-call prompt tokens. Absent when the provider sent no usage.
        prompt: Option<u64>,
        /// Last-call cached prompt tokens. Absent when unknown.
        cached: Option<u64>,
    },
}

/// The thread the window is showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadView {
    /// Conversation id.
    pub id: String,
    /// First user prompt. Empty when the thread has no prompt yet.
    pub preview: String,
    /// UTC timestamp from the conversation store.
    pub updated_at: String,
    /// Model for the next turn.
    pub model: String,
    /// Thinking level for the next turn.
    pub thinking: String,
    /// Absolute directory for this conversation.
    pub folder: String,
    /// Visible user and assistant lines, newest last.
    pub lines: Vec<ThreadLine>,
    /// Context window occupancy for this thread.
    pub usage: Option<ContextUsage>,
}

/// Model ids the picker can offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoices {
    /// Model for the next turn.
    pub current: String,
    /// Thinking level for the next turn.
    pub thinking: String,
    /// Catalog ids. Embedding models are left out.
    pub models: Vec<String>,
    /// Reasoning levels the active model accepts.
    pub levels: Vec<String>,
}

/// Levels the reasoning picker may offer for one model.
pub fn thinking_levels(model: &str) -> Vec<String> {
    crate::server::catalog::reasoning_levels(model)
}

/// `thinking` is allowed for `model` on a tool-using turn.
pub fn accepts_thinking(model: &str, thinking: &str) -> bool {
    crate::server::catalog::accepts_thinking(model, thinking)
}

/// `thinking` when `model` accepts it. Otherwise the first published level.
pub fn accepted_thinking(model: &str, thinking: &str) -> String {
    crate::server::catalog::accepted_thinking(model, thinking)
}

/// Non-embedding chat model ids from the gateway or the OpenAI list.
pub async fn model_catalog() -> Result<Vec<String>, RuntimeError> {
    let catalog = crate::server::catalog::fetch_model_catalog()
        .await
        .map_err(RuntimeError::message)?;
    Ok(catalog
        .models
        .into_iter()
        .filter(|id| !crate::turns::is_embedding_model(id))
        .collect())
}

/// Provider credentials configured with Harn's SuperGlue gateway route when present.
pub fn provider_credentials() -> superglue::providers::ProviderCredentials {
    crate::turns::provider_credentials()
}

/// Configured SuperGlue gateway base URL when both URL and key are valid.
pub fn gateway_base_url() -> Option<String> {
    crate::server::catalog::gateway_route().map(|(url, _)| url)
}

/// One conversation. Drop does not stop plugins. Call [`Session::shutdown`].
pub struct Session {
    hub: Mutex<Arc<TurnHub>>,
    state: Mutex<Option<AppState>>,
    next: AtomicU64,
    workspace: PathBuf,
    switch: Mutex<()>,
}

fn tool_line(name: &str, phase: i32, error: &str, arguments: &str) -> String {
    let phase = if phase == v1::ToolPhase::Call as i32 {
        "call"
    } else if phase == v1::ToolPhase::Result as i32 {
        "result"
    } else if phase == v1::ToolPhase::Blocked as i32 {
        "blocked"
    } else {
        "tool"
    };
    let detail = if error.is_empty() { arguments } else { error };
    let detail = one_line(detail, 180);
    if name.is_empty() && detail.is_empty() {
        return String::new();
    }
    if detail.is_empty() {
        format!("{name} {phase}")
    } else {
        format!("{name} {phase} {detail}")
    }
}

fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_chars(&flat, max)
}

fn clip_chars(text: &str, max: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > max {
            break;
        }
        out.push(ch);
    }
    out
}

fn same_workspace(folder: &str, workspace: &std::path::Path) -> bool {
    let folder = std::path::Path::new(folder);
    folder == workspace
}

struct CancelReader {
    hub: Option<Arc<TurnHub>>,
}

impl CancelReader {
    fn disarm(&mut self) {
        self.hub.take();
    }
}

impl Drop for CancelReader {
    fn drop(&mut self) {
        let Some(hub) = self.hub.take() else {
            return;
        };
        tokio::spawn(async move {
            hub.cancel_active().await;
        });
    }
}

fn push_row(
    rows: &mut Vec<ThreadRow>,
    id: String,
    preview: String,
    updated_at: String,
    folder: String,
) {
    if rows.iter().any(|row| row.id == id) {
        return;
    }
    rows.push(ThreadRow {
        id,
        preview,
        updated_at,
        folder,
    });
}

async fn view_of(hub: &TurnHub) -> Result<ThreadView, RuntimeError> {
    let snapshot = hub
        .snapshot()
        .await
        .ok_or_else(|| RuntimeError::message("conversation not found"))?;
    let id = if hub.conversation_id().is_empty() {
        snapshot.id.clone()
    } else {
        hub.conversation_id()
    };
    let folder = hub
        .workspace_path()
        .await
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let model = hub.current_model();
    let usage = snapshot_context_usage(&snapshot, &model);
    Ok(ThreadView {
        id,
        preview: snapshot.preview.clone(),
        updated_at: snapshot.updated_at.clone(),
        model,
        thinking: hub.current_thinking(),
        folder,
        lines: cap_lines(lines_from(&snapshot)),
        usage,
    })
}

fn snapshot_context_usage(snapshot: &v1::SessionSnapshot, model: &str) -> Option<ContextUsage> {
    let size = context_window(model);
    if size == 0 {
        return None;
    }
    let last = last_call_usage(snapshot);
    Some(ContextUsage {
        used: last.prompt.map(u64::from).unwrap_or(0),
        size,
        prompt: last.prompt.map(u64::from),
        cached: last.cached.map(u64::from),
    })
}

struct LastCallUsage {
    prompt: Option<u32>,
    cached: Option<u32>,
}

#[cfg(test)]
mod tests;
