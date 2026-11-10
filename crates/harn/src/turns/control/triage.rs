//! Select a workflow and lane for one turn.

use super::state::{Lane, RunState, TaskType};
use super::verify::UNCHECKED_ID;
#[cfg(test)]
use super::workflow::CHAT_ID;
use super::workflow::{WorkflowRegistry, WorkflowSpec};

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
/// When `pick.lane` is set, it wins over the workflow lane.
pub(crate) fn triage(registry: &WorkflowRegistry, pick: Option<&ChooserPick>) -> TriageDecision {
    let chosen_id = pick.and_then(|pick| pick.workflow_id.as_deref());
    let workflow = select_workflow(registry, chosen_id).clone();
    let lane = pick
        .and_then(|pick| pick.lane)
        .unwrap_or_else(|| workflow.resolve_lane());
    let task_type = match lane {
        Lane::Read => TaskType::Lookup,
        Lane::Code => TaskType::Code,
        Lane::Research => TaskType::Research,
        Lane::Answer | Lane::ToolLoop | Lane::PlanExecute => workflow.task_type,
    };
    let verifier_id = if workflow.verifier_id.is_empty() {
        UNCHECKED_ID.to_string()
    } else {
        workflow.verifier_id.clone()
    };
    let state = RunState {
        workflow_id: workflow.id.clone(),
        lane,
        task_type,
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
        saved_plan_id: None,
        saved_task_refs: Vec::new(),
        saved_plan_error: String::new(),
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

/// Prompt for the Jev control-path chooser.
pub(crate) fn chooser_prompt(registry: &WorkflowRegistry, request: &str) -> String {
    let mut lines = String::from(
        "Select the control path for this user request.\n\
Reply with JSON only: {\"workflow_id\":\"...\",\"lane\":\"answer|read|tool_loop|code|research|plan_execute\"}.\n\
Use workflow_id \"chat\" when unsure.\n\
Lane guide:\n\
- answer: chat and explanations. The plan tool can save a plan. The skill tool can manage Harn skills. No workspace file tools.\n\
- read: questions about this project, repo, codebase, or workspace. Read-only tools.\n\
- tool_loop: small tasks that may change files or run a short command, and saved plans.\n\
- code: implement or fix code. Tests must pass before the work is done.\n\
- research: investigation that must not change the workspace. Read files or the public web. Cite sources. The plan tool may record the findings.\n\
- plan_execute: multi-step work that must run in this turn. Drafted steps are saved with the plan tool.\n\
Use answer for a concept that needs no files and no saved plan.\n\
Use answer when the user asks to create, update, delete, list, or inspect a Harn skill.\n\
Use read for a question about this project, a file, or where a type is defined. Do not edit.\n\
Use code when the user asks to change, fix, or implement code, or to make a test pass.\n\
Use research when the user asks to investigate, compare, or cite a source. Do not edit.\n\
Use research for a public-web question that needs search or browser tools.\n\
Use plan_execute when the user asks for a plan, or for several steps carried out in this turn.\n\
Use tool_loop to show, save, or revise one saved plan.\n\
Do not use tool_loop for a concept, a lookup, a citation, a code change, or a multi-step plan.\n\nWorkflows:\n",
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
        "read" => Some(Lane::Read),
        "tool_loop" | "tool-loop" | "toolloop" => Some(Lane::ToolLoop),
        "code" => Some(Lane::Code),
        "research" => Some(Lane::Research),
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
        let decision = triage(&registry, Some(&pick));
        assert_eq!(decision.state.workflow_id, CHAT_ID);
        assert_eq!(decision.state.lane, Lane::ToolLoop);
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
        let decision = triage(&registry, Some(&pick));
        assert_eq!(decision.state.lane, Lane::ToolLoop);
    }

    #[test]
    fn read_and_code_lanes_are_kept() {
        let registry = WorkflowRegistry::with_chat(4);
        let read = triage(
            &registry,
            Some(&ChooserPick {
                workflow_id: Some("chat".to_string()),
                lane: Some(Lane::Read),
            }),
        );
        assert_eq!(read.state.lane, Lane::Read);
        assert_eq!(read.state.task_type, TaskType::Lookup);
        assert_eq!(read.state.budget.steps_left, 8);
        assert_eq!(read.state.budget.tokens_left, 64_000);

        let code = triage(
            &registry,
            Some(&ChooserPick {
                workflow_id: Some("chat".to_string()),
                lane: Some(Lane::Code),
            }),
        );
        assert_eq!(code.state.lane, Lane::Code);
        assert_eq!(code.state.task_type, TaskType::Code);
        assert_eq!(code.state.budget.steps_left, 8);
        assert_eq!(code.state.budget.tokens_left, 128_000);

        let prompt = chooser_prompt(&registry, "fix the bug");
        assert!(prompt.contains("answer|read|tool_loop|code|research|plan_execute"));
        assert!(prompt.contains("skill tool can manage Harn skills"));
        assert!(prompt.contains("Use answer when the user asks to create, update, delete, list, or inspect a Harn skill."));
        assert!(prompt.contains("Do not use tool_loop for a concept, a lookup, a citation, a code change, or a multi-step plan."));
        assert!(!prompt.contains("small task or a change in this workspace"));
        assert_eq!(
            parse_chooser_reply(r#"{"workflow_id":"chat","lane":"read"}"#).lane,
            Some(Lane::Read)
        );
        assert_eq!(
            parse_chooser_reply(r#"{"workflow_id":"chat","lane":"code"}"#).lane,
            Some(Lane::Code)
        );
    }

    #[test]
    fn jev_research_lane_is_kept() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = parse_chooser_reply(r#"{"workflow_id":"chat","lane":"research"}"#);
        assert_eq!(pick.lane, Some(Lane::Research));
        let decision = triage(&registry, Some(&pick));
        assert_eq!(decision.state.lane, Lane::Research);
        assert_eq!(decision.state.task_type, TaskType::Research);
        assert_eq!(decision.state.budget.steps_left, 4);
        assert_eq!(decision.state.budget.tokens_left, 64_000);
    }

    #[test]
    fn jev_answer_lane_is_kept() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: Some(Lane::Answer),
        };
        let decision = triage(&registry, Some(&pick));
        assert_eq!(decision.state.lane, Lane::Answer);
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
        let decision = triage(&registry, Some(&pick));
        assert_eq!(decision.state.workflow_id, "demo/lookup");
        assert_eq!(decision.state.lane, Lane::ToolLoop);
        assert_eq!(decision.state.task_type, TaskType::Lookup);
    }
}
