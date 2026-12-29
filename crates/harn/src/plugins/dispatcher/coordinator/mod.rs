use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;

use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use harn_protocol::v1;
use harn_protocol::{FrameDecoder, decode_message};

use super::job::{
    DispatchError, DispatchJob, DispatchRequest, JobStatus, JobView, MAX_JOBS, Recurrence, now_ms,
    valid_id,
};
use super::store::JobStore;
use crate::plugins::sessions::{ConversationOrigin, ConversationVisibility};
use crate::server::log::CommandOutcome;
use crate::turns::ConversationManager;

mod claim;
mod conversation_dispatch;
mod shot;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WakePolicy {
    AllowPast,
    Future,
}

struct DueJob {
    id: String,
    prompt: String,
}

enum ShotEnd {
    Reply {
        conversation_id: String,
        text: String,
    },
    Failed {
        conversation_id: Option<String>,
        message: String,
    },
}

pub(crate) struct DispatcherCoordinator {
    root: PathBuf,
    store: Arc<JobStore>,
    jobs: Mutex<BTreeMap<String, DispatchJob>>,
    manager: Mutex<Option<Weak<ConversationManager>>>,
    changed: Notify,
    shutdown: CancellationToken,
    started: AtomicBool,
    lua_conversations: Arc<StdMutex<HashSet<String>>>,
}

fn event_body(frame: &[u8]) -> Option<v1::agent_event::Event> {
    let mut decoder = FrameDecoder::new();
    let payloads = decoder.push(frame).ok()?;
    let payload = payloads.first()?;
    let envelope = decode_message::<v1::AgentEventEnvelope>(payload).ok()?;
    envelope.event.and_then(|event| event.event)
}

fn mirrored_tool(
    command_id: &str,
    job_id: &str,
    label: &str,
    tool: &v1::ToolEvent,
) -> Option<v1::ToolEvent> {
    if command_id.is_empty() || tool.call_id.is_empty() || label.is_empty() {
        return None;
    }
    Some(v1::ToolEvent {
        command_id: command_id.to_string(),
        name: tool.name.clone(),
        phase: tool.phase,
        ok: tool.ok,
        error: tool.error.clone(),
        arguments: tool.arguments.clone(),
        call_id: format!("dispatch-{job_id}-{}", tool.call_id),
        result: tool.result.clone(),
        owner: label.to_string(),
    })
}

fn command_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "dispatch-{:x}-{:x}",
        now_ms(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
