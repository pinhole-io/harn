use super::enqueue::ChildLaunch;
use super::judge::unique_id;
use super::shell_loop::ShellLoop;
use super::*;

impl AgentCoordinator {
    /// Conversation id of one child record owned by `parent_id`.
    pub(crate) fn child_conversation_id(&self, parent_id: &str, record_id: &str) -> Option<String> {
        let record_id = self.resolve_record_id(parent_id, record_id)?;
        load_records(&self.root, parent_id)
            .into_iter()
            .find(|record| record.id == record_id && !record.child_id.is_empty())
            .map(|record| record.child_id)
    }

    /// Conversation ids for terminal child results that the parent has not seen.
    pub(crate) fn pending_result_child_ids(&self, parent_id: &str) -> Vec<String> {
        load_records(&self.root, parent_id)
            .into_iter()
            .filter(|record| {
                record.state.terminal() && !record.delivered && !record.child_id.is_empty()
            })
            .map(|record| record.child_id)
            .collect()
    }

    pub(super) async fn allowed_child(
        &self,
        parent_id: &str,
        spec: &'static AgentSpec,
    ) -> Result<&'static AgentSpec, &'static str> {
        let manager = self.manager().await?;
        let parent = match manager.runtime(parent_id).await {
            Ok(parent) => parent,
            Err(crate::turns::ConversationManagerError::NotFound) => {
                return Err("agent runtime unavailable");
            }
            Err(_) => return Err("agent runtime unavailable"),
        };
        if parent.agent.allows_child(spec.id) {
            Ok(spec)
        } else {
            Err("invalid profile")
        }
    }

    pub(super) fn launch_child(
        self: &Arc<Self>,
        record: AgentRecord,
        runtime: Arc<TurnHub>,
        prompt: String,
        task_id: Option<String>,
    ) {
        let cancel = CancellationToken::new();
        let coordinator = Arc::clone(self);
        tokio::spawn(async move {
            let timeout = std::time::Duration::from_secs(
                coordinator.settings.lock().await.limits.task_timeout_secs,
            );
            coordinator.active.lock().await.insert(
                record.id.clone(),
                AgentHandle {
                    cancel: cancel.clone(),
                },
            );
            let slots = Arc::clone(&*coordinator.server_slots.lock().await);
            let Ok(_permit) = slots.acquire().await else {
                if let Some(task_id) = &task_id {
                    coordinator
                        .note_swarm(
                            &record.parent_id,
                            task_id,
                            None,
                            ChildOutcome::Failed,
                            "agent capacity unavailable",
                        )
                        .await;
                }
                coordinator
                    .finish(
                        &record,
                        AgentState::Failed,
                        "",
                        "agent capacity unavailable",
                    )
                    .await;
                return;
            };
            coordinator
                .update(&record, AgentState::Running, "running", "", "")
                .await;
            let report = run_child(ChildLaunch {
                runtime,
                prompt,
                cancel: cancel.clone(),
                coordinator: Arc::clone(&coordinator),
                parent_id: record.parent_id.clone(),
                agent_id: record.id.clone(),
                shutdown: coordinator.shutdown.clone(),
                timeout,
            })
            .await;
            let (state, output, error, outcome) = match report.outcome {
                ChildOutcome::Completed => (
                    AgentState::Completed,
                    report.text.clone(),
                    String::new(),
                    ChildOutcome::Completed,
                ),
                ChildOutcome::Cancelled => (
                    AgentState::Cancelled,
                    String::new(),
                    report.text.clone(),
                    ChildOutcome::Cancelled,
                ),
                ChildOutcome::Failed => (
                    AgentState::Failed,
                    String::new(),
                    report.text.clone(),
                    ChildOutcome::Failed,
                ),
                ChildOutcome::Looped => (
                    AgentState::Failed,
                    String::new(),
                    report.text.clone(),
                    ChildOutcome::Looped,
                ),
                ChildOutcome::TimedOut => (
                    AgentState::Failed,
                    String::new(),
                    report.text.clone(),
                    ChildOutcome::TimedOut,
                ),
            };
            if let Some(task_id) = task_id {
                coordinator
                    .note_swarm(&record.parent_id, &task_id, Some(report), outcome, &error)
                    .await;
            }
            coordinator.finish(&record, state, &output, &error).await;
        });
    }
}

pub(super) async fn run_child(launch: ChildLaunch) -> ChildReport {
    let ChildLaunch {
        runtime,
        prompt,
        cancel,
        coordinator,
        parent_id,
        agent_id,
        shutdown,
        timeout,
    } = launch;
    let command_id = unique_id();
    let mut subscription = runtime.subscribe(0).await;
    let command = v1::UiCommand {
        command_id: command_id.clone(),
        source: "server".to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Submit(v1::Submit {
            text: prompt,
            unattended: true,
            images: Vec::new(),
        })),
    };
    let reject_reason = match runtime.handle(command).await {
        CommandOutcome::Ack(ack) if ack.accepted => None,
        CommandOutcome::Ack(ack) => Some(ack.error),
        CommandOutcome::BadRequest(reason) => Some(reason.to_string()),
    };
    let mut tools = Vec::new();
    let mut shell_ok = false;
    let mut shell_failed = false;
    let mut last_shell_ok = false;
    let mut shell_failures = Vec::new();
    let mut shell_loop = ShellLoop::default();
    let mut prompt_tokens = 0u32;
    let mut steps = 0u32;
    let finish = |outcome: ChildOutcome,
                  text: String,
                  tools: Vec<String>,
                  shell_ok: bool,
                  shell_failed: bool,
                  last_shell_ok: bool,
                  shell_failures: Vec<String>,
                  prompt_tokens: u32,
                  steps: u32| ChildReport {
        outcome,
        text,
        tools,
        shell_ok,
        shell_failed,
        last_shell_ok,
        shell_failures,
        prompt_tokens,
        steps,
    };
    if let Some(reason) = reject_reason {
        let message = if reason.trim().is_empty() {
            "child turn was rejected".to_string()
        } else {
            format!("child turn was rejected: {}", reason.trim())
        };
        return finish(
            ChildOutcome::Failed,
            message,
            tools,
            shell_ok,
            shell_failed,
            last_shell_ok,
            shell_failures,
            prompt_tokens,
            steps,
        );
    }
    let label = coordinator
        .status(&parent_id, &agent_id)
        .await
        .map(|record| record.label)
        .unwrap_or_default();
    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);
    loop {
        let event = if let Some(event) = subscription.replay.pop() {
            event
        } else {
            tokio::select! {
                _ = cancel.cancelled() => {
                    runtime.cancel_active().await;
                    return finish(
                        ChildOutcome::Cancelled,
                        "cancelled".to_string(),
                        tools,
                        shell_ok,
                        shell_failed,
                        last_shell_ok,
                        shell_failures,
                        prompt_tokens,
                        steps,
                    );
                }
                _ = shutdown.cancelled() => {
                    runtime.cancel_active().await;
                    return finish(
                        ChildOutcome::Cancelled,
                        "cancelled".to_string(),
                        tools,
                        shell_ok,
                        shell_failed,
                        last_shell_ok,
                        shell_failures,
                        prompt_tokens,
                        steps,
                    );
                }
                _ = &mut sleep => {
                    runtime.cancel_active().await;
                    return finish(
                        ChildOutcome::TimedOut,
                        "agent timed out".to_string(),
                        tools,
                        shell_ok,
                        shell_failed,
                        last_shell_ok,
                        shell_failures,
                        prompt_tokens,
                        steps,
                    );
                }
                event = subscription.live.recv() => match event {
                    Ok(event) => event,
                    Err(_) => {
                        return finish(
                            ChildOutcome::Failed,
                            "child event stream ended".to_string(),
                            tools,
                            shell_ok,
                            shell_failed,
                            last_shell_ok,
                            shell_failures,
                            prompt_tokens,
                            steps,
                        );
                    }
                }
            }
        };
        let mut decoder = harn_protocol::FrameDecoder::new();
        let Ok(payloads) = decoder.push(&event.frame) else {
            continue;
        };
        let Some(payload) = payloads.first() else {
            continue;
        };
        let Ok(envelope) = harn_protocol::decode_message::<v1::AgentEventEnvelope>(payload) else {
            continue;
        };
        let Some(body) = envelope.event.and_then(|event| event.event) else {
            continue;
        };
        match body {
            v1::agent_event::Event::Assistant(reply) if reply.command_id == command_id => {
                if let Some(tokens) = reply.prompt_tokens {
                    prompt_tokens = prompt_tokens.max(tokens);
                }
                return finish(
                    ChildOutcome::Completed,
                    reply.text,
                    tools,
                    shell_ok,
                    shell_failed,
                    last_shell_ok,
                    shell_failures,
                    prompt_tokens,
                    steps,
                );
            }
            v1::agent_event::Event::Error(error) if error.command_id == command_id => {
                return finish(
                    ChildOutcome::Failed,
                    error.message,
                    tools,
                    shell_ok,
                    shell_failed,
                    last_shell_ok,
                    shell_failures,
                    prompt_tokens,
                    steps,
                );
            }
            v1::agent_event::Event::InputRequest(mut request)
                if request.command_id == command_id =>
            {
                request.agent_id = agent_id.clone();
                coordinator.waiting(&parent_id, &agent_id).await;
                coordinator.forward_input(&parent_id, request).await;
            }
            v1::agent_event::Event::Tool(tool) if tool.command_id == command_id => {
                if tool.phase == v1::ToolPhase::Result as i32
                    || tool.phase == v1::ToolPhase::Blocked as i32
                {
                    steps = steps.saturating_add(1);
                    tools.push(tool.name.clone());
                }
                if tool.phase == v1::ToolPhase::Result as i32 && tool.name == "shell" {
                    let ok = shell_command_ok(tool.ok, &tool.result);
                    last_shell_ok = ok;
                    if ok {
                        shell_ok = true;
                    } else {
                        shell_failed = true;
                        if shell_failures.len() < swarm::MAX_SHELL_FAILURES {
                            shell_failures.push(swarm::format_shell_failure(
                                &tool.arguments,
                                &tool.error,
                                &tool.result,
                            ));
                        }
                    }
                }
                coordinator
                    .mirror_tool(&parent_id, &agent_id, &label, &tool)
                    .await;
                if tool.phase == v1::ToolPhase::Result as i32
                    && tool.name == "shell"
                    && shell_loop.observe(&tool.arguments, &tool.result)
                {
                    runtime.cancel_active().await;
                    return finish(
                        ChildOutcome::Looped,
                        swarm::format_shell_loop(&tool.arguments),
                        tools,
                        shell_ok,
                        shell_failed,
                        last_shell_ok,
                        shell_failures,
                        prompt_tokens,
                        steps,
                    );
                }
            }
            _ => {}
        }
    }
}
