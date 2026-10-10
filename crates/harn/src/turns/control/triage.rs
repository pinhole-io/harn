//! Select a workflow and lane for one turn.

use super::state::{Lane, Risk, RunState};
use super::verify::UNCHECKED_ID;
#[cfg(test)]
use super::workflow::CHAT_ID;
use super::workflow::{WorkflowRegistry, WorkflowSpec, is_workspace_lookup};

/// Cheap model used only for the control-path chooser.
pub(crate) const TRIAGE_MODEL: &str = "typesafe:jev-latest";

/// Result of triage before Act.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TriageDecision {
    pub(crate) state: RunState,
    pub(crate) workflow: WorkflowSpec,
}

/// Structured pick from the Jev chooser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChooserPick {
    pub(crate) workflow_id: Option<String>,
    pub(crate) lane: Option<Lane>,
}

/// Pick a workflow and lane. Unknown chooser output selects `chat`.
///
/// When `pick.lane` is set, it wins over the workflow Auto rules, except a
/// workspace lookup cannot stay on Answer.
pub(crate) fn triage(
    registry: &WorkflowRegistry,
    request: &str,
    pick: Option<&ChooserPick>,
) -> TriageDecision {
    let chosen_id = pick.and_then(|pick| pick.workflow_id.as_deref());
    let workflow = select_workflow(registry, chosen_id).clone();
    let mut lane = pick
        .and_then(|pick| pick.lane)
        .unwrap_or_else(|| workflow.resolve_lane(request));
    if matches!(lane, Lane::Answer) && is_workspace_lookup(request) {
        lane = Lane::ToolLoop;
    }
    let risk = estimate_risk(request, lane);
    let verifier_id = if workflow.verifier_id.is_empty() {
        UNCHECKED_ID.to_string()
    } else {
        workflow.verifier_id.clone()
    };
    let state = RunState {
        workflow_id: workflow.id.clone(),
        lane,
        risk,
        task_type: workflow.task_type,
        success_criteria: workflow.criteria.clone(),
        verifier_id,
        plan: Vec::new(),
        step_idx: 0,
        retries: 0,
        failure_signatures: Vec::new(),
        budget: super::state::Budget::for_lane(lane),
        pending_approval: None,
        notes: String::new(),
        verified: false,
        verify_evidence: String::new(),
    };
    TriageDecision { state, workflow }
}

fn select_workflow<'a>(
    registry: &'a WorkflowRegistry,
    chosen_id: Option<&str>,
) -> &'a WorkflowSpec {
    chosen_id
        .and_then(|id| registry.get(id))
        .unwrap_or_else(|| registry.chat())
}

fn estimate_risk(request: &str, lane: Lane) -> Risk {
    let lower = request.to_ascii_lowercase();
    if lower.contains("rm -rf")
        || lower.contains("delete all")
        || lower.contains("drop table")
        || lower.contains("destroy")
        || lower.contains("force push")
    {
        return Risk::Destructive;
    }
    if matches!(lane, Lane::Answer) {
        return Risk::Read;
    }
    if lower.contains("write ")
        || lower.contains("edit ")
        || lower.contains("create ")
        || lower.contains("delete ")
        || lower.contains("update ")
        || lower.contains("migrate")
        || lower.contains("deploy")
        || lower.contains("install")
    {
        return Risk::Write;
    }
    Risk::Read
}

/// Prompt for the Jev control-path chooser.
pub(crate) fn chooser_prompt(registry: &WorkflowRegistry, request: &str) -> String {
    let mut lines = String::from(
        "Select the control path for this user request.\n\
Reply with JSON only: {\"workflow_id\":\"...\",\"lane\":\"answer|tool_loop|plan_execute\"}.\n\
Use workflow_id \"chat\" when unsure.\n\
Lane guide:\n\
- answer: chat, explanations, opinions. No tools.\n\
- tool_loop: lookups, small tasks, workspace or file inspection.\n\
- plan_execute: multi-step, stateful, or risky side-effecting work.\n\
Prefer tool_loop for questions about this project, repo, codebase, or workspace.\n\
Prefer answer for pure concepts with no need to inspect files.\n\nWorkflows:\n",
    );
    for workflow in registry.list() {
        lines.push_str("- ");
        lines.push_str(&workflow.id);
        lines.push_str(": ");
        lines.push_str(&workflow.description);
        lines.push('\n');
    }
    lines.push_str("\nUser request:\n");
    lines.push_str(request);
    lines
}

/// True when a completion request is the control-path chooser.
#[cfg(test)]
pub(crate) fn is_chooser_prompt(text: &str) -> bool {
    text.contains("Select the control path for this user request.")
}

/// Parse a chooser model reply into a workflow id and optional lane.
pub(crate) fn parse_chooser_reply(text: &str) -> ChooserPick {
    let Some(value) = extract_json_object(text) else {
        return ChooserPick {
            workflow_id: None,
            lane: None,
        };
    };
    let workflow_id = value
        .get("workflow_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let lane = value
        .get("lane")
        .and_then(|v| v.as_str())
        .and_then(parse_lane);
    ChooserPick { workflow_id, lane }
}

fn extract_json_object(text: &str) -> Option<serde_json::Value> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return Some(value);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str(&trimmed[start..=end]).ok()
}

fn parse_lane(value: &str) -> Option<Lane> {
    match value.trim().to_ascii_lowercase().as_str() {
        "answer" => Some(Lane::Answer),
        "tool_loop" | "tool-loop" | "toolloop" => Some(Lane::ToolLoop),
        "plan_execute" | "plan-execute" | "planexecute" => Some(Lane::PlanExecute),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turns::control::state::TaskType;
    use crate::turns::control::workflow::{LanePolicy, WorkflowSpec};

    #[test]
    fn unknown_id_falls_back_to_chat() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("missing/thing".to_string()),
            lane: None,
        };
        let decision = triage(&registry, "what is rust", Some(&pick));
        assert_eq!(decision.state.workflow_id, CHAT_ID);
        assert_eq!(decision.state.lane, Lane::Answer);
    }

    #[test]
    fn parse_chooser_accepts_workflow_and_lane() {
        let pick = parse_chooser_reply("{\"workflow_id\":\"demo/lookup\",\"lane\":\"tool_loop\"}");
        assert_eq!(pick.workflow_id.as_deref(), Some("demo/lookup"));
        assert_eq!(pick.lane, Some(Lane::ToolLoop));
        let empty = parse_chooser_reply("nope");
        assert_eq!(empty.workflow_id, None);
        assert_eq!(empty.lane, None);
    }

    #[test]
    fn jev_lane_override_applies() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: Some(Lane::ToolLoop),
        };
        let decision = triage(&registry, "what is a mutex", Some(&pick));
        assert_eq!(decision.state.lane, Lane::ToolLoop);
    }

    #[test]
    fn workspace_lookup_cannot_stay_on_answer() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: Some(Lane::Answer),
        };
        let decision = triage(&registry, "what is this project", Some(&pick));
        assert_eq!(decision.state.lane, Lane::ToolLoop);
    }

    #[test]
    fn plugin_workflow_can_be_selected() {
        let mut registry = WorkflowRegistry::with_chat(4);
        assert!(
            registry
                .register(WorkflowSpec {
                    id: "demo/lookup".to_string(),
                    description: "Look up files".to_string(),
                    lane: LanePolicy::Fixed(Lane::ToolLoop),
                    tools: vec!["read".to_string()],
                    task_type: TaskType::Lookup,
                    verifier_id: UNCHECKED_ID.to_string(),
                    criteria: "found the file".to_string(),
                    prompt: "Use read only.".to_string(),
                    max_rounds: 2,
                    outline: Vec::new(),
                })
                .is_ok()
        );
        let pick = ChooserPick {
            workflow_id: Some("demo/lookup".to_string()),
            lane: None,
        };
        let decision = triage(&registry, "find the file", Some(&pick));
        assert_eq!(decision.state.workflow_id, "demo/lookup");
        assert_eq!(decision.state.lane, Lane::ToolLoop);
        assert_eq!(decision.state.task_type, TaskType::Lookup);
    }
}
