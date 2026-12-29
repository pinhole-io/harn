//! Wrap each plugin tool so `Hook::BeforeTool` can reject the call.
//!
//! Each call queues a tool event on the turn lane and notifies plugins. The
//! turn loop stores that event after the thinking and text ahead of it. With
//! no lane, the call stores the event itself. The event has the tool name,
//! the arguments, and a short reason. The tracing line records the conversation
//! id, the command id, the tool name, and the reason.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use harn_protocol::v1;
use harn_protocol::{ToolEventParts, tool_event};
use superglue::tools::{Tool, ToolInvokeError, ToolRegistry, ToolSpec};
use tokio::sync::Mutex;

use super::approval::ApprovalGate;
#[cfg(test)]
use super::approval::{ApprovalPolicy, PolicyDecision, Rule};
use super::plugin::{
    ApprovalResourceProjector, AuditArgumentProjector, AuditResultProjector, Hook, PluginError,
    ToolNotice, ToolPoint, ToolRequest, TurnPlugin, notify_tool, run_hook,
};
use super::{PieceLane, StreamPiece, ToolPiece};
use crate::server::log::{EventLog, SOURCE_SERVER};

mod tool;

#[cfg(test)]
use tool::{argument_json, tool_failure};

/// Parent conversation for the tool call on this task.
#[derive(Clone)]
pub(crate) struct ToolParent {
    pub(crate) conversation_id: String,
    pub(crate) command_id: String,
}

tokio::task_local! {
    static TOOL_PARENT: ToolParent;
}

/// Parent of the tool call running on this task.
pub(crate) fn tool_parent() -> Option<ToolParent> {
    TOOL_PARENT.try_with(Clone::clone).ok()
}

/// Run `future` as a tool call from `conversation_id`.
#[cfg(test)]
pub(crate) async fn with_tool_parent<T>(
    conversation_id: impl Into<String>,
    command_id: impl Into<String>,
    future: impl std::future::Future<Output = T>,
) -> T {
    TOOL_PARENT
        .scope(
            ToolParent {
                conversation_id: conversation_id.into(),
                command_id: command_id.into(),
            },
            future,
        )
        .await
}

fn next_call_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Shared turn id and event log for tool events.
pub(crate) struct ToolBus {
    log: Arc<Mutex<EventLog>>,
    conversation_id: String,
    command_id: Mutex<Option<String>>,
    lane: Mutex<Option<Arc<PieceLane>>>,
}

impl ToolBus {
    pub(crate) fn new(log: Arc<Mutex<EventLog>>, conversation_id: impl Into<String>) -> Self {
        Self {
            log,
            conversation_id: conversation_id.into(),
            command_id: Mutex::new(None),
            lane: Mutex::new(None),
        }
    }

    pub(crate) fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    /// `drive` installs `lane` before the model call and clears it after.
    pub(crate) async fn install_lane(&self, lane: Arc<PieceLane>) {
        *self.lane.lock().await = Some(lane);
    }

    /// Drop the lane so a later call stores its event directly.
    pub(crate) async fn clear_lane(&self) {
        *self.lane.lock().await = None;
    }

    pub(crate) async fn set_command(&self, command_id: &str) {
        *self.command_id.lock().await = Some(command_id.to_string());
    }

    pub(crate) async fn clear_command(&self) {
        *self.command_id.lock().await = None;
    }

    pub(crate) async fn command(&self) -> Option<String> {
        self.command_id.lock().await.clone()
    }

    /// Queue `piece` on the turn lane. Store it now when no lane is installed.
    pub(crate) async fn enqueue_tool(&self, piece: ToolPiece) {
        if let Some(lane) = self.lane.lock().await.clone() {
            lane.push(StreamPiece::Tool(piece));
            return;
        }
        self.record_tool(piece).await;
    }

    /// Store a tool event. The turn loop calls this after flushing text.
    pub(crate) async fn record_tool(&self, piece: ToolPiece) {
        let Some(command_id) = self.command().await else {
            return;
        };
        self.store(&command_id, &piece).await;
    }

    async fn store(&self, command_id: &str, piece: &ToolPiece) {
        let phase = match piece.point {
            ToolPoint::Call => v1::ToolPhase::Call,
            ToolPoint::Result => v1::ToolPhase::Result,
            ToolPoint::Blocked => v1::ToolPhase::Blocked,
        };
        let event = tool_event(ToolEventParts {
            command_id,
            name: &piece.name,
            phase,
            ok: piece.ok,
            error: &piece.error,
            arguments: &piece.arguments,
            call_id: &piece.call_id,
            result: &crate::fault::redact_secrets(&piece.result),
            owner: "",
        });
        let mut log = self.log.lock().await;
        if log.append_stored(SOURCE_SERVER, event).is_err() {
            tracing::warn!("failed to encode event");
        }
    }
}

/// Build one registry from `plugins`, in order.
///
/// A repeated tool name fails with the duplicate-plugin error.
#[cfg(test)]
pub(crate) async fn registry_from(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
) -> Result<ToolRegistry, PluginError> {
    registry_from_excluding(plugins, bus, &[]).await
}

/// Build a registry while omitting tools with the listed names.
#[cfg(test)]
pub(crate) async fn registry_from_excluding(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
    excluded: &[&str],
) -> Result<ToolRegistry, PluginError> {
    let approval = Arc::new(ApprovalPolicy::allow_all(std::path::Path::new(".")).gate(
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        true,
    ));
    registry_from_selected(plugins, bus, approval, ToolSelection::AllExcept(excluded)).await
}

pub(crate) enum ToolSelection<'a> {
    All,
    Only(&'a [&'a str]),
    AllExcept(&'a [&'a str]),
}

pub(crate) async fn registry_from_selected(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
    approval: Arc<ApprovalGate>,
    selection: ToolSelection<'_>,
) -> Result<ToolRegistry, PluginError> {
    let registry = ToolRegistry::new();
    for plugin in plugins {
        for registration in plugin.tool_registrations() {
            let tool = registration.tool;
            let name = tool.spec().name;
            let selected = match &selection {
                ToolSelection::All => true,
                ToolSelection::Only(names) => names.iter().any(|allowed| *allowed == name),
                ToolSelection::AllExcept(names) => !names.iter().any(|excluded| *excluded == name),
            };
            if !selected {
                continue;
            }
            let gated = Arc::new(GatedTool {
                inner: tool,
                plugins: plugins.to_vec(),
                bus: Arc::clone(&bus),
                approval: Arc::clone(&approval),
                approval_resource: registration.approval_resource,
                approval_detail: registration.approval_detail,
                skip_approvals_allowed: registration.skip_approvals_allowed,
                exact_unattended_rule: registration.exact_unattended_rule,
                audit_arguments: registration.audit_arguments,
                audit_result: registration.audit_result,
                logged_result: registration.logged_result,
            });
            if registry
                .register_with_policy(gated, registration.retry_policy)
                .await
                .is_err()
            {
                tracing::warn!("duplicate tool");
                return Err(PluginError::duplicate());
            }
        }
    }
    Ok(registry)
}

struct GatedTool {
    inner: Arc<dyn Tool>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    bus: Arc<ToolBus>,
    approval: Arc<ApprovalGate>,
    approval_resource: Option<ApprovalResourceProjector>,
    approval_detail: Option<&'static str>,
    skip_approvals_allowed: bool,
    exact_unattended_rule: bool,
    audit_arguments: Option<AuditArgumentProjector>,
    audit_result: Option<AuditResultProjector>,
    logged_result: Option<AuditResultProjector>,
}

#[cfg(test)]
mod tests;
