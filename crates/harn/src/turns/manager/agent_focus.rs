use super::*;

impl ConversationManager {
    /// Build a registry and load the process's initial conversation.
    pub(crate) async fn new(config: ConversationManagerConfig) -> Result<Self, ServeError> {
        let ConversationManagerConfig {
            root,
            cwd,
            completer,
            plugins,
            model,
            thinking,
            initial,
            approval_policy,
            agent_coordinator,
            max_tool_rounds,
            tool_loop_rounds,
            host_bins,
            shell_host,
            context_windows,
            coordination,
            swarm,
            delegate_client,
        } = config;
        let boot_thinking = read_slot(&thinking);
        let primary = initial.as_ref().map(conversation_id);
        let enabled = initial.is_some();
        let durable = initial.as_ref().is_none_or(conversation_is_durable);
        let manager = Self {
            root,
            cwd: cwd.clone(),
            completer,
            plugins,
            default_model: Arc::new(std::sync::Mutex::new(read_slot(&model))),
            boot_thinking,
            enabled,
            durable,
            runtimes: Mutex::new(HashMap::new()),
            reserved: Mutex::new(HashSet::new()),
            focused: Mutex::new(None),
            fork_acks: Mutex::new(ForkAckCache::new()),
            primary,
            approval_policy,
            agent_coordinator,
            max_tool_rounds,
            tool_loop_rounds,
            host_bins,
            shell_host,
            context_windows,
            coordination,
            swarm,
            delegate_client,
            closed: AtomicBool::new(false),
        };
        if let Some(session) = initial {
            let id = conversation_id(&session);
            let runtime = manager
                .build_runtime(session, &HARN, Path::new(&cwd), &ClientOffer::default())
                .await
                .map_err(|_| ServeError::Plugins("conversation runtime unavailable".to_string()))?;
            manager.runtimes.lock().await.insert(id, runtime);
        }
        Ok(manager)
    }

    /// Create a user-originated conversation with the requested visibility.
    #[cfg(test)]
    pub(crate) async fn create(
        &self,
        visibility: ConversationVisibility,
    ) -> Result<Arc<TurnHub>, ConversationManagerError> {
        self.create_with_origin(visibility, ConversationOrigin::User)
            .await
    }

    /// Create a durable conversation with the requested visibility and origin.
    pub(crate) async fn create_with_origin(
        &self,
        visibility: ConversationVisibility,
        origin: ConversationOrigin,
    ) -> Result<Arc<TurnHub>, ConversationManagerError> {
        self.create_with_client(visibility, origin, None, ClientOffer::default())
            .await
    }

    /// Select one conversation and release focus-owned resources from the previous runtime.
    pub(crate) async fn focus(&self, id: &str) -> Result<(), ConversationManagerError> {
        let _ = self.runtime(id).await?;
        let previous = {
            let mut focused = self.focused.lock().await;
            if focused.as_deref() == Some(id) {
                return Ok(());
            }
            let previous = if let Some(previous_id) = focused.as_ref() {
                self.runtimes.lock().await.get(previous_id).cloned()
            } else {
                None
            };
            *focused = Some(id.to_string());
            previous
        };
        if let Some(previous) = previous {
            previous.focus_lost().await;
        }
        Ok(())
    }

    /// Create a durable internal runtime for `spec`.
    pub(crate) async fn create_agent(
        &self,
        spec: &'static AgentSpec,
        workspace: Option<PathBuf>,
        session_workspace: Option<PathBuf>,
    ) -> Result<(String, Arc<TurnHub>), ConversationManagerError> {
        self.ensure_enabled()?;
        let workspace = workspace.unwrap_or_else(|| PathBuf::from(&self.cwd));
        let session_dir = session_workspace
            .as_deref()
            .and_then(|path| path.to_str())
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                workspace
                    .to_str()
                    .filter(|text| !text.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| self.cwd.clone())
            });
        let mut session = Conversation::disk_with_visibility(
            &self.root,
            &session_dir,
            ConversationVisibility::Internal,
        );
        let id = session.id().to_string();
        self.reserve_runtime(&id).await?;
        if session.persist_header().is_err() {
            self.release_runtime(&id).await;
            return Err(ConversationManagerError::Build);
        }
        let runtime = match self
            .build_runtime(
                session_handle(session),
                spec,
                &workspace,
                &ClientOffer::default(),
            )
            .await
        {
            Ok(runtime) => runtime,
            Err(_) => {
                self.release_runtime(&id).await;
                return Err(ConversationManagerError::Build);
            }
        };
        self.publish_runtime(id.clone(), Arc::clone(&runtime)).await;
        Ok((id, runtime))
    }

    /// Apply a command to one conversation runtime.
    pub(crate) async fn handle(
        &self,
        id: &str,
        command: harn_protocol::v1::UiCommand,
    ) -> Result<crate::server::log::CommandOutcome, ConversationManagerError> {
        let runtime = self.runtime(id).await?;
        if let Some(coordinator) = &self.agent_coordinator {
            let agent_result = match command.command.as_ref() {
                Some(v1::ui_command::Command::SubAgentCancel(cancel)) => {
                    Some(coordinator.cancel(id, &cancel.agent_id).await.map(|_| ()))
                }
                Some(v1::ui_command::Command::SubAgentResume(resume)) => Some(
                    coordinator
                        .resume(id, &resume.agent_id, &resume.prompt)
                        .await
                        .map(|_| ()),
                ),
                _ => None,
            };
            if let Some(result) = agent_result {
                let (_, _, event_seq) = runtime.runtime_metadata().await;
                let error = result.err().unwrap_or_default();
                return Ok(crate::server::log::CommandOutcome::Ack(v1::CommandAck {
                    command_id: command.command_id,
                    accepted: error.is_empty(),
                    event_seq,
                    error: error.to_string(),
                    conversation_id: id.to_string(),
                    code: 0,
                }));
            }
        }
        if let Some(v1::ui_command::Command::AnswerInput(answer)) = command.command.as_ref()
            && !answer.agent_id.is_empty()
        {
            let Some(coordinator) = &self.agent_coordinator else {
                return Ok(crate::server::log::CommandOutcome::Ack(v1::CommandAck {
                    command_id: command.command_id,
                    accepted: false,
                    event_seq: 0,
                    error: "agent approvals are unavailable".to_string(),
                    conversation_id: id.to_string(),
                    code: 0,
                }));
            };
            let result = coordinator
                .answer(
                    id,
                    &answer.agent_id,
                    &answer.request_id,
                    answer.answer.clone(),
                )
                .await;
            let (_, _, event_seq) = runtime.runtime_metadata().await;
            let error = result.err().unwrap_or_default();
            return Ok(crate::server::log::CommandOutcome::Ack(v1::CommandAck {
                command_id: command.command_id,
                accepted: error.is_empty(),
                event_seq,
                error: error.to_string(),
                conversation_id: id.to_string(),
                code: 0,
            }));
        }
        let turn_command = matches!(
            &command.command,
            Some(
                v1::ui_command::Command::Submit(_)
                    | v1::ui_command::Command::InvokeSkill(_)
                    | v1::ui_command::Command::QueuePrompt(_)
                    | v1::ui_command::Command::SteerPrompt(_)
                    | v1::ui_command::Command::CancelPending(_)
                    | v1::ui_command::Command::Cancel(_)
                    | v1::ui_command::Command::SetModel(_)
                    | v1::ui_command::Command::SetThinking(_)
                    | v1::ui_command::Command::NewSession(_)
                    | v1::ui_command::Command::Branch(_)
                    | v1::ui_command::Command::Fork(_)
                    | v1::ui_command::Command::Compact(_)
                    | v1::ui_command::Command::AnswerInput(_)
                    | v1::ui_command::Command::SetSessionMode(_)
                    | v1::ui_command::Command::ClientResponse(_)
                    | v1::ui_command::Command::SubAgentCancel(_)
                    | v1::ui_command::Command::SubAgentResume(_)
            )
        );
        let requested_model = match command.command.as_ref() {
            Some(v1::ui_command::Command::SetModel(set)) => Some(set.model.clone()),
            _ => None,
        };
        let outcome = if turn_command {
            runtime.handle(command).await
        } else {
            runtime.apply_event_command(command).await
        };
        if let (Some(model), CommandOutcome::Ack(ack)) = (requested_model, &outcome)
            && ack.accepted
        {
            self.remember_model(&model);
        }
        Ok(outcome)
    }
}
