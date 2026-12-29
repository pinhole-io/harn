use super::line::{approval_command, filter_paths, tool_ask};
use super::*;

impl Session {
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

    /// A thread view that does not replace the live conversation.
    pub(super) async fn view_while_busy(
        &self,
        current: &crate::turns::TurnHub,
        id: Option<&str>,
    ) -> Result<ThreadView, RuntimeError> {
        match id {
            Some(id) if !id.is_empty() && id != current.conversation_id() => self.disk_view(id),
            _ => view_of(current).await,
        }
    }

    pub(super) fn disk_view(&self, id: &str) -> Result<ThreadView, RuntimeError> {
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

    pub(super) async fn conversations(
        &self,
    ) -> Result<Arc<crate::turns::ConversationManager>, RuntimeError> {
        self.state
            .lock()
            .await
            .as_ref()
            .map(|state| Arc::clone(&state.conversations))
            .ok_or_else(|| RuntimeError::message("sessions plugin is disabled"))
    }

    pub(super) fn fresh_id(&self) -> String {
        format!("m{}", self.next.fetch_add(1, Ordering::Relaxed))
    }

    pub(super) async fn answer_input(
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

pub(super) fn last_call_usage(snapshot: &v1::SessionSnapshot) -> LastCallUsage {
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
