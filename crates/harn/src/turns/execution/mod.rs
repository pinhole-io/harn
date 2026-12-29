use std::sync::Arc;

use harn_protocol::{assistant_with_usage, delta_event, error_event_for_command, reasoning_event};
use tokio::sync::Mutex;
use tracing::Instrument;

use super::agent::AgentSpec;
use super::completion::{CompleterError, CompletionRequest, PromptBlocks};
use super::control::FailureTracker;
use super::hub::{Finished, Job, TurnHub, TurnStop};
use super::limits::{DELTA_IDLE_MS, ENCODE_FAILED, TURN_CANCELLED};
use super::plugin::{
    ChildReturnNotice, Hook, TurnDone, TurnMessage, TurnPrep, TurnRole, cancel_prompt, run_hook,
    run_prompt,
};
use super::session::{commit_session, empty_projection, lock_session, phase_name, to_turn};
use super::stream::{DeltaBuf, PieceLane, StreamPiece, ToolPiece};
use crate::plugins::sessions::{AssistantDraft, ToolDraft};
use crate::prompting::{PromptBuilder, PromptContext, PromptSlot, PromptSlots};
use crate::server::log::SOURCE_SERVER;

mod lane;
mod store;
mod turn;

pub(crate) fn identity_text(
    agent: &AgentSpec,
    agents: Option<&Arc<crate::plugins::agents::AgentCoordinator>>,
) -> String {
    if agent.primary
        && let Some(identity) = agents.and_then(|agents| agents.identity())
    {
        return identity;
    }
    agent.prompt.to_string()
}

struct CancelPrime(Vec<Arc<dyn super::plugin::TurnPlugin>>);

/// Tool-round cap for one [`TurnHub::drive_limited`] call.
pub(crate) struct ToolRoundLimit {
    pub(crate) max_tool_rounds: u32,
    pub(crate) failures: Arc<Mutex<FailureTracker>>,
    pub(crate) answer_after_tool_cap: bool,
}

impl Drop for CancelPrime {
    fn drop(&mut self) {
        cancel_prompt(&self.0);
    }
}

struct ActiveToolState<'a>(&'a super::plugin::RuntimeToolState);

impl Drop for ActiveToolState<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

#[cfg(test)]
mod tests;
