//! Fixed control machine for conversation turns.
//!
//! Triage selects a registered workflow. The same nodes run every workflow.
//! Plugins add workflows through [`crate::turns::TurnPlugin::workflows`].

mod driver;
mod machine;
mod saved_plan;
mod state;
mod triage;
mod verify;
mod workflow;

pub(crate) use super::execution::ToolRoundLimit;
#[cfg(test)]
pub(crate) use driver::catalog;
pub(crate) use driver::{TurnDriver, drivers_for};
pub(crate) use machine::{
    CODE_LANE_NO_SHELL, CODE_LANE_PROMPT, DecideAction, GateOutcome, decide, intersect_tools,
    step_prompt, synthesize_plan, with_step_user, with_workflow_prompt,
};
pub(crate) use machine::{FailureTracker, LoopLane};
pub(crate) use saved_plan::{mark_task, set_status};
pub(crate) use state::Budget;
pub(crate) use state::RunState;
/// Re-exported for plugins that build [`WorkflowSpec`] values.
#[allow(unused_imports)]
pub(crate) use state::TaskType;
pub(crate) use state::{MAX_STEP_RETRIES, PLAN_STEP_CAP, StepStatus};
#[cfg(test)]
pub(crate) use triage::is_chooser_prompt;
pub(crate) use triage::triage;
pub(crate) use triage::{
    CHOOSER_MIN_CONFIDENCE, ChooserPick, TRIAGE_MODEL, chooser_prompt, chooser_questions,
    chooser_state, parse_chooser_reply, pick_from_answers,
};
pub(crate) use verify::VerifierRegistry;
pub(crate) use verify::{CODE_ID, CONFIG_ID, Verifier, VerifyResult};
#[cfg(test)]
pub(crate) use workflow::CHAT_ID;
pub(crate) use workflow::{WorkflowRegistry, WorkflowSpec, registry_from_plugins};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_workflow_id_is_reserved() {
        assert_eq!(CHAT_ID, "chat");
    }
}
