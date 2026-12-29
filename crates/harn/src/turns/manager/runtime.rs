use super::*;

impl ConversationManager {
    /// Resolve one conversation, loading its transcript on demand.
    pub(crate) async fn runtime(&self, id: &str) -> Result<Arc<TurnHub>, ConversationManagerError> {
        self.ensure_enabled()?;
        if !valid_conversation_id(id) {
            return Err(ConversationManagerError::NotFound);
        }
        if let Some(runtime) = self.runtimes.lock().await.get(id).cloned() {
            return Ok(runtime);
        }
        let session = Conversation::load_any(&self.root, id)
            .or_else(|| Conversation::load_by_id(&self.root, &self.cwd, id))
            .ok_or(ConversationManagerError::NotFound)?;
        let workspace = self.workspace_of(&session)?;
        self.reserve_runtime(id).await?;
        let runtime = match self
            .build_runtime(
                session_handle(session),
                &HARN,
                &workspace,
                &ClientOffer::default(),
            )
            .await
        {
            Ok(runtime) => runtime,
            Err(_) => {
                self.release_runtime(id).await;
                return Err(ConversationManagerError::Build);
            }
        };
        self.publish_runtime(id.to_string(), Arc::clone(&runtime))
            .await;
        Ok(runtime)
    }

    /// Load an internal child runtime for `spec`.
    pub(crate) async fn agent_runtime(
        &self,
        id: &str,
        spec: &'static AgentSpec,
    ) -> Result<Arc<TurnHub>, ConversationManagerError> {
        self.ensure_enabled()?;
        if !valid_conversation_id(id) {
            return Err(ConversationManagerError::NotFound);
        }
        let mut runtimes = self.runtimes.lock().await;
        if let Some(runtime) = runtimes.get(id) {
            return Ok(Arc::clone(runtime));
        }
        if self.occupied(&runtimes).await >= MAX_LOADED_CONVERSATIONS {
            return Err(ConversationManagerError::Capacity);
        }
        let session = Conversation::load_any(&self.root, id)
            .or_else(|| Conversation::load_by_id(&self.root, &self.cwd, id))
            .ok_or(ConversationManagerError::NotFound)?;
        if session.visibility() != ConversationVisibility::Internal {
            return Err(ConversationManagerError::NotFound);
        }
        let workspace = self.workspace_of(&session)?;
        let runtime = self
            .build_runtime(
                session_handle(session),
                spec,
                &workspace,
                &ClientOffer::default(),
            )
            .await
            .map_err(|_| ConversationManagerError::Build)?;
        runtimes.insert(id.to_string(), Arc::clone(&runtime));
        Ok(runtime)
    }

    /// Reserve `id` so a build outside the map lock still counts toward capacity.
    pub(super) async fn reserve_runtime(&self, id: &str) -> Result<(), ConversationManagerError> {
        let runtimes = self.runtimes.lock().await;
        let mut reserved = self.reserved.lock().await;
        if runtimes.contains_key(id) || reserved.contains(id) {
            return Err(ConversationManagerError::Capacity);
        }
        if runtimes.len() + reserved.len() >= MAX_LOADED_CONVERSATIONS {
            return Err(ConversationManagerError::Capacity);
        }
        reserved.insert(id.to_string());
        Ok(())
    }

    /// Register a runtime that was built outside this manager.
    ///
    /// Eval sessions do this so `runtime` can find the parent the tools use.
    #[cfg(test)]
    pub(crate) async fn adopt_runtime(&self, runtime: Arc<TurnHub>) {
        let id = runtime.conversation_id();
        if !valid_conversation_id(&id) {
            return;
        }
        self.runtimes.lock().await.insert(id, runtime);
    }

    pub(super) async fn publish_runtime(&self, id: String, runtime: Arc<TurnHub>) {
        let mut runtimes = self.runtimes.lock().await;
        self.reserved.lock().await.remove(&id);
        if self.closed.load(Ordering::Acquire) {
            drop(runtimes);
            runtime.shutdown().await;
            return;
        }
        runtimes.insert(id, runtime);
    }

    pub(super) async fn release_runtime(&self, id: &str) {
        let _runtimes = self.runtimes.lock().await;
        self.reserved.lock().await.remove(id);
    }

    pub(super) async fn build_runtime(
        &self,
        session: SessionHandle,
        spec: &'static AgentSpec,
        workspace: &Path,
        offer: &ClientOffer,
    ) -> Result<Arc<TurnHub>, ConversationManagerError> {
        let id = conversation_id(&session);
        let log = Arc::new(Mutex::new(EventLog::new_for(&id)));
        let bus = Arc::new(ToolBus::new(Arc::clone(&log), id.clone()));
        let input = Arc::new(InputBroker::new());
        let (pending, dispatcher) = {
            let session_guard =
                lock_session(&session).map_err(|_| ConversationManagerError::Build)?;
            let dispatcher = session_guard.origin() == ConversationOrigin::Dispatcher;
            let pending = session_guard
                .pending_records()
                .into_iter()
                .map(|pending| PendingJob {
                    command_id: pending.command_id,
                    prompt: pending.text,
                    images: pending.images,
                    unattended: false,
                    mode: match pending.mode.as_str() {
                        "steer" => v1::PromptMode::Steer,
                        _ => v1::PromptMode::Queue,
                    },
                    target_command_id: pending.target_command_id,
                })
                .collect();
            (pending, dispatcher)
        };
        let model = Arc::new(std::sync::Mutex::new(self.default_model()));
        let thinking = Arc::new(std::sync::Mutex::new(self.boot_thinking.clone()));
        let tool_state = Arc::new(RuntimeToolState::new(
            Arc::clone(&model),
            Arc::clone(&thinking),
        ));
        let client_broker = Arc::new(super::super::ClientBroker::new());
        let trusted = Arc::new(AtomicBool::new(false));
        let delegate = self.delegate_client && (offer.fs_read || offer.fs_write || offer.terminal);
        let client_session = Arc::new(super::super::ClientSession {
            delegate,
            fs_read: offer.fs_read,
            fs_write: offer.fs_write,
            terminal: offer.terminal,
            elicitation: offer.elicitation,
            external_host: offer.external_host,
            broker: Arc::clone(&client_broker),
        });
        tracing::debug!(
            elicitation = client_session.offers_elicitation(),
            delegate,
            "conversation client"
        );
        let plugins = start_plugins_for_runtime(
            &self.plugins,
            &RuntimePluginContext {
                parent_id: id.clone(),
                primary_conversation: spec.primary,
                tool_state: Arc::clone(&tool_state),
                client: Arc::clone(&client_session),
                workspace: workspace.to_path_buf(),
                host_bins: self.host_bins.clone(),
                shell_host: self.shell_host,
                input: Arc::clone(&input),
                owns_session: true,
            },
        )
        .await
        .map_err(|_| ConversationManagerError::Build)?;
        let mut plugins = plugins;
        if !offer.mcp.is_empty() {
            match crate::plugins::mcp::McpRuntime::connect(&offer.mcp).await {
                Ok(mcp) => plugins.push(Arc::new(mcp)),
                Err(_) => {
                    shutdown_plugins(&plugins).await;
                    return Err(ConversationManagerError::Build);
                }
            }
        }
        let single = spec.single(self.coordination.into());
        let policy = self
            .agent_coordinator
            .as_ref()
            .map(|agents| agents.lua_policy())
            .unwrap_or_default();
        let attended = narrowed_tools(spec, single, false, &policy);
        let tools = match if let Some(names) = &attended {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            registry_from_selected(
                &plugins,
                Arc::clone(&bus),
                Arc::new(
                    self.approval_policy
                        .gate_with_mode(Arc::clone(&input), true, Arc::clone(&trusted))
                        .observing(plugins.clone()),
                ),
                ToolSelection::Only(&refs),
            )
            .await
        } else {
            registry_from_selected(
                &plugins,
                Arc::clone(&bus),
                Arc::new(
                    self.approval_policy
                        .gate_with_mode(Arc::clone(&input), true, Arc::clone(&trusted))
                        .observing(plugins.clone()),
                ),
                tool_selection(spec.tools.select(single, false)),
            )
            .await
        } {
            Ok(tools) => tools,
            Err(_) => {
                shutdown_plugins(&plugins).await;
                return Err(ConversationManagerError::Build);
            }
        };
        let unattended = narrowed_tools(spec, single, true, &policy);
        let unattended_tools = match if let Some(names) = &unattended {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            registry_from_selected(
                &plugins,
                Arc::clone(&bus),
                Arc::new(
                    self.approval_policy
                        .gate_with_mode(Arc::clone(&input), false, Arc::clone(&trusted))
                        .observing(plugins.clone()),
                ),
                ToolSelection::Only(&refs),
            )
            .await
        } else {
            registry_from_selected(
                &plugins,
                Arc::clone(&bus),
                Arc::new(
                    self.approval_policy
                        .gate_with_mode(Arc::clone(&input), false, Arc::clone(&trusted))
                        .observing(plugins.clone()),
                ),
                tool_selection(spec.tools.select(single, true)),
            )
            .await
        } {
            Ok(tools) => tools,
            Err(_) => {
                shutdown_plugins(&plugins).await;
                return Err(ConversationManagerError::Build);
            }
        };
        let workflow_rounds = if spec.primary {
            self.tool_loop_rounds
        } else {
            self.tool_loop_rounds.max(self.swarm.task_max_steps)
        };
        let workflows = match registry_from_plugins(&plugins, workflow_rounds) {
            Ok(workflows) => workflows,
            Err(_) => {
                shutdown_plugins(&plugins).await;
                return Err(ConversationManagerError::Build);
            }
        };
        let (tools, unattended_tools) = if dispatcher {
            (
                omit_tools(tools, DISPATCHER_OMIT).await,
                omit_tools(unattended_tools, DISPATCHER_OMIT).await,
            )
        } else {
            (tools, unattended_tools)
        };
        let runtime = Arc::new(TurnHub::new_with_session(TurnHubConfig {
            log,
            completer: Arc::clone(&self.completer),
            plugins,
            tools,
            unattended_tools,
            bus,
            input,
            client: client_broker,
            trusted,
            tool_state,
            slots: ModelSlots { model, thinking },
            pending,
            session: Some(session),
            conversation_id: id,
            max_tool_rounds: spec.rounds(self.max_tool_rounds, self.swarm.task_max_steps),
            workflows,
            skip_approvals: self.approval_policy.skips_approvals(),
            context_windows: self.context_windows.clone(),
            coordination: spec.coordination_mode(self.coordination.into()).into(),
            agents: self.agent_coordinator.clone(),
            agent: spec,
            client_prompt: offer.system_prompt.clone(),
            bind_plugin_session: true,
        }));
        runtime.start_pending().await;
        Ok(runtime)
    }
}
