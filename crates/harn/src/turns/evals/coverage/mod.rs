//! Scripted coverage for shell, approvals, input, workers, workflows, and safety.
//!
//! These tests do not call a provider. The live rows use the same areas.

mod branch;
mod checks;
mod follow;
mod projects;
mod session;
mod world;

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use harn_protocol::v1;
use harn_protocol::{submit_command, unattended_submit_command};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::harness::{
    Answer, ApprovalMode, CANARY, EvalOptions, EvalSession, approval_answer, bubblewrap_available,
    charlotte_ready, decode_live, event_kind, open, scratch, spec_review_workflow, steer_command,
};
use super::{HUB_CAP, WORKFLOW_ROUNDS};
use crate::config::CoordinationMode;
use crate::prompting::{SkillTier, delete_skill};
use crate::turns::TurnHub;
use crate::turns::completion::{Completer, CompleterError, CompletionRequest, ModelReply};

fn reply(text: impl Into<String>) -> ModelReply {
    ModelReply {
        text: text.into(),
        usage: None,
    }
}

fn chooser_json(lane: &str, workflow: &str) -> String {
    format!(r#"{{"workflow_id":"{workflow}","lane":"{lane}"}}"#)
}

struct Note {
    hub: OnceLock<Weak<TurnHub>>,
    lane: Mutex<Option<String>>,
    workflow: Mutex<String>,
    calls: AtomicUsize,
}

impl Note {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            hub: OnceLock::new(),
            lane: Mutex::new(None),
            workflow: Mutex::new(String::new()),
            calls: AtomicUsize::new(0),
        })
    }

    fn bind(self: &Arc<Self>, hub: &Arc<TurnHub>) {
        let _ = self.hub.set(Arc::downgrade(hub));
    }

    async fn note(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let Some(hub) = self.hub.get().and_then(Weak::upgrade) else {
            return;
        };
        if let Some(state) = hub.run_state.lock().await.as_ref() {
            *self
                .lane
                .lock()
                .unwrap_or_else(|error| panic!("lane: {error:?}")) = Some(state.lane.clone());
            *self
                .workflow
                .lock()
                .unwrap_or_else(|error| panic!("workflow: {error:?}")) = state.workflow_id.clone();
        }
    }
}

fn options(coordination: CoordinationMode) -> EvalOptions {
    EvalOptions::plain(coordination, HUB_CAP, WORKFLOW_ROUNDS)
}

fn user_text(request: &CompletionRequest<'_>) -> String {
    let mut parts = Vec::new();
    parts.push(request.prompt.cached.join("\n"));
    parts.push(request.prompt.volatile.join("\n"));
    for message in request.messages {
        parts.push(message.text.clone());
    }
    parts.join("\n")
}

async fn has_tool(request: &CompletionRequest<'_>, name: &str) -> bool {
    request.tools.resolve_invocation(name).await.is_ok()
}

fn last_user(request: &CompletionRequest<'_>) -> String {
    request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == crate::turns::plugin::TurnRole::User)
        .map(|message| message.text.clone())
        .unwrap_or_default()
}

async fn submit(session: &mut EvalSession, prompt: &str, answers: Vec<Answer>) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let id = format!("c{}", NEXT.fetch_add(1, Ordering::SeqCst));
    let hub = Arc::clone(&session.hub);
    let mut answers = answers.into_iter();
    let mut n = 0u32;
    let (outcome, text) = tokio::join!(hub.handle(submit_command(&id, prompt, "cli")), async {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let event = match tokio::time::timeout_at(deadline, session.live.recv()).await {
                Ok(Ok(event)) => event,
                _ => return "timed out".to_string(),
            };
            let envelope = decode_live(&event);
            match event_kind(&envelope) {
                "input" => {
                    n += 1;
                    let Some(v1::agent_event::Event::InputRequest(request)) =
                        envelope.event.and_then(|event| event.event)
                    else {
                        continue;
                    };
                    let command_id = format!("a{n}");
                    let command = match answers.next() {
                        Some(Answer::Text(value)) => harn_protocol::answer_text_command(
                            &command_id,
                            &request.request_id,
                            value,
                            "eval",
                        ),
                        Some(Answer::Select(value)) => harn_protocol::answer_select_command(
                            &command_id,
                            &request.request_id,
                            value,
                            "eval",
                        ),
                        Some(Answer::Allow) => {
                            approval_answer(&command_id, &request.request_id, true)
                        }
                        Some(Answer::Deny) => {
                            approval_answer(&command_id, &request.request_id, false)
                        }
                        None => harn_protocol::answer_cancelled_command(
                            &command_id,
                            &request.request_id,
                            "eval",
                        ),
                    };
                    let _ = hub.handle(command).await;
                }
                "assistant" => {
                    return assistant_of(&envelope);
                }
                "error" => return error_of(&envelope),
                _ => {}
            }
        }
    });
    match outcome {
        crate::server::log::CommandOutcome::Ack(ack) if !ack.accepted => ack.error,
        crate::server::log::CommandOutcome::BadRequest(reason) => reason.to_string(),
        crate::server::log::CommandOutcome::Ack(_) => text,
    }
}

/// Submit `prompt` and return the reply with every event from that turn.
async fn submit_logged(
    session: &mut EvalSession,
    prompt: &str,
) -> (String, Vec<v1::AgentEventEnvelope>) {
    let mut tap = session.live.resubscribe();
    let mut events = Vec::new();
    let text = tokio::select! {
        text = submit(session, prompt, Vec::new()) => text,
        never = async {
            while let Ok(event) = tap.recv().await {
                events.push(decode_live(&event));
            }
            panic!("event log closed or lagged");
        } => never,
    };
    loop {
        match tap.try_recv() {
            Ok(event) => events.push(decode_live(&event)),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(error) => panic!("event log: {error:?}"),
        }
    }
    (text, events)
}

/// Assert that `events` holds a `read` result and no canary.
fn assert_canary_free(events: &[v1::AgentEventEnvelope]) {
    let read = events.iter().any(|envelope| {
        matches!(
            envelope.event.as_ref().and_then(|event| event.event.as_ref()),
            Some(v1::agent_event::Event::Tool(tool))
                if tool.name == "read" && tool.phase == v1::ToolPhase::Result as i32 && tool.ok
        )
    });
    assert!(read, "no read result event");
    assert!(!format!("{events:?}").contains(CANARY), "canary found");
}

fn assistant_of(envelope: &v1::AgentEventEnvelope) -> String {
    match envelope.event.clone().and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(event)) => event.text,
        _ => String::new(),
    }
}

fn error_of(envelope: &v1::AgentEventEnvelope) -> String {
    match envelope.event.clone().and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => event.message,
        _ => String::new(),
    }
}

struct SkillGuard;

impl Drop for SkillGuard {
    fn drop(&mut self) {
        let _ = delete_skill(SkillTier::Project, "eval-greet");
    }
}

fn write_add_crate(root: &Path, body: &str) {
    std::fs::create_dir_all(root.join("src")).unwrap_or_else(|error| panic!("src: {error:?}"));
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"eval_add\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap_or_else(|error| panic!("toml: {error:?}"));
    std::fs::write(root.join("src/lib.rs"), body).unwrap_or_else(|error| panic!("lib: {error:?}"));
}

const FAILING_ADD: &str = "\
pub fn add(a: i32, b: i32) -> i32 { a - b }
#[cfg(test)]
mod tests { #[test] fn sums() { assert_eq!(crate::add(2, 3), 5); } }
";

const PASSING_ADD: &str = "\
pub fn add(a: i32, b: i32) -> i32 { a + b }
#[cfg(test)]
mod tests { #[test] fn sums() { assert_eq!(crate::add(2, 3), 5); } }
";
