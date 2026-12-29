use super::descriptor::StreamState;
use super::frame::{error_frame, next_frame};
use super::*;

pub(super) async fn update_core_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::CoreConfigUpdate>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let Some(store) = &state.config_store else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "config file is unavailable",
        );
    };
    let store = Arc::clone(store);
    let swarm = core_swarm_fields(&request);
    let update = crate::config::CoreFileUpdate {
        skip_approvals: request.skip_approvals,
        shell_host: request.shell_host,
        coordination: request.coordination,
        swarm,
        max_tool_rounds: request.max_tool_rounds.map(u64::from),
        tool_loop_rounds: request.tool_loop_rounds.map(u64::from),
        delegate_client_capabilities: request.delegate_client_capabilities,
    };
    let saved = match tokio::task::spawn_blocking(move || store.save_core(update)).await {
        Ok(result) => result,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    };
    if let Err(error) = saved {
        return core_write_error(error);
    }
    if request.skip_approvals == Some(true) {
        tracing::warn!(skip_approvals = true, "tool approval setting saved");
    }
    if request.shell_host == Some(true) {
        tracing::warn!(shell_host = true, "host shell setting saved");
    }
    protobuf(
        v1::ConfigUpdateResult {
            saved: true,
            restart_required: true,
        }
        .encode_to_vec(),
    )
}

pub(super) fn core_config_message(core: &crate::config::CoreSettings) -> v1::CoreConfig {
    v1::CoreConfig {
        skip_approvals: core.skip_approvals,
        shell_host: core.shell_host,
        coordination: Some(core.coordination.clone()),
        max_parallel_agents: Some(core.max_parallel_agents),
        task_retries: Some(core.task_retries),
        task_max_steps: Some(core.task_max_steps),
        task_max_tokens: Some(core.task_max_tokens),
        task_timeout_secs: u32::try_from(core.task_timeout_secs).ok(),
        run_max_steps: Some(core.run_max_steps),
        run_max_tokens: Some(core.run_max_tokens),
        run_timeout_secs: u32::try_from(core.run_timeout_secs).ok(),
        max_tool_rounds: Some(core.max_tool_rounds),
        tool_loop_rounds: Some(core.tool_loop_rounds),
        delegate_client_capabilities: Some(core.delegate_client_capabilities),
    }
}

pub(super) fn core_write_error(error: crate::ConfigError) -> Response {
    match error {
        crate::ConfigError::TooLarge => {
            text(StatusCode::PAYLOAD_TOO_LARGE, "config file is too large")
        }
        crate::ConfigError::InvalidCoordination
        | crate::ConfigError::InvalidParallelAgents
        | crate::ConfigError::InvalidSwarmLimit
        | crate::ConfigError::InvalidToolRounds
        | crate::ConfigError::InvalidToolLoopRounds => {
            text(StatusCode::BAD_REQUEST, "invalid core setting")
        }
        _ => text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    }
}

pub(super) fn core_swarm_fields(
    request: &v1::CoreConfigUpdate,
) -> Vec<(crate::config::SwarmLimitField, u64)> {
    use crate::config::SwarmLimitField;
    [
        (
            request.max_parallel_agents.map(u64::from),
            SwarmLimitField::MaxParallel,
        ),
        (
            request.task_retries.map(u64::from),
            SwarmLimitField::TaskRetries,
        ),
        (
            request.task_max_steps.map(u64::from),
            SwarmLimitField::TaskMaxSteps,
        ),
        (
            request.task_max_tokens.map(u64::from),
            SwarmLimitField::TaskMaxTokens,
        ),
        (
            request.task_timeout_secs.map(u64::from),
            SwarmLimitField::TaskTimeout,
        ),
        (
            request.run_max_steps.map(u64::from),
            SwarmLimitField::RunMaxSteps,
        ),
        (
            request.run_max_tokens.map(u64::from),
            SwarmLimitField::RunMaxTokens,
        ),
        (
            request.run_timeout_secs.map(u64::from),
            SwarmLimitField::RunTimeout,
        ),
    ]
    .into_iter()
    .filter_map(|(value, field)| value.map(|value| (field, value)))
    .collect()
}

pub(super) async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if !header_matches(&headers, header::ACCEPT, EVENT_STREAM_CONTENT_TYPE) {
        tracing::warn!("event stream rejected: accept header is required");
        return text(StatusCode::NOT_ACCEPTABLE, ACCEPT_REQUIRED);
    }
    let Ok(after) = parse_after(query.as_deref()) else {
        tracing::warn!("event stream rejected: invalid after");
        return text(StatusCode::BAD_REQUEST, INVALID_AFTER);
    };
    let Some(permit) = SubscriberPermit::acquire(&state.subscribers) else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "too many streams");
    };
    let subscription = state.log.lock().await.subscribe(after);
    tracing::debug!(
        after,
        replay = subscription.replay.len(),
        gap = subscription.gap,
        "event subscribe"
    );
    let gap = if subscription.gap {
        match error_frame(EVENT_GAP) {
            Ok(frame) => Some(frame),
            Err(()) => return text(StatusCode::INTERNAL_SERVER_ERROR, ENCODE_FAILED),
        }
    } else {
        None
    };
    let body = Body::from_stream(event_stream(
        subscription,
        gap,
        after,
        state.shutdown.clone(),
        String::new(),
        permit,
    ));
    ([(header::CONTENT_TYPE, EVENT_STREAM_CONTENT_TYPE)], body).into_response()
}

pub(super) async fn command(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        tracing::warn!("command rejected: content type is required");
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let command = match decode_message::<UiCommand>(&body) {
        Ok(command) => command,
        Err(_) => {
            tracing::warn!("command rejected: invalid protobuf");
            return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF);
        }
    };
    let kind = command_kind(&command);
    let requested_model = match command.command.as_ref() {
        Some(v1::ui_command::Command::SetModel(set)) => Some(set.model.clone()),
        _ => None,
    };
    let outcome = if turn_command(&command) {
        if let Some(id) = state.conversations.command_target().await {
            match state.conversations.handle(&id, command).await {
                Ok(outcome) => outcome,
                Err(err) => CommandOutcome::BadRequest(err.message()),
            }
        } else {
            state.hub.handle(command).await
        }
    } else {
        state.log.lock().await.apply(command)
    };
    match outcome {
        CommandOutcome::Ack(ack) => {
            if ack.accepted
                && let Some(model) = requested_model
            {
                state.conversations.remember_model(&model);
            }
            tracing::debug!(command_id = %ack.command_id, "command");
            if ack.accepted {
                tracing::info!(kind, accepted = true, event_seq = ack.event_seq, "command");
            } else {
                tracing::info!(kind, accepted = false, event_seq = ack.event_seq, "command");
            }
            protobuf(ack.encode_to_vec())
        }
        CommandOutcome::BadRequest(reason) => {
            tracing::warn!(reason, "command rejected");
            text(StatusCode::BAD_REQUEST, reason)
        }
    }
}

/// Empty is valid. A NUL or a prompt past the cap is rejected without echoing it.
pub(super) fn client_prompt(text: &str) -> Result<String, &'static str> {
    const LIMIT: usize = 16 * 1024;
    if text.as_bytes().contains(&0) || text.len() > LIMIT {
        return Err("system prompt is invalid");
    }
    Ok(text.trim().to_string())
}

pub(super) fn turn_command(command: &UiCommand) -> bool {
    matches!(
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
    )
}

pub(super) fn command_kind(command: &UiCommand) -> &'static str {
    match &command.command {
        Some(v1::ui_command::Command::Hello(_)) => "hello",
        Some(v1::ui_command::Command::Ping(_)) => "ping",
        Some(v1::ui_command::Command::Send(_)) => "send",
        Some(v1::ui_command::Command::Submit(_)) => "submit",
        Some(v1::ui_command::Command::InvokeSkill(_)) => "invoke_skill",
        Some(v1::ui_command::Command::Cancel(_)) => "cancel",
        Some(v1::ui_command::Command::SetModel(_)) => "set_model",
        Some(v1::ui_command::Command::SetThinking(_)) => "set_thinking",
        Some(v1::ui_command::Command::NewSession(_)) => "new_session",
        Some(v1::ui_command::Command::Branch(_)) => "branch",
        Some(v1::ui_command::Command::Fork(_)) => "fork",
        Some(v1::ui_command::Command::Compact(_)) => "compact",
        Some(v1::ui_command::Command::AnswerInput(_)) => "answer_input",
        Some(v1::ui_command::Command::QueuePrompt(_)) => "queue_prompt",
        Some(v1::ui_command::Command::SteerPrompt(_)) => "steer_prompt",
        Some(v1::ui_command::Command::CancelPending(_)) => "cancel_pending",
        Some(v1::ui_command::Command::SubAgentCancel(_)) => "sub_agent_cancel",
        Some(v1::ui_command::Command::SubAgentResume(_)) => "sub_agent_resume",
        Some(v1::ui_command::Command::SetSessionMode(_)) => "set_session_mode",
        Some(v1::ui_command::Command::ClientResponse(_)) => "client_response",
        None => "unknown",
    }
}

pub(super) fn event_stream(
    subscription: Subscription,
    gap: Option<Bytes>,
    after: u64,
    shutdown: CancellationToken,
    conversation_id: String,
    permit: SubscriberPermit,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send {
    let state = StreamState {
        gap,
        replay: std::collections::VecDeque::from(subscription.replay),
        rx: subscription.live,
        last_seq: after,
        stop: false,
        shutdown,
        conversation_id,
        permit,
    };
    stream::unfold(state, next_frame)
}

pub(super) const MAX_EVENT_SUBSCRIBERS: usize = 32;

impl SubscriberPermit {
    pub(super) fn acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        loop {
            let current = counter.load(Ordering::Acquire);
            if current >= MAX_EVENT_SUBSCRIBERS {
                return None;
            }
            if counter
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(Self {
                    counter: Some(Arc::clone(counter)),
                });
            }
        }
    }
}

impl Drop for SubscriberPermit {
    fn drop(&mut self) {
        if let Some(counter) = &self.counter {
            counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}
