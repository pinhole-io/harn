use super::line::{decode_frame, known_plugin_settings, window_plugins};
use super::*;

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

    pub(super) async fn open_in_locked(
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

    pub(super) async fn dispatch<F>(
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
}
