//! One Harn conversation for an embedded caller.
//!
//! The HTTP server stays down. Porque recalls and stores memory when the
//! `porque` feature is on. A tool ask is answered once, by the caller.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{FrameDecoder, decode_message, submit_command};
use tokio::sync::Mutex;

use crate::server::log::CommandOutcome;
use crate::server::state::AppState;
use crate::turns::TurnHub;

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
        Self::Message(clip(text.as_ref()))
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
}

/// One visible transcript line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadLine {
    /// True when the line is the user's text.
    pub user: bool,
    /// Line text.
    pub text: String,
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
    /// Visible user and assistant lines, newest last.
    pub lines: Vec<ThreadLine>,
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

/// One conversation. Drop does not stop plugins. Call [`Session::shutdown`].
pub struct Session {
    hub: Mutex<Arc<TurnHub>>,
    state: Mutex<Option<AppState>>,
    next: AtomicU64,
    workspace: PathBuf,
}

impl Session {
    /// Open one conversation in `workspace`.
    ///
    /// Settings come from Harn's config. Porque is enabled. Child agents and
    /// the scheduler stay off. A missing Porque backend fails here.
    pub async fn open(workspace: &Path) -> Result<Self, RuntimeError> {
        let config = crate::Config::load(crate::CliOverrides::default())
            .map_err(|error| RuntimeError::message(crate::fault::safe_error(&error)))?;
        let context = crate::turns::PluginContext::from_environment();
        let catalog = crate::turns::catalog_with(&context)
            .map_err(|error| RuntimeError::message(error.message))?;
        let known = catalog.ids();
        let plugins = window_plugins(&config.plugins, &known);
        let plugin_settings = known_plugin_settings(&config.plugin_settings, &known);
        let mut capabilities = config.capabilities.clone();
        capabilities.skip_approvals = false;
        let store = match config.file_store() {
            Ok(store) => Some(Arc::new(store)),
            Err(crate::ConfigError::PathUnavailable) => None,
            Err(error) => {
                return Err(RuntimeError::message(crate::fault::safe_error(&error)));
            }
        };
        let host_bins = harn_sandbox::HostBins::parse(config.host_bins.iter().map(String::as_str))
            .map_err(|_| RuntimeError::message("invalid host bin"))?;
        let state = crate::server::state::boot_with_model(crate::server::state::ModelBoot {
            model: &config.model,
            plugin_ids: &plugins,
            thinking: &config.thinking,
            max_tool_rounds: config.max_tool_rounds,
            tool_loop_rounds: config.tool_loop_rounds,
            coordination: crate::config::CoordinationMode::Single,
            swarm: config.swarm,
            capabilities: &capabilities,
            plugin_settings: &plugin_settings,
            config_store: store,
            host_bins,
            shell_host: config.shell_host,
            delegate_client: false,
        })
        .await
        .map_err(|error| RuntimeError::message(crate::fault::safe_error(&error)))?;
        let workspace = crate::turns::validate_workspace(&workspace.to_string_lossy())
            .map_err(RuntimeError::message)?;
        let hub = match state
            .conversations
            .create_with_client(
                crate::plugins::sessions::ConversationVisibility::User,
                crate::plugins::sessions::ConversationOrigin::User,
                Some(workspace.clone()),
                crate::turns::ClientOffer::default(),
            )
            .await
        {
            Ok(hub) => hub,
            Err(error) => {
                state.shutdown_resources().await;
                return Err(RuntimeError::message(error.message()));
            }
        };
        Ok(Self {
            hub: Mutex::new(hub),
            state: Mutex::new(Some(state)),
            next: AtomicU64::new(1),
            workspace,
        })
    }

    /// User conversations in this workspace, newest first.
    pub async fn threads(&self) -> Result<Vec<ThreadRow>, RuntimeError> {
        let conversations = self.conversations().await?;
        let listed = conversations
            .list(false)
            .await
            .map_err(|error| RuntimeError::message(error.message()))?;
        let mut rows = Vec::new();
        for summary in listed.conversations {
            if !self.same_workspace(&summary.cwd) {
                continue;
            }
            push_row(&mut rows, summary.id, summary.preview, summary.updated_at);
        }
        let disk = crate::plugins::sessions::Conversation::list_summaries(
            &crate::plugins::sessions::session_root(),
            &self.workspace.to_string_lossy(),
            false,
        );
        for summary in disk {
            push_row(&mut rows, summary.id, summary.preview, summary.updated_at);
        }
        rows.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(rows)
    }

    /// Focus `id`, or create a thread when `id` is empty.
    pub async fn open_thread(&self, id: Option<&str>) -> Result<ThreadView, RuntimeError> {
        let conversations = self.conversations().await?;
        let current = self.hub.lock().await.clone();
        if !current.is_idle().await {
            return Err(RuntimeError::message("a turn is already running"));
        }
        let hub = match id {
            Some(id) => conversations
                .open_with_client(id, crate::turns::ClientOffer::default())
                .await
                .map_err(|error| RuntimeError::message(error.message()))?,
            None => conversations
                .create_with_client(
                    crate::plugins::sessions::ConversationVisibility::User,
                    crate::plugins::sessions::ConversationOrigin::User,
                    Some(self.workspace.clone()),
                    crate::turns::ClientOffer::default(),
                )
                .await
                .map_err(|error| RuntimeError::message(error.message()))?,
        };
        let view = view_of(&hub).await?;
        *self.hub.lock().await = hub;
        Ok(view)
    }

    /// Remove one thread. When it was active, the result is the thread now on screen.
    pub async fn delete_thread(&self, id: &str) -> Result<Option<ThreadView>, RuntimeError> {
        let conversations = self.conversations().await?;
        let current = self.hub.lock().await.clone();
        if !current.is_idle().await {
            return Err(RuntimeError::message("a turn is already running"));
        }
        let active = current.conversation_id.clone();
        conversations
            .delete(id)
            .await
            .map_err(|error| RuntimeError::message(error.message()))?;
        if active != id {
            return Ok(None);
        }
        let rows = self.threads().await?;
        let next = rows.into_iter().find(|row| row.id != id);
        let view = match next {
            Some(row) => self.open_thread(Some(&row.id)).await?,
            None => self.open_thread(None).await?,
        };
        Ok(Some(view))
    }

    /// Catalog ids and the model on the active thread.
    ///
    /// A catalog failure returns an error. The active model stays as it was.
    pub async fn models(&self) -> Result<ModelChoices, RuntimeError> {
        let hub = self.hub.lock().await.clone();
        let catalog = crate::server::catalog::fetch_model_catalog()
            .await
            .map_err(|_| RuntimeError::message("model catalog failed"))?;
        let current = hub.current_model();
        Ok(ModelChoices {
            current: current.clone(),
            thinking: hub.current_thinking(),
            models: catalog
                .models
                .into_iter()
                .filter(|id| !crate::turns::is_embedding_model(id))
                .collect(),
            levels: thinking_levels(&current),
        })
    }

    /// Set the model on the active thread.
    ///
    /// The returned list is the reasoning levels for that model.
    pub async fn set_model(&self, model: &str) -> Result<Vec<String>, RuntimeError> {
        let hub = self.hub.lock().await.clone();
        if !hub.is_idle().await {
            return Err(RuntimeError::message("a turn is already running"));
        }
        let command = harn_protocol::set_model_command(&self.fresh_id(), model, SOURCE);
        match hub.handle(command).await {
            CommandOutcome::Ack(ack) if ack.accepted => Ok(()),
            CommandOutcome::Ack(ack) => Err(RuntimeError::message(if ack.error.is_empty() {
                "invalid model"
            } else {
                ack.error.as_str()
            })),
            CommandOutcome::BadRequest(reason) => Err(RuntimeError::message(reason)),
        }?;
        Ok(thinking_levels(model))
    }

    /// Set the reasoning level on the active thread.
    pub async fn set_thinking(&self, level: &str) -> Result<(), RuntimeError> {
        let hub = self.hub.lock().await.clone();
        if !hub.is_idle().await {
            return Err(RuntimeError::message("a turn is already running"));
        }
        let command = harn_protocol::set_thinking_command(&self.fresh_id(), level, SOURCE);
        match hub.handle(command).await {
            CommandOutcome::Ack(ack) if ack.accepted => Ok(()),
            CommandOutcome::Ack(ack) => Err(RuntimeError::message(if ack.error.is_empty() {
                "invalid thinking level"
            } else {
                ack.error.as_str()
            })),
            CommandOutcome::BadRequest(reason) => Err(RuntimeError::message(reason)),
        }
    }

    /// At most 20 workspace paths for an `@` query.
    pub async fn paths(&self, query: &str) -> Result<Vec<String>, RuntimeError> {
        let paths = crate::plugins::tools_core::mention_paths().await;
        Ok(filter_paths(query, &paths))
    }

    /// Run one prompt.
    ///
    /// `on_text` receives each assistant chunk. `on_ask` answers one tool ask.
    /// Harn's own deny does not call `on_ask`.
    pub async fn prompt<F, A>(
        &self,
        text: &str,
        mut on_text: F,
        on_ask: A,
    ) -> Result<PromptReply, RuntimeError>
    where
        F: FnMut(&str) + Send,
        A: Fn(ToolAsk) -> ToolAnswer + Send + Sync + 'static,
    {
        let hub = self.hub.lock().await.clone();
        let command_id = self.fresh_id();
        let subscription = {
            let log = hub.log.lock().await;
            log.subscribe(log.last_seq())
        };
        if subscription.gap {
            return Err(RuntimeError::message("event stream lagged"));
        }
        let outcome = hub.handle(submit_command(&command_id, text, SOURCE)).await;
        let CommandOutcome::Ack(ack) = outcome else {
            return Err(RuntimeError::message("the prompt was rejected"));
        };
        if !ack.accepted {
            let reason = if ack.error.is_empty() {
                "the prompt was rejected"
            } else {
                ack.error.as_str()
            };
            return Err(RuntimeError::message(reason));
        }
        let on_ask = Arc::new(on_ask);
        let mut streamed = false;
        let mut replay = subscription.replay.into_iter();
        let mut live = subscription.live;
        loop {
            let frame = if let Some(event) = replay.next() {
                event.frame
            } else {
                match live.recv().await {
                    Ok(event) => event.frame,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        return Err(RuntimeError::message("event stream lagged"));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Err(RuntimeError::message("the turn ended"));
                    }
                }
            };
            let Some(envelope) = decode_frame(&frame) else {
                continue;
            };
            if let Some(reply) = self
                .dispatch(
                    &hub,
                    &command_id,
                    envelope,
                    &mut on_text,
                    &on_ask,
                    &mut streamed,
                )
                .await?
            {
                return Ok(PromptReply {
                    text: reply,
                    streamed,
                });
            }
        }
    }

    /// Stop the conversation and the plugins.
    pub async fn shutdown(&self) {
        if let Some(state) = self.state.lock().await.take() {
            state.shutdown_resources().await;
            return;
        }
        self.hub.lock().await.shutdown().await;
    }

    async fn conversations(&self) -> Result<Arc<crate::turns::ConversationManager>, RuntimeError> {
        self.state
            .lock()
            .await
            .as_ref()
            .map(|state| Arc::clone(&state.conversations))
            .ok_or_else(|| RuntimeError::message("sessions plugin is disabled"))
    }

    fn same_workspace(&self, cwd: &str) -> bool {
        if cwd.is_empty() {
            return false;
        }
        if cwd == self.workspace.to_string_lossy() {
            return true;
        }
        let Ok(left) = Path::new(cwd).canonicalize() else {
            return false;
        };
        let Ok(right) = self.workspace.canonicalize() else {
            return false;
        };
        left == right
    }

    fn fresh_id(&self) -> String {
        format!("m{}", self.next.fetch_add(1, Ordering::Relaxed))
    }

    async fn dispatch<F>(
        &self,
        hub: &Arc<TurnHub>,
        command_id: &str,
        envelope: AgentEventEnvelope,
        on_text: &mut F,
        on_ask: &Arc<impl Fn(ToolAsk) -> ToolAnswer + Send + Sync + 'static>,
        streamed: &mut bool,
    ) -> Result<Option<String>, RuntimeError>
    where
        F: FnMut(&str),
    {
        let Some(event) = envelope
            .event
            .as_ref()
            .and_then(|event| event.event.as_ref())
        else {
            return Ok(None);
        };
        match event {
            v1::agent_event::Event::Delta(delta) if delta.command_id == command_id => {
                if !delta.text.is_empty() {
                    on_text(&delta.text);
                    *streamed = true;
                }
                Ok(None)
            }
            v1::agent_event::Event::Assistant(reply) if reply.command_id == command_id => {
                Ok(Some(reply.text.clone()))
            }
            v1::agent_event::Event::Error(error) if error.command_id == command_id => {
                Err(RuntimeError::message(&error.message))
            }
            v1::agent_event::Event::PromptCancelled(cancelled)
                if cancelled.command_id == command_id =>
            {
                Err(RuntimeError::message("the turn was cancelled"))
            }
            v1::agent_event::Event::InputRequest(request) if request.command_id == command_id => {
                self.answer_input(hub, request, on_ask).await?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    async fn answer_input(
        &self,
        hub: &Arc<TurnHub>,
        request: &v1::InputRequest,
        on_ask: &Arc<impl Fn(ToolAsk) -> ToolAnswer + Send + Sync + 'static>,
    ) -> Result<(), RuntimeError> {
        let command = match request.question.as_ref() {
            Some(v1::input_request::Question::Approval(approval)) => {
                let ask = tool_ask(approval);
                let callback = Arc::clone(on_ask);
                let answer = tokio::task::spawn_blocking(move || callback(ask))
                    .await
                    .unwrap_or(ToolAnswer::Deny);
                approval_command(&self.fresh_id(), &request.request_id, answer)
            }
            _ => harn_protocol::answer_cancelled_command(
                &self.fresh_id(),
                &request.request_id,
                SOURCE,
            ),
        };
        match hub.handle(command).await {
            CommandOutcome::Ack(ack) if ack.accepted => Ok(()),
            CommandOutcome::Ack(ack) => Err(RuntimeError::message(if ack.error.is_empty() {
                "tool approval failed"
            } else {
                ack.error.as_str()
            })),
            CommandOutcome::BadRequest(reason) => Err(RuntimeError::message(reason)),
        }
    }
}

fn push_row(rows: &mut Vec<ThreadRow>, id: String, preview: String, updated_at: String) {
    if rows.iter().any(|row| row.id == id) {
        return;
    }
    rows.push(ThreadRow {
        id,
        preview,
        updated_at,
    });
}

async fn view_of(hub: &TurnHub) -> Result<ThreadView, RuntimeError> {
    let snapshot = hub
        .snapshot()
        .await
        .ok_or_else(|| RuntimeError::message("conversation not found"))?;
    let id = if hub.conversation_id.is_empty() {
        snapshot.id.clone()
    } else {
        hub.conversation_id.clone()
    };
    Ok(ThreadView {
        id,
        preview: snapshot.preview.clone(),
        updated_at: snapshot.updated_at.clone(),
        model: hub.current_model(),
        thinking: hub.current_thinking(),
        lines: cap_lines(lines_from(&snapshot)),
    })
}

fn lines_from(snapshot: &v1::SessionSnapshot) -> Vec<ThreadLine> {
    let mut by_id = std::collections::HashMap::new();
    for entry in &snapshot.entries {
        by_id.insert(entry.id.as_str(), entry);
    }
    let mut chain = Vec::new();
    let mut cursor = snapshot.leaf_id.as_str();
    let mut guard = 0usize;
    while !cursor.is_empty() && guard < 10_000 {
        let Some(entry) = by_id.get(cursor) else {
            break;
        };
        chain.push(*entry);
        cursor = entry.parent_id.as_str();
        guard += 1;
    }
    chain.reverse();
    let mut lines = Vec::new();
    for entry in chain {
        match entry.body.as_ref() {
            Some(v1::session_entry::Body::User(user)) if !user.text.is_empty() => {
                lines.push(ThreadLine {
                    user: true,
                    text: user.text.clone(),
                });
            }
            Some(v1::session_entry::Body::Assistant(reply)) if !reply.text.is_empty() => {
                lines.push(ThreadLine {
                    user: false,
                    text: reply.text.clone(),
                });
            }
            _ => {}
        }
    }
    lines
}

fn cap_lines(lines: Vec<ThreadLine>) -> Vec<ThreadLine> {
    const MAX_BYTES: usize = 256 * 1024;
    const MAX_LINES: usize = 200;
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for line in lines.into_iter().rev() {
        if kept.len() == MAX_LINES {
            break;
        }
        let next = bytes.saturating_add(line.text.len());
        if next > MAX_BYTES && !kept.is_empty() {
            break;
        }
        bytes = next;
        kept.push(line);
    }
    kept.reverse();
    kept
}

fn filter_paths(query: &str, paths: &[String]) -> Vec<String> {
    const MAX: usize = 20;
    let needle = query.trim().to_lowercase();
    let mut starts = Vec::new();
    let mut rest = Vec::new();
    for path in paths {
        let lower = path.to_lowercase();
        if needle.is_empty() || lower.starts_with(&needle) || name_starts(&lower, &needle) {
            starts.push(path.clone());
        } else if lower.contains(&needle) {
            rest.push(path.clone());
        }
        if needle.is_empty() && starts.len() == MAX {
            break;
        }
    }
    starts.truncate(MAX);
    if starts.len() < MAX {
        let room = MAX - starts.len();
        starts.extend(rest.into_iter().take(room));
    }
    starts
}

fn name_starts(path: &str, needle: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.trim_end_matches('/');
    name.starts_with(needle)
}

fn tool_ask(approval: &v1::ApprovalQuestion) -> ToolAsk {
    let path = approval
        .resources
        .iter()
        .find(|resource| resource.starts_with('/'))
        .cloned();
    ToolAsk {
        tool: approval.tool.clone(),
        detail: approval.detail.clone(),
        command: None,
        path,
    }
}

fn approval_command(command_id: &str, request_id: &str, answer: ToolAnswer) -> v1::UiCommand {
    let decision = match answer {
        ToolAnswer::Allow => v1::ApprovalDecision::Allow,
        ToolAnswer::Deny => v1::ApprovalDecision::Deny,
    };
    v1::UiCommand {
        command_id: command_id.to_string(),
        source: SOURCE.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Approval(v1::ApprovalAnswer {
                decision: decision as i32,
                scope: v1::ApprovalScope::Once as i32,
            })),
            agent_id: String::new(),
        })),
    }
}

const NOT_IN_WINDOW: &[&str] = &["agents", "dispatcher"];

fn window_plugins(ids: &[String], known: &[&str]) -> Vec<String> {
    let mut plugins = known_ids(ids, known);
    plugins.retain(|id| !NOT_IN_WINDOW.contains(&id.as_str()));
    ensure_plugin(&mut plugins, "sessions");
    ensure_plugin(&mut plugins, "porque");
    plugins
}

fn known_ids(ids: &[String], known: &[&str]) -> Vec<String> {
    ids.iter()
        .filter(|id| known.iter().any(|name| *name == id.as_str()))
        .cloned()
        .collect()
}

fn known_plugin_settings(
    settings: &crate::turns::PluginSettings,
    known: &[&str],
) -> crate::turns::PluginSettings {
    settings
        .iter()
        .filter(|(id, _)| known.iter().any(|name| *name == id.as_str()))
        .map(|(id, values)| (id.clone(), values.clone()))
        .collect()
}

fn ensure_plugin(plugins: &mut Vec<String>, id: &str) {
    if plugins.iter().any(|plugin| plugin == id) {
        return;
    }
    plugins.push(id.to_string());
}

fn decode_frame(frame: &[u8]) -> Option<AgentEventEnvelope> {
    let mut decoder = FrameDecoder::new();
    let payloads = decoder.push(frame).ok()?;
    let payload = payloads.first()?;
    decode_message(payload).ok()
}

fn clip(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > ERROR_LIMIT {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::turns::{
        ClientBroker, Completer, CompleterError, CompletionRequest, ContextWindows, ModelReply,
        ModelSlots, RuntimeToolState, ToolBus, ToolSelection, TurnHubConfig, registry_from_plugins,
        registry_from_selected,
    };

    struct ShellOnce {
        invoked: AtomicBool,
    }

    impl Completer for ShellOnce {
        fn complete<'a>(
            &'a self,
            request: CompletionRequest<'a>,
        ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Box::pin(async {
                    Ok(ModelReply {
                        text: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
                        usage: None,
                    })
                });
            }
            let CompletionRequest { tools, lane, .. } = request;
            let first = !self.invoked.swap(true, Ordering::SeqCst);
            Box::pin(async move {
                if first {
                    let _ = tools
                        .invoke("shell", serde_json::json!({"command": "echo hello"}))
                        .await;
                }
                lane.push(crate::turns::StreamPiece::Text("noted".to_string()));
                Ok(ModelReply {
                    text: "noted".to_string(),
                    usage: None,
                })
            })
        }
    }

    async fn open_for_test(workspace: PathBuf) -> Result<Session, RuntimeError> {
        let plugins: Vec<Arc<dyn crate::turns::TurnPlugin>> = vec![
            Arc::new(crate::plugins::sessions::Sessions::memory(
                workspace.to_string_lossy().as_ref(),
            )),
            Arc::new(crate::plugins::tools_core::ToolsCore::new(
                workspace.clone(),
            )),
        ];
        let mut log = crate::server::log::EventLog::new();
        log.record_ready("srv", "0.1.0")
            .map_err(|_| RuntimeError::message("the event log was not ready"))?;
        let log = Arc::new(Mutex::new(log));
        let input = Arc::new(crate::plugins::user_input::InputBroker::new());
        let bus = Arc::new(ToolBus::new(Arc::clone(&log), String::new()));
        let approval = Arc::new(
            crate::turns::ApprovalPolicy::with_rules(&workspace, Vec::new())
                .gate(Arc::clone(&input), true),
        );
        let tools = registry_from_selected(
            &plugins,
            Arc::clone(&bus),
            Arc::clone(&approval),
            ToolSelection::All,
        )
        .await
        .map_err(|error| RuntimeError::message(error.message))?;
        let unattended = registry_from_selected(
            &plugins,
            Arc::clone(&bus),
            Arc::new(
                crate::turns::ApprovalPolicy::with_rules(&workspace, Vec::new())
                    .gate(Arc::clone(&input), false),
            ),
            ToolSelection::AllExcept(&["ask_user"]),
        )
        .await
        .map_err(|error| RuntimeError::message(error.message))?;
        let model = Arc::new(std::sync::Mutex::new(
            crate::config::DEFAULT_MODEL.to_string(),
        ));
        let thinking = Arc::new(std::sync::Mutex::new(
            crate::config::DEFAULT_THINKING.to_string(),
        ));
        let workflows = registry_from_plugins(&plugins, 4).map_err(RuntimeError::message)?;
        let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
            log,
            completer: Arc::new(ShellOnce {
                invoked: AtomicBool::new(false),
            }),
            plugins,
            tools,
            unattended_tools: unattended,
            bus,
            input,
            client: Arc::new(ClientBroker::new()),
            trusted: Arc::new(AtomicBool::new(false)),
            tool_state: Arc::new(RuntimeToolState::new(
                Arc::clone(&model),
                Arc::clone(&thinking),
            )),
            pending: Vec::new(),
            slots: ModelSlots { model, thinking },
            session: None,
            conversation_id: String::new(),
            max_tool_rounds: 8,
            workflows,
            skip_approvals: false,
            context_windows: ContextWindows::new(),
            coordination: crate::config::CoordinationMode::Single,
            agents: None,
            agent: &crate::plugins::coding::HARN,
        }));
        Ok(Session {
            hub: Mutex::new(hub),
            state: Mutex::new(None),
            next: AtomicU64::new(1),
            workspace,
        })
    }

    #[tokio::test]
    async fn an_ask_reaches_the_callback_once() -> Result<(), String> {
        let workspace = std::env::temp_dir();
        let session = open_for_test(workspace)
            .await
            .map_err(|error| error.to_string())?;
        let asks = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&asks);
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            session.prompt(
                "run the command",
                |_| {},
                move |ask| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    if ask.tool != "shell" {
                        return ToolAnswer::Allow;
                    }
                    ToolAnswer::Deny
                },
            ),
        )
        .await
        .map_err(|_| "the turn timed out".to_string())?
        .map_err(|error| error.to_string())?;
        session.shutdown().await;
        if asks.load(Ordering::SeqCst) != 1 {
            return Err(format!(
                "the callback saw {} asks",
                asks.load(Ordering::SeqCst)
            ));
        }
        if reply.text != "noted" {
            return Err(format!("assistant text was {}", reply.text));
        }
        Ok(())
    }

    #[test]
    fn unknown_plugin_settings_are_left_out() -> Result<(), String> {
        let mut settings = crate::turns::PluginSettings::new();
        settings.insert("porque".to_string(), Default::default());
        settings.insert("charlotte".to_string(), Default::default());
        let kept = known_plugin_settings(&settings, &["porque"]);
        if !kept.contains_key("porque") || kept.contains_key("charlotte") {
            return Err("settings were not filtered".to_string());
        }
        Ok(())
    }

    #[test]
    fn the_window_does_not_start_child_agents() -> Result<(), String> {
        let plugins = window_plugins(
            &[
                "tools-core".to_string(),
                "agents".to_string(),
                "dispatcher".to_string(),
                "charlotte".to_string(),
            ],
            &["tools-core", "agents", "dispatcher", "sessions", "porque"],
        );
        let expected = [
            "tools-core".to_string(),
            "sessions".to_string(),
            "porque".to_string(),
        ];
        if plugins != expected {
            return Err(format!("plugins were {plugins:?}"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn two_threads_and_a_bad_model_name() -> Result<(), String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let workspace =
            std::env::temp_dir().join(format!("mancer-threads-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        let model = std::sync::Arc::new(std::sync::Mutex::new(
            crate::config::DEFAULT_MODEL.to_string(),
        ));
        let thinking = std::sync::Arc::new(std::sync::Mutex::new(
            crate::config::DEFAULT_THINKING.to_string(),
        ));
        let sessions = crate::plugins::sessions::Sessions::memory(&workspace.to_string_lossy());
        let state = crate::server::state::boot_with(
            std::sync::Arc::new(ShellOnce {
                invoked: AtomicBool::new(false),
            }),
            vec![std::sync::Arc::new(sessions)],
            model,
            thinking,
        )
        .await
        .map_err(|error| error.to_string())?;
        let hub = std::sync::Arc::clone(&state.hub);
        let session = Session {
            hub: tokio::sync::Mutex::new(hub),
            state: tokio::sync::Mutex::new(Some(state)),
            next: std::sync::atomic::AtomicU64::new(1),
            workspace: workspace.clone(),
        };
        let created = session
            .open_thread(None)
            .await
            .map_err(|error| error.to_string())?;
        let rows = session.threads().await.map_err(|error| error.to_string())?;
        let bad = session.set_model("bad model").await;
        let lowered = session.set_thinking("low").await;
        let bad_level = session.set_thinking("nope").await;
        let focused = session
            .open_thread(Some(&created.id))
            .await
            .map_err(|error| error.to_string())?;
        let removed = session
            .delete_thread(&created.id)
            .await
            .map_err(|error| error.to_string())?;
        let after = session.threads().await.map_err(|error| error.to_string())?;
        session.shutdown().await;
        let _ = std::fs::remove_dir_all(&workspace);
        if rows.len() < 2 {
            return Err(format!("thread count was {}", rows.len()));
        }
        if !rows.iter().any(|row| row.id == created.id) {
            return Err("the new thread was missing".to_string());
        }
        if after.iter().any(|row| row.id == created.id) {
            return Err("the deleted thread was still listed".to_string());
        }
        if after.len() + 1 != rows.len() {
            return Err(format!(
                "thread count went from {} to {}",
                rows.len(),
                after.len()
            ));
        }
        if removed.is_none() {
            return Err("the active thread did not switch".to_string());
        }
        if lowered.is_err() {
            return Err("a low reasoning level was rejected".to_string());
        }
        if focused.thinking != "low" {
            return Err(format!("thinking was {}", focused.thinking));
        }
        if !bad_level
            .as_ref()
            .is_err_and(|error| error.to_string().contains("invalid thinking"))
        {
            return Err("an unknown reasoning level was accepted".to_string());
        }
        match bad {
            Err(error) if error.to_string().contains("invalid model") => Ok(()),
            Err(error) => Err(error.to_string()),
            Ok(_) => Err("a bad model name was accepted".to_string()),
        }
    }

    #[test]
    fn unknown_plugins_are_left_out() -> Result<(), String> {
        let plugins = vec!["tools-core".to_string(), "charlotte".to_string()];
        let kept = known_ids(&plugins, &["tools-core", "porque"]);
        if kept != ["tools-core".to_string()] {
            return Err(format!("plugins were {kept:?}"));
        }
        Ok(())
    }
}
