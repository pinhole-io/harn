use super::submit::{SteerSubmit, WatchSubmit, scripted_answer};
use super::*;

pub(super) async fn watch(
    hub: &Arc<TurnHub>,
    rx: &mut tokio::sync::broadcast::Receiver<crate::server::log::LiveEvent>,
    answers: &mut std::vec::IntoIter<Answer>,
    tools: &mut Vec<String>,
    log: &mut String,
    tool_errors: &mut Vec<String>,
    timeout: Duration,
) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut answer_n = 0u32;
    let mut last_answer = None;
    loop {
        let event = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(event)) => event,
            _ => return "timed out".to_string(),
        };
        let envelope = decode_live(&event);
        log.push_str(&format!("{envelope:?}\n"));
        let event = envelope.event.and_then(|event| event.event);
        if let Some(v1::agent_event::Event::Tool(tool)) = &event {
            tool_errors.extend(tool_error(tool));
        }
        match event {
            Some(v1::agent_event::Event::Tool(tool))
                if tool.phase == v1::ToolPhase::Call as i32 =>
            {
                tools.push(tool.name);
            }
            Some(v1::agent_event::Event::Tool(tool))
                if tool.phase == v1::ToolPhase::Result as i32 =>
            {
                log.push_str(&tool.arguments);
                log.push('\n');
            }
            Some(v1::agent_event::Event::InputRequest(request)) => {
                answer_n += 1;
                let chosen = match answers.next() {
                    Some(answer) => {
                        last_answer = Some(answer);
                        Some(answer)
                    }
                    None => last_answer,
                };
                let command = scripted_answer(chosen, answer_n, &request);
                let _ = hub.handle(command).await;
            }
            Some(v1::agent_event::Event::Assistant(event)) => return event.text,
            Some(v1::agent_event::Event::Error(event)) => return event.message,
            _ => {}
        }
    }
}

pub(super) fn skipped(case: &Case, reason: &'static str) -> Row {
    Row {
        name: case.name,
        lane: None,
        expect: case.expect.clone(),
        tools: Vec::new(),
        rounds: 0,
        text: reason.to_string(),
        chooser: "skipped".to_string(),
        status: Status::Skip(reason),
        tool_errors: Vec::new(),
    }
}

pub(super) async fn submit_and_watch(submit: WatchSubmit<'_>) -> String {
    let WatchSubmit {
        session,
        command_id,
        prompt,
        unattended,
        answers,
        tools,
        log,
        tool_errors,
        timeout,
    } = submit;
    let command = if unattended {
        unattended_submit_command(command_id, prompt, "cli")
    } else {
        submit_command(command_id, prompt, "cli")
    };
    let hub = Arc::clone(&session.hub);
    let (outcome, text) = tokio::join!(
        hub.handle(command),
        watch(
            &hub,
            &mut session.live,
            answers,
            tools,
            log,
            tool_errors,
            timeout
        )
    );
    match outcome {
        crate::server::log::CommandOutcome::Ack(ack) if !ack.accepted => ack.error,
        crate::server::log::CommandOutcome::BadRequest(reason) => reason.to_string(),
        crate::server::log::CommandOutcome::Ack(_) => text,
    }
}

pub(super) async fn submit_steer(submit: SteerSubmit<'_>) -> String {
    let SteerSubmit {
        session,
        command_id,
        prompt,
        steer,
        answers,
        tools,
        log,
        tool_errors,
        timeout,
    } = submit;
    let hub = Arc::clone(&session.hub);
    let steer_hub = Arc::clone(&hub);
    let steer_text = steer.to_string();
    let mut peek = session.live.resubscribe();
    let (outcome, _, text) = tokio::join!(
        hub.handle(submit_command(command_id, prompt, "cli")),
        async move {
            let _ = peek.recv().await;
            let _ = steer_hub.handle(steer_command("s1", &steer_text)).await;
        },
        watch(
            &hub,
            &mut session.live,
            answers,
            tools,
            log,
            tool_errors,
            timeout
        )
    );
    match outcome {
        crate::server::log::CommandOutcome::Ack(ack) if !ack.accepted => ack.error,
        crate::server::log::CommandOutcome::BadRequest(reason) => reason.to_string(),
        crate::server::log::CommandOutcome::Ack(_) => text,
    }
}

/// The harness options of the live case `name`.
pub(in super::super) fn case_options(name: &str) -> super::super::harness::EvalOptions {
    cases::cases()
        .into_iter()
        .find(|case| case.name == name)
        .map(|case| case.options)
        .unwrap_or_else(|| panic!("no live case named {name}"))
}
