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

impl Session {
    /// Open one conversation in `workspace`.
    ///
    /// Settings come from Harn's config. Child agents, the scheduler, Porque,
    /// and Keel stay off. Mancer supplies memory for this session.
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
            lua_dir: None,
            lua_packages: Vec::new(),
            lua_permissions: harn_lua::PermissionSpec::default(),
            lua_package_permissions: harn_lua::PermissionSpec::default(),
            lua_policy: harn_lua::PolicySpec::default(),
        })
        .await
        .map_err(|error| RuntimeError::message(crate::fault::safe_error(&error)))?;
        let raw = workspace.to_string_lossy().into_owned();
        let workspace = tokio::task::spawn_blocking(move || crate::turns::validate_workspace(&raw))
            .await
            .unwrap_or(Err("invalid workspace"))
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
            switch: Mutex::new(()),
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
            if !same_workspace(&summary.cwd, &self.workspace) {
                continue;
            }
            push_row(
                &mut rows,
                summary.id,
                summary.preview,
                summary.updated_at,
                summary.cwd,
            );
        }
        let disk = crate::plugins::sessions::Conversation::list_user_summaries(
            &crate::plugins::sessions::session_root(),
        );
        for summary in disk {
            if !same_workspace(&summary.cwd, &self.workspace) {
                continue;
            }
            push_row(
                &mut rows,
                summary.id,
                summary.preview,
                summary.updated_at,
                summary.cwd,
            );
        }
        rows.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(rows)
    }

    /// The open conversation. Creates one when none is open.
    pub async fn ensure_thread(&self) -> Result<String, RuntimeError> {
        let current = self.hub.lock().await.conversation_id();
        if !current.is_empty() {
            return Ok(current);
        }
        let view = self.open_thread(None).await?;
        Ok(view.id)
    }

    /// Focus `id`, or create a thread when `id` is empty.
    pub async fn open_thread(&self, id: Option<&str>) -> Result<ThreadView, RuntimeError> {
        self.open_in(id, None).await
    }

    /// Focus `id`, or create a thread in `folder` when `id` is empty.
    ///
    /// An existing thread keeps the folder it was created in.
    pub async fn open_in(
        &self,
        id: Option<&str>,
        folder: Option<&Path>,
    ) -> Result<ThreadView, RuntimeError> {
        let _gate = self.switch.lock().await;
        self.open_in_locked(id, folder).await
    }

    async fn open_in_locked(
        &self,
        id: Option<&str>,
        folder: Option<&Path>,
    ) -> Result<ThreadView, RuntimeError> {
        if matches!(id, Some("")) {
            return Err(RuntimeError::message("invalid conversation id"));
        }
        let conversations = self.conversations().await?;
        let current = self.hub.lock().await.clone();
        let workspace = if id.is_none() {
            match folder {
                Some(path) => {
                    let raw = path.to_string_lossy().into_owned();
                    tokio::task::spawn_blocking(move || crate::turns::validate_workspace(&raw))
                        .await
                        .unwrap_or(Err("invalid workspace"))
                        .map_err(RuntimeError::message)?
                }
                None => self.workspace.clone(),
            }
        } else {
            self.workspace.clone()
        };
        if !current.is_idle().await {
            return self.view_while_busy(&current, id).await;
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
                    Some(workspace),
                    crate::turns::ClientOffer::default(),
                )
                .await
                .map_err(|error| RuntimeError::message(error.message()))?,
        };
        let view = view_of(&hub).await?;
        let mut slot = self.hub.lock().await;
        if !slot.is_idle().await {
            return self.view_while_busy(&slot, id).await;
        }
        *slot = hub;
        Ok(view)
    }

    /// A thread view that does not replace the live conversation.
    async fn view_while_busy(
        &self,
        current: &crate::turns::TurnHub,
        id: Option<&str>,
    ) -> Result<ThreadView, RuntimeError> {
        match id {
            Some(id) if !id.is_empty() && id != current.conversation_id() => self.disk_view(id),
            _ => view_of(current).await,
        }
    }

    fn disk_view(&self, id: &str) -> Result<ThreadView, RuntimeError> {
        use crate::plugins::sessions::{Conversation, SavedRole, session_root};
        let root = session_root();
        let cwd = self.workspace.to_string_lossy();
        let session = Conversation::load_by_id(&root, cwd.as_ref(), id)
            .or_else(|| Conversation::load_any(&root, id))
            .ok_or_else(|| RuntimeError::message("conversation not found"))?;
        let lines = session
            .saved_lines()
            .into_iter()
            .map(|line| ThreadLine {
                kind: match line.role {
                    SavedRole::User => LineKind::User,
                    SavedRole::Assistant => LineKind::Assistant,
                    SavedRole::Thinking => LineKind::Thinking,
                    SavedRole::Tool => LineKind::Tool,
                },
                text: line.text,
            })
            .collect();
        let model = session.saved_model();
        let usage = snapshot_context_usage(&session.snapshot(), &model);
        Ok(ThreadView {
            id: id.to_string(),
            preview: session.preview(),
            updated_at: session.updated_at().to_string(),
            model,
            thinking: session.saved_thinking(),
            folder: session.cwd().to_string(),
            lines: cap_lines(lines),
            usage,
        })
    }

    /// Remove one thread. When it was active, the result is the thread now on screen.
    pub async fn delete_thread(&self, id: &str) -> Result<Option<ThreadView>, RuntimeError> {
        let conversations = self.conversations().await?;
        let current = self.hub.lock().await.clone();
        if !current.is_idle().await {
            return Err(RuntimeError::message("a turn is already running"));
        }
        let active = current.conversation_id();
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
            Some(row) => match self.open_thread(Some(&row.id)).await {
                Ok(view) => view,
                Err(_) => self.open_thread(None).await?,
            },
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
        let outcome = match self.conversations().await {
            Ok(conversations) => {
                let id = hub.conversation_id();
                conversations
                    .handle(&id, command)
                    .await
                    .map_err(|error| RuntimeError::message(error.message()))?
            }
            Err(_) => hub.handle(command).await,
        };
        match outcome {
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
        let hub = self.hub.lock().await.clone();
        let root = hub
            .workspace_path()
            .await
            .unwrap_or_else(|| self.workspace.clone());
        let paths = crate::plugins::tools_core::mention_paths_under(&root).await;
        Ok(filter_paths(query, &paths))
    }

    /// Run one prompt.
    ///
    /// `on_trace` receives assistant text, reasoning, and tool lines.
    /// `on_ask` answers one tool ask. Harn's own deny does not call `on_ask`.
    pub async fn prompt<F, A>(
        &self,
        text: &str,
        mut on_trace: F,
        on_ask: A,
    ) -> Result<PromptReply, RuntimeError>
    where
        F: FnMut(TurnTrace) + Send,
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
        let mut cancel_on_drop = CancelReader {
            hub: Some(Arc::clone(&hub)),
        };
        loop {
            let frame = if let Some(event) = replay.next() {
                event.frame
            } else {
                match live.recv().await {
                    Ok(event) => event.frame,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        hub.cancel_active().await;
                        return Err(RuntimeError::message("event stream lagged"));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        hub.cancel_active().await;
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
                    &mut on_trace,
                    &on_ask,
                    &mut streamed,
                )
                .await?
            {
                cancel_on_drop.disarm();
                return Ok(PromptReply {
                    text: reply,
                    streamed,
                });
            }
        }
    }

    /// Stop the conversation and the plugins.
    pub async fn shutdown(&self) {
        let state = self.state.lock().await.take();
        if let Some(state) = state {
            state.shutdown_resources().await;
            return;
        }
        let hub = self.hub.lock().await.clone();
        hub.shutdown().await;
    }

    async fn conversations(&self) -> Result<Arc<crate::turns::ConversationManager>, RuntimeError> {
        self.state
            .lock()
            .await
            .as_ref()
            .map(|state| Arc::clone(&state.conversations))
            .ok_or_else(|| RuntimeError::message("sessions plugin is disabled"))
    }

    fn fresh_id(&self) -> String {
        format!("m{}", self.next.fetch_add(1, Ordering::Relaxed))
    }

    async fn dispatch<F>(
        &self,
        hub: &Arc<TurnHub>,
        command_id: &str,
        envelope: AgentEventEnvelope,
        on_trace: &mut F,
        on_ask: &Arc<impl Fn(ToolAsk) -> ToolAnswer + Send + Sync + 'static>,
        streamed: &mut bool,
    ) -> Result<Option<String>, RuntimeError>
    where
        F: FnMut(TurnTrace),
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
                    on_trace(TurnTrace::Text(delta.text.clone()));
                    *streamed = true;
                }
                Ok(None)
            }
            v1::agent_event::Event::Reasoning(reason) if reason.command_id == command_id => {
                if !reason.text.is_empty() {
                    on_trace(TurnTrace::Thinking(reason.text.clone()));
                }
                Ok(None)
            }
            v1::agent_event::Event::Tool(tool) if tool.command_id == command_id => {
                let text = tool_line(&tool.name, tool.phase, &tool.error, &tool.arguments);
                if !text.is_empty() {
                    on_trace(TurnTrace::Tool(text));
                }
                if let Some(draw) = crate::plan_wire::plan_draw(
                    &tool.name,
                    &tool.arguments,
                    &tool.result,
                    tool.ok,
                    tool.phase,
                ) {
                    on_trace(TurnTrace::Plan(draw));
                }
                Ok(None)
            }
            v1::agent_event::Event::Assistant(reply) if reply.command_id == command_id => {
                if let Some(used) = reply.prompt_tokens {
                    let size = context_window(&hub.current_model());
                    if size > 0 {
                        on_trace(TurnTrace::Usage {
                            used: u64::from(used),
                            size,
                            prompt: Some(u64::from(used)),
                            cached: reply.cached_tokens.map(u64::from),
                        });
                    }
                }
                Ok(Some(reply.text.clone()))
            }
            v1::agent_event::Event::Error(error) if error.command_id == command_id => {
                hub.cancel_active().await;
                Err(RuntimeError::message(&error.message))
            }
            v1::agent_event::Event::PromptCancelled(cancelled)
                if cancelled.command_id == command_id =>
            {
                Err(RuntimeError::message("the turn was cancelled"))
            }
            v1::agent_event::Event::InputRequest(request) if request.command_id == command_id => {
                let hub = Arc::clone(hub);
                let request = request.clone();
                let on_ask = Arc::clone(on_ask);
                let command_id = self.fresh_id();
                tokio::spawn(async move {
                    let _ = Self::answer_input(&hub, &command_id, &request, &on_ask).await;
                });
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    async fn answer_input(
        hub: &Arc<TurnHub>,
        command_id: &str,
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
                approval_command(command_id, &request.request_id, answer)
            }
            _ => harn_protocol::answer_cancelled_command(command_id, &request.request_id, SOURCE),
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

fn last_call_usage(snapshot: &v1::SessionSnapshot) -> LastCallUsage {
    let mut by_id = std::collections::HashMap::new();
    for entry in &snapshot.entries {
        by_id.insert(entry.id.as_str(), entry);
    }
    let mut cursor = snapshot.leaf_id.as_str();
    let mut guard = 0usize;
    while !cursor.is_empty() && guard < 10_000 {
        let Some(entry) = by_id.get(cursor) else {
            break;
        };
        if let Some(v1::session_entry::Body::Assistant(reply)) = entry.body.as_ref()
            && reply.prompt_tokens.is_some()
        {
            return LastCallUsage {
                prompt: reply.prompt_tokens,
                cached: reply.cached_tokens,
            };
        }
        cursor = entry.parent_id.as_str();
        guard += 1;
    }
    LastCallUsage {
        prompt: None,
        cached: None,
    }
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
                    kind: LineKind::User,
                    text: user.text.clone(),
                });
            }
            Some(v1::session_entry::Body::Assistant(reply)) => {
                if !reply.reasoning.is_empty() {
                    lines.push(ThreadLine {
                        kind: LineKind::Thinking,
                        text: clip_chars(&reply.reasoning, 8_000),
                    });
                }
                if !reply.text.is_empty() {
                    lines.push(ThreadLine {
                        kind: LineKind::Assistant,
                        text: reply.text.clone(),
                    });
                }
            }
            Some(v1::session_entry::Body::Tool(tool)) => {
                let text = tool_line(&tool.name, tool.phase, &tool.error, &tool.arguments);
                if !text.is_empty() {
                    lines.push(ThreadLine {
                        kind: LineKind::Tool,
                        text,
                    });
                }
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
    let command = approval
        .resources
        .iter()
        .find_map(|resource| resource.strip_prefix("command://").map(str::to_string));
    let path = approval.resources.iter().find_map(|resource| {
        if resource.starts_with('/') {
            Some(resource.clone())
        } else {
            resource.strip_prefix("client://").map(str::to_string)
        }
    });
    ToolAsk {
        tool: approval.tool.clone(),
        detail: approval.detail.clone(),
        command,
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

const NOT_IN_WINDOW: &[&str] = &["agents", "dispatcher", "lua"];

fn window_plugins(ids: &[String], known: &[&str]) -> Vec<String> {
    let mut plugins = known_ids(ids, known);
    plugins.retain(|id| !NOT_IN_WINDOW.contains(&id.as_str()));
    plugins.retain(|id| id != "porque" && id != "keel");
    ensure_plugin(&mut plugins, "sessions");
    plugins
}

fn known_ids(ids: &[String], known: &[&str]) -> Vec<String> {
    ids.iter()
        .filter(|id| known.contains(&id.as_str()))
        .cloned()
        .collect()
}

fn known_plugin_settings(
    settings: &crate::turns::PluginSettings,
    known: &[&str],
) -> crate::turns::PluginSettings {
    settings
        .iter()
        .filter(|(id, _)| known.contains(&id.as_str()))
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
            client_prompt: String::new(),
            bind_plugin_session: true,
        }));
        Ok(Session {
            hub: Mutex::new(hub),
            state: Mutex::new(None),
            next: AtomicU64::new(1),
            workspace,
            switch: Mutex::new(()),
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
        let traces = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&traces);
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            session.prompt(
                "run the command",
                move |trace| {
                    record
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(trace);
                },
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
        let traces = traces
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if !traces
            .iter()
            .any(|trace| matches!(trace, TurnTrace::Tool(text) if text.contains("shell")))
        {
            return Err(format!("the tool line was missing: {traces:?}"));
        }
        if !traces
            .iter()
            .any(|trace| matches!(trace, TurnTrace::Text(text) if text.contains("noted")))
        {
            return Err("the assistant text was not traced".to_string());
        }
        Ok(())
    }

    #[test]
    fn a_transcript_keeps_reasoning_and_a_tool() -> Result<(), String> {
        let user = v1::SessionEntry {
            id: "u".to_string(),
            parent_id: String::new(),
            body: Some(v1::session_entry::Body::User(v1::SessionUser {
                text: "run it".to_string(),
                images: Vec::new(),
            })),
            ..Default::default()
        };
        let assistant = v1::SessionEntry {
            id: "a".to_string(),
            parent_id: "u".to_string(),
            body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                text: "done".to_string(),
                reasoning: "check the file".to_string(),
                ..Default::default()
            })),
            ..Default::default()
        };
        let tool = v1::SessionEntry {
            id: "t".to_string(),
            parent_id: "a".to_string(),
            body: Some(v1::session_entry::Body::Tool(v1::SessionTool {
                name: "shell".to_string(),
                phase: v1::ToolPhase::Call as i32,
                arguments: "echo hello".to_string(),
                ..Default::default()
            })),
            ..Default::default()
        };
        let snapshot = v1::SessionSnapshot {
            leaf_id: "t".to_string(),
            entries: vec![user, assistant, tool],
            ..Default::default()
        };
        let lines = lines_from(&snapshot);
        let kinds: Vec<_> = lines.iter().map(|line| line.kind).collect();
        if kinds
            != [
                LineKind::User,
                LineKind::Thinking,
                LineKind::Assistant,
                LineKind::Tool,
            ]
        {
            return Err(format!("kinds were {kinds:?}"));
        }
        if lines[1].text != "check the file" || !lines[3].text.contains("echo hello") {
            return Err(format!("text was {lines:?}"));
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
                "lua".to_string(),
                "charlotte".to_string(),
                "keel".to_string(),
            ],
            &[
                "tools-core",
                "agents",
                "dispatcher",
                "lua",
                "sessions",
                "porque",
                "keel",
            ],
        );
        let expected = ["tools-core".to_string(), "sessions".to_string()];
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
            switch: tokio::sync::Mutex::new(()),
        };
        let created = session
            .open_thread(None)
            .await
            .map_err(|error| error.to_string())?;
        let rows = session.threads().await.map_err(|error| error.to_string())?;
        let bad = session.set_model("bad model").await;
        if session.set_model("openai:gpt-5.4").await.is_err() {
            return Err("a reasoning model was rejected".to_string());
        }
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

    #[test]
    fn snapshot_context_usage_defaults_to_zero_and_uses_active_branch_leaf() {
        let empty = v1::SessionSnapshot {
            id: "empty".to_string(),
            ..Default::default()
        };
        let initial = snapshot_context_usage(&empty, "openai:gpt-5.4");
        assert!(initial.is_some_and(|u| u.used == 0 && u.size > 0 && u.cached.is_none()));

        let branched = v1::SessionSnapshot {
            id: "branched".to_string(),
            leaf_id: "a2".to_string(),
            entries: vec![
                v1::SessionEntry {
                    id: "a1".to_string(),
                    parent_id: String::new(),
                    timestamp: String::new(),
                    body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                        text: "first".to_string(),
                        prompt_tokens: Some(4_000),
                        ..Default::default()
                    })),
                },
                v1::SessionEntry {
                    id: "a2".to_string(),
                    parent_id: "a1".to_string(),
                    timestamp: String::new(),
                    body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                        text: "active".to_string(),
                        prompt_tokens: Some(9_500),
                        cached_tokens: Some(7_200),
                        ..Default::default()
                    })),
                },
                v1::SessionEntry {
                    id: "abandoned".to_string(),
                    parent_id: "a1".to_string(),
                    timestamp: String::new(),
                    body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                        text: "off-branch".to_string(),
                        prompt_tokens: Some(99_000),
                        ..Default::default()
                    })),
                },
            ],
            ..Default::default()
        };
        let active = snapshot_context_usage(&branched, "openai:gpt-5.4");
        assert!(active.is_some_and(|u| {
            u.used == 9_500 && u.size > 9_500 && u.prompt == Some(9_500) && u.cached == Some(7_200)
        }));
    }
}
