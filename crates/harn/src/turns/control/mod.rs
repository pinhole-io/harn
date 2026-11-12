//! Fixed control machine for conversation turns.
//!
//! Triage selects a registered workflow. The same nodes run every workflow.
//! Plugins add workflows through [`crate::turns::TurnPlugin::workflows`].

mod code_graph;
mod machine;
mod plan_graph;
mod saved_plan;
mod state;
mod triage;
mod verify;
mod workflow;

pub(super) use super::execution::ToolRoundLimit;
pub(crate) use machine::FailureTracker;
#[cfg(test)]
pub(crate) use state::Lane;
pub(crate) use state::RunState;
/// Re-exported for plugins that build [`WorkflowSpec`] values.
#[allow(unused_imports)]
pub(crate) use state::TaskType;
#[cfg(test)]
pub(crate) use triage::is_chooser_prompt;
#[cfg(test)]
pub(crate) use triage::triage;
pub(crate) use triage::{
    CHOOSER_MIN_CONFIDENCE, ChooserPick, TRIAGE_MODEL, chooser_prompt, chooser_questions,
    chooser_state, parse_chooser_reply, pick_from_answers,
};
pub(crate) use verify::VerifierRegistry;
#[cfg(test)]
pub(crate) use workflow::CHAT_ID;
/// Re-exported for plugins that build [`WorkflowSpec`] values.
#[allow(unused_imports)]
pub(crate) use workflow::LanePolicy;
pub(crate) use workflow::{WorkflowRegistry, WorkflowSpec, registry_from_plugins};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_workflow_id_is_reserved() {
        assert_eq!(CHAT_ID, "chat");
    }
}
