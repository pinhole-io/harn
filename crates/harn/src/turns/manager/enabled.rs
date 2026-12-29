use super::*;

impl ConversationManager {
    /// Focused conversation, or the boot conversation when nothing is focused.
    pub(crate) async fn command_target(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let focused = self.focused.lock().await.clone();
        focused.or_else(|| self.primary.clone())
    }

    /// True when the sessions plugin is active for this server.
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Session ids for the conversation that serves legacy commands.
    pub(crate) async fn bound_session_ids(&self) -> Option<(String, String)> {
        let id = self.command_target().await?;
        let runtime = self.runtime(&id).await.ok()?;
        Some(runtime.session_ids().await)
    }

    /// Subscribe to one conversation's independent event cursor.
    pub(crate) async fn subscribe(
        &self,
        id: &str,
        after: u64,
    ) -> Result<Subscription, ConversationManagerError> {
        Ok(self.runtime(id).await?.subscribe(after).await)
    }

    /// Fork a conversation without changing the source runtime.
    pub(crate) async fn fork(
        &self,
        id: &str,
        entry_id: Option<&str>,
        command_id: &str,
    ) -> Result<v1::CommandAck, ConversationManagerError> {
        self.ensure_enabled()?;
        let ack_key = format!("{id}:{command_id}");
        {
            let acks = self.fork_acks.lock().await;
            if let Some(ack) = acks.get(&ack_key) {
                return Ok(ack.clone());
            }
        }
        let source = self.runtime(id).await?;
        let session = source
            .fork_copy(entry_id)
            .await
            .map_err(|_| ConversationManagerError::NotFound)?;
        let workspace = {
            let guard = session
                .lock()
                .map_err(|_| ConversationManagerError::Build)?;
            self.workspace_of(&guard)?
        };
        let new_id = conversation_id(&session);
        self.reserve_runtime(&new_id).await?;
        let runtime = match self
            .build_runtime(session, &HARN, &workspace, &ClientOffer::default())
            .await
        {
            Ok(runtime) => runtime,
            Err(_) => {
                self.release_runtime(&new_id).await;
                return Err(ConversationManagerError::Build);
            }
        };
        self.publish_runtime(new_id.clone(), Arc::clone(&runtime))
            .await;
        let ack = v1::CommandAck {
            command_id: command_id.to_string(),
            accepted: true,
            event_seq: 0,
            error: String::new(),
            conversation_id: new_id,
            code: 0,
        };
        self.fork_acks.lock().await.insert(ack_key, ack.clone());
        Ok(ack)
    }

    /// Return one conversation snapshot.
    pub(crate) async fn snapshot(
        &self,
        id: &str,
    ) -> Result<v1::ConversationSnapshot, ConversationManagerError> {
        let runtime = self.runtime(id).await?;
        let transcript = runtime
            .snapshot()
            .await
            .ok_or(ConversationManagerError::NotFound)?;
        let sub_agents = if let Some(coordinator) = &self.agent_coordinator {
            coordinator.summaries(id).await
        } else {
            Vec::new()
        };
        let (turn_state, active_command_id, last_event_seq) = runtime.runtime_metadata().await;
        let pending_prompts = runtime.pending_prompts().await;
        Ok(v1::ConversationSnapshot {
            summary: Some(summary_from_snapshot(&transcript)),
            transcript: Some(transcript),
            turn_state: turn_state as i32,
            active_command_id,
            last_event_seq,
            pending_prompts,
            sub_agents,
            pending_inputs: Vec::new(),
        })
    }

    /// List durable conversations, hiding internal work by default.
    pub(crate) async fn list(
        &self,
        include_internal: bool,
    ) -> Result<v1::ConversationList, ConversationManagerError> {
        self.ensure_enabled()?;
        let mut summaries = Conversation::list_summaries(&self.root, &self.cwd, include_internal);
        let runtimes = self
            .runtimes
            .lock()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for runtime in runtimes {
            let Some(snapshot) = runtime.snapshot().await else {
                continue;
            };
            let summary = summary_from_snapshot(&snapshot);
            if include_internal || summary.visibility != v1::ConversationVisibility::Internal as i32
            {
                summaries.retain(|item| item.id != summary.id);
                summaries.push(summary_to_store(&summary));
            }
        }
        if let Some(coordinator) = &self.agent_coordinator {
            for summary in &mut summaries {
                summary.active_sub_agent_count = coordinator
                    .summaries(&summary.id)
                    .await
                    .into_iter()
                    .filter(|agent| {
                        agent.state != v1::SubAgentState::Completed as i32
                            && agent.state != v1::SubAgentState::Failed as i32
                            && agent.state != v1::SubAgentState::Cancelled as i32
                            && agent.state != v1::SubAgentState::Interrupted as i32
                    })
                    .count() as u32;
            }
        }
        summaries.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(v1::ConversationList {
            conversations: summaries
                .iter()
                .filter(|summary| {
                    include_internal || summary.visibility == ConversationVisibility::User
                })
                .map(summary_to_proto)
                .collect(),
        })
    }

    /// Remove one conversation from memory and from disk.
    pub(crate) async fn delete(&self, id: &str) -> Result<(), ConversationManagerError> {
        self.ensure_enabled()?;
        if !valid_conversation_id(id) {
            return Err(ConversationManagerError::NotFound);
        }
        let mut runtimes = self.runtimes.lock().await;
        if let Some(runtime) = runtimes.get(id) {
            let (state, _, _) = runtime.runtime_metadata().await;
            if state != v1::ConversationTurnState::Idle {
                return Err(ConversationManagerError::Busy);
            }
        }
        let removed = runtimes.remove(id);
        drop(runtimes);
        let found = removed.is_some();
        if let Some(runtime) = removed {
            runtime.shutdown().await;
        }
        let mut focused = self.focused.lock().await;
        if focused.as_deref() == Some(id) {
            *focused = None;
        }
        drop(focused);
        let deleted = Conversation::delete_any(&self.root, id)
            .map_err(|_| ConversationManagerError::Build)?;
        if !found && !deleted {
            return Err(ConversationManagerError::NotFound);
        }
        Ok(())
    }

    /// Delete all visible conversations after checking for active turns.
    pub(crate) async fn clear_user(&self) -> Result<usize, ConversationManagerError> {
        self.ensure_enabled()?;
        let mut ids = Conversation::list_summaries(&self.root, &self.cwd, false)
            .into_iter()
            .map(|summary| summary.id)
            .collect::<HashSet<_>>();
        self.fork_acks.lock().await.clear();
        let mut runtimes = self.runtimes.lock().await;
        for (id, runtime) in runtimes.iter() {
            let Some(snapshot) = runtime.snapshot().await else {
                continue;
            };
            if snapshot.visibility != v1::ConversationVisibility::Internal as i32 {
                ids.insert(id.clone());
            }
        }
        for id in &ids {
            if let Some(runtime) = runtimes.get(id) {
                let (state, _, _) = runtime.runtime_metadata().await;
                if state != v1::ConversationTurnState::Idle {
                    return Err(ConversationManagerError::Busy);
                }
            }
        }
        let mut deleted = 0;
        let mut removed = Vec::new();
        for id in ids {
            if let Some(runtime) = runtimes.remove(&id) {
                removed.push(runtime);
            }
            let same_workspace = Conversation::delete_by_id(&self.root, &self.cwd, &id)
                .map_err(|_| ConversationManagerError::Build)?;
            let other_workspace = if same_workspace {
                false
            } else {
                Conversation::delete_any(&self.root, &id)
                    .map_err(|_| ConversationManagerError::Build)?
            };
            if self.durable && (same_workspace || other_workspace) {
                deleted += 1;
            }
        }
        drop(runtimes);
        for runtime in removed {
            runtime.shutdown().await;
        }
        Ok(deleted)
    }

    /// Cancel and close every loaded conversation runtime.
    pub(crate) async fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        self.reserved.lock().await.clear();
        let runtimes = {
            let mut runtimes = self.runtimes.lock().await;
            runtimes
                .drain()
                .map(|(_, runtime)| runtime)
                .collect::<Vec<_>>()
        };
        for runtime in runtimes {
            runtime.shutdown().await;
        }
    }

    pub(super) async fn occupied(&self, runtimes: &HashMap<String, Arc<TurnHub>>) -> usize {
        runtimes.len() + self.reserved.lock().await.len()
    }

    pub(super) fn workspace_of(
        &self,
        session: &Conversation,
    ) -> Result<PathBuf, ConversationManagerError> {
        if session.cwd() == self.cwd {
            return Ok(PathBuf::from(&self.cwd));
        }
        super::super::workspace::validate_workspace(session.cwd())
            .map_err(|_| ConversationManagerError::Build)
    }

    /// Return the model that a new conversation will use.
    pub(crate) fn default_model(&self) -> String {
        read_slot(&self.default_model)
    }

    /// Use an accepted model choice for future conversations.
    pub(crate) fn remember_model(&self, model: &str) {
        if crate::config::valid_model(model) {
            write_slot(&self.default_model, model);
        }
    }

    pub(super) fn ensure_enabled(&self) -> Result<(), ConversationManagerError> {
        if self.enabled {
            Ok(())
        } else {
            Err(ConversationManagerError::Disabled)
        }
    }
}
