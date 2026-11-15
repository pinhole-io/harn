//! Select a workflow and lane for one turn.

use std::sync::Arc;

use super::driver::TurnDriver;
use super::state::RunState;
use super::verify::UNCHECKED_ID;
use super::workflow::{CHAT_ID, WorkflowRegistry, WorkflowSpec};

use superglue::systemone::{Choice, Questions, SystemOneResponse, choice_if_confident};

/// Cheap model used only for the control-path chooser.
pub(crate) const TRIAGE_MODEL: &str = "typesafe:jev-latest";

/// Minimum System One confidence that keeps a lane or a workflow id.
pub(crate) const CHOOSER_MIN_CONFIDENCE: f64 = 0.5;

/// Maximum characters of user text sent to System One.
const CHOOSER_STATE_CHARS: usize = 2_000;

#[cfg(test)]
const LANE_ORDER: &[&str] = &[
    "answer",
    "read",
    "tool_loop",
    "code",
    "research",
    "plan_execute",
];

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
    pub(crate) lane: Option<String>,
}

/// Pick a workflow and lane. Unknown chooser output selects `chat`.
///
/// When `pick.lane` is set, it wins over the workflow lane.
pub(crate) fn triage(
    registry: &WorkflowRegistry,
    pick: Option<&ChooserPick>,
    allowed: &[&str],
    drivers: &[Arc<dyn TurnDriver>],
) -> TriageDecision {
    let chosen_id = pick.and_then(|pick| pick.workflow_id.as_deref());
    let workflow = select_workflow(registry, chosen_id).clone();
    let picked = pick.and_then(|pick| pick.lane.as_deref());
    let lane = picked
        .filter(|lane| allowed.is_empty() || allowed.contains(lane))
        .unwrap_or_else(|| workflow.resolve_lane());
    let lane = if allowed.is_empty() || allowed.contains(&lane) {
        lane.to_string()
    } else {
        "tool_loop".to_string()
    };
    let task_type = super::driver::task_for(drivers, &lane, workflow.task_type);
    let budget = super::driver::budget_for(drivers, &lane);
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
        budget,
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
///
/// The lane lines are the same text as the System One Choice options.
pub(crate) fn chooser_prompt(
    registry: &WorkflowRegistry,
    request: &str,
    lanes: &[(&str, &str)],
) -> String {
    let mut lane_names = String::new();
    for (index, (key, _)) in lanes.iter().enumerate() {
        if index > 0 {
            lane_names.push('|');
        }
        lane_names.push_str(key);
    }
    let mut lines = format!(
        "Select the control path for this user request.\nReply with JSON only: {{\"workflow_id\":\"...\",\"lane\":\"{lane_names}\"}}.\nUse workflow_id \"chat\" when unsure.\nLane guide:\n"
    );
    for (key, description) in lanes {
        lines.push_str("- ");
        lines.push_str(key);
        lines.push_str(": ");
        lines.push_str(description);
        lines.push('\n');
    }
    lines.push_str("\nWorkflows:\n");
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

/// Choice questions for the System One chooser.
///
/// `workflow` is omitted when the registry holds only `chat`.
pub(crate) fn chooser_questions(registry: &WorkflowRegistry, lanes: &[(&str, &str)]) -> Questions {
    let mut questions = Questions::new();
    let mut lane = Choice::new("Select the control lane for this user request.");
    for (key, description) in lanes {
        lane = lane.option(*key, *description);
    }
    let _ = questions.insert("lane", lane);
    if registry.list().iter().any(|spec| spec.id != CHAT_ID) {
        let mut workflow = Choice::new("Select the workflow id. Use chat when unsure.");
        for spec in registry.list() {
            let description = if spec.description.is_empty() {
                spec.id.as_str()
            } else {
                spec.description.as_str()
            };
            workflow = workflow.option(spec.id.clone(), description);
        }
        let _ = questions.insert("workflow", workflow);
    }
    questions
}

/// User text clipped for the System One state field.
pub(crate) fn chooser_state(request: &str) -> String {
    superglue::systemone::clip_state(request, CHOOSER_STATE_CHARS)
}

/// Map a System One reply onto a [`ChooserPick`].
///
/// A missing answer, a low confidence, an unknown lane, or an unknown workflow id becomes `None`.
pub(crate) fn pick_from_answers(
    response: &SystemOneResponse,
    registry: &WorkflowRegistry,
    min_confidence: f64,
    allowed: &[&str],
) -> ChooserPick {
    let lane = response
        .answer("lane")
        .and_then(|answer| choice_if_confident(answer, min_confidence))
        .and_then(parse_lane)
        .filter(|lane| allowed.is_empty() || allowed.iter().any(|id| id == lane));
    let workflow_id = response
        .answer("workflow")
        .and_then(|answer| choice_if_confident(answer, min_confidence))
        .filter(|id| registry.get(id).is_some())
        .map(str::to_string);
    ChooserPick { workflow_id, lane }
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

fn parse_lane(value: &str) -> Option<String> {
    let lane = match value.trim().to_ascii_lowercase().as_str() {
        "answer" => "answer",
        "read" => "read",
        "tool_loop" | "tool-loop" | "toolloop" => "tool_loop",
        "code" => "code",
        "research" => "research",
        "plan_execute" | "plan-execute" | "planexecute" => "plan_execute",
        _ => return None,
    };
    Some(lane.to_string())
}

/// Lane lines in the primary coding order. The text comes from the drivers.
#[cfg(test)]
pub(crate) fn all_lanes() -> Vec<(&'static str, &'static str)> {
    let drivers = super::driver::catalog();
    LANE_ORDER
        .iter()
        .filter_map(|id| {
            drivers
                .iter()
                .find(|driver| driver.id() == *id)
                .map(|driver| (driver.id(), driver.chooser_line()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turns::control::state::TaskType;
    use crate::turns::control::workflow::WorkflowSpec;

    fn triage_all(registry: &WorkflowRegistry, pick: Option<&ChooserPick>) -> TriageDecision {
        let drivers = super::super::driver::catalog();
        super::triage(registry, pick, &[], &drivers)
    }

    #[test]
    fn unknown_id_falls_back_to_chat() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("missing/thing".to_string()),
            lane: None,
        };
        let decision = triage_all(&registry, Some(&pick));
        assert_eq!(decision.state.workflow_id, CHAT_ID);
        assert_eq!(decision.state.lane, "tool_loop");
    }

    #[test]
    fn parse_chooser_accepts_workflow_and_lane() {
        let pick = parse_chooser_reply("{\"workflow_id\":\"demo/lookup\",\"lane\":\"tool_loop\"}");
        assert_eq!(pick.workflow_id.as_deref(), Some("demo/lookup"));
        assert_eq!(pick.lane, Some("tool_loop".to_string()));
        let empty = parse_chooser_reply("nope");
        assert_eq!(empty.workflow_id, None);
        assert_eq!(empty.lane, None);
    }

    #[test]
    fn jev_lane_override_applies() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: Some("tool_loop".to_string()),
        };
        let decision = triage_all(&registry, Some(&pick));
        assert_eq!(decision.state.lane, "tool_loop");
    }

    #[test]
    fn read_and_code_lanes_are_kept() {
        let registry = WorkflowRegistry::with_chat(4);
        let read = triage_all(
            &registry,
            Some(&ChooserPick {
                workflow_id: Some("chat".to_string()),
                lane: Some("read".to_string()),
            }),
        );
        assert_eq!(read.state.lane, "read");
        assert_eq!(read.state.task_type, TaskType::Lookup);
        assert_eq!(read.state.budget.steps_left, 8);
        assert_eq!(read.state.budget.tokens_left, 64_000);

        let code = triage_all(
            &registry,
            Some(&ChooserPick {
                workflow_id: Some("chat".to_string()),
                lane: Some("code".to_string()),
            }),
        );
        assert_eq!(code.state.lane, "code");
        assert_eq!(code.state.task_type, TaskType::Code);
        assert_eq!(code.state.budget.steps_left, 8);
        assert_eq!(code.state.budget.tokens_left, 128_000);

        let prompt = chooser_prompt(&registry, "fix the bug", &all_lanes());
        assert!(prompt.contains("answer|read|tool_loop|code|research|plan_execute"));
        assert!(prompt.contains(
            "Use this when the user asks to create, update, delete, list, or inspect a Harn skill."
        ));
        assert!(prompt.contains(
            "Do not use this for a concept, a lookup, a citation, a code change, or a multi-step plan."
        ));
        assert!(!prompt.contains("small task or a change in this workspace"));
        assert_eq!(
            parse_chooser_reply(r#"{"workflow_id":"chat","lane":"read"}"#).lane,
            Some("read".to_string())
        );
        assert_eq!(
            parse_chooser_reply(r#"{"workflow_id":"chat","lane":"code"}"#).lane,
            Some("code".to_string())
        );
    }

    #[test]
    fn jev_research_lane_is_kept() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = parse_chooser_reply(r#"{"workflow_id":"chat","lane":"research"}"#);
        assert_eq!(pick.lane, Some("research".to_string()));
        let decision = triage_all(&registry, Some(&pick));
        assert_eq!(decision.state.lane, "research");
        assert_eq!(decision.state.task_type, TaskType::Research);
        assert_eq!(decision.state.budget.steps_left, 4);
        assert_eq!(decision.state.budget.tokens_left, 64_000);
    }

    #[test]
    fn jev_answer_lane_is_kept() {
        let registry = WorkflowRegistry::with_chat(4);
        let pick = ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: Some("answer".to_string()),
        };
        let decision = triage_all(&registry, Some(&pick));
        assert_eq!(decision.state.lane, "answer");
    }

    #[test]
    fn plugin_workflow_can_be_selected() {
        let mut registry = WorkflowRegistry::with_chat(4);
        assert!(
            registry
                .register(WorkflowSpec {
                    id: "demo/lookup".to_string(),
                    description: "Look up files".to_string(),
                    lane: "tool_loop".to_string(),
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
        let decision = triage_all(&registry, Some(&pick));
        assert_eq!(decision.state.workflow_id, "demo/lookup");
        assert_eq!(decision.state.lane, "tool_loop");
        assert_eq!(decision.state.task_type, TaskType::Lookup);
    }

    fn choice_response(
        lane: &str,
        lane_confidence: f64,
        workflow: Option<(&str, f64)>,
    ) -> superglue::systemone::SystemOneResponse {
        use std::collections::BTreeMap;

        use superglue::systemone::{Answer, SystemOneResponse, SystemOneUsage};

        let mut answers = BTreeMap::new();
        answers.insert(
            "lane".to_string(),
            Answer::Choice {
                choice: lane.to_string(),
                probabilities: BTreeMap::new(),
                confidence: lane_confidence,
            },
        );
        if let Some((id, confidence)) = workflow {
            answers.insert(
                "workflow".to_string(),
                Answer::Choice {
                    choice: id.to_string(),
                    probabilities: BTreeMap::new(),
                    confidence,
                },
            );
        }
        SystemOneResponse {
            model: "jev-latest".to_string(),
            answers,
            usage: SystemOneUsage::default(),
        }
    }

    fn demo_registry() -> WorkflowRegistry {
        let mut registry = WorkflowRegistry::with_chat(4);
        registry
            .register(WorkflowSpec {
                id: "demo/lookup".to_string(),
                description: "Look up files".to_string(),
                lane: "tool_loop".to_string(),
                tools: vec!["read".to_string()],
                task_type: TaskType::Lookup,
                verifier_id: UNCHECKED_ID.to_string(),
                criteria: "found the file".to_string(),
                prompt: "Use read only.".to_string(),
                max_rounds: 2,
                outline: Vec::new(),
            })
            .expect("demo workflow");
        registry
    }

    #[test]
    fn chooser_questions_list_six_lanes_and_skip_chat_only_workflow() {
        use superglue::systemone::Question;

        let questions = chooser_questions(&WorkflowRegistry::with_chat(4), &all_lanes());
        let Some(Question::Choice { criteria, .. }) = questions.0.get("lane") else {
            panic!("lane question");
        };
        let keys: Vec<_> = criteria.keys().cloned().collect();
        assert_eq!(
            keys,
            vec![
                "answer",
                "code",
                "plan_execute",
                "read",
                "research",
                "tool_loop"
            ]
        );
        assert_eq!(
            criteria["answer"].as_str(),
            Some(
                "Chat and explanations. No workspace file tools. Use this for a concept that needs no files and no saved plan. Use this when the user asks to create, update, delete, list, or inspect a Harn skill."
            )
        );
        assert!(!questions.0.contains_key("workflow"));
    }

    #[test]
    fn read_is_not_the_citation_lane() {
        use superglue::systemone::Question;

        let registry = WorkflowRegistry::with_chat(4);
        let questions = chooser_questions(&registry, &all_lanes());
        let Some(Question::Choice { criteria, .. }) = questions.0.get("lane") else {
            panic!("lane question");
        };
        let read = criteria["read"].as_str().expect("read text");
        let research = criteria["research"].as_str().expect("research text");
        assert!(read.contains("does not ask to cite"));
        assert!(read.contains("read a file and report what it says"));
        assert!(!read.contains("cite a source"));
        assert!(research.contains("cite"));
        assert!(research.contains("file in this project"));
        let prompt = chooser_prompt(&registry, "cite the file", &all_lanes());
        assert!(prompt.contains(read));
        assert!(prompt.contains(research));
    }

    #[test]
    fn chooser_questions_add_workflow_when_the_registry_has_more_than_chat() {
        use superglue::systemone::Question;

        let questions = chooser_questions(&demo_registry(), &all_lanes());
        let Some(Question::Choice { criteria, .. }) = questions.0.get("workflow") else {
            panic!("workflow question");
        };
        assert!(criteria.contains_key("chat"));
        assert!(criteria.contains_key("demo/lookup"));
    }

    #[test]
    fn pick_from_answers_keeps_a_confident_lane_and_known_workflow() {
        let registry = demo_registry();
        let pick = pick_from_answers(
            &choice_response("read", 0.9, Some(("demo/lookup", 0.8))),
            &registry,
            CHOOSER_MIN_CONFIDENCE,
            &[],
        );
        assert_eq!(pick.lane, Some("read".to_string()));
        assert_eq!(pick.workflow_id.as_deref(), Some("demo/lookup"));
    }

    #[test]
    fn pick_from_answers_drops_low_confidence_unknown_lane_and_unknown_workflow() {
        let registry = demo_registry();
        let low = pick_from_answers(
            &choice_response("read", 0.49, None),
            &registry,
            CHOOSER_MIN_CONFIDENCE,
            &[],
        );
        assert_eq!(low.lane, None);
        assert_eq!(low.workflow_id, None);

        let unknown_lane = pick_from_answers(
            &choice_response("orbit", 1.0, Some(("chat", 1.0))),
            &registry,
            CHOOSER_MIN_CONFIDENCE,
            &[],
        );
        assert_eq!(unknown_lane.lane, None);
        assert_eq!(unknown_lane.workflow_id.as_deref(), Some("chat"));

        let unknown_workflow = pick_from_answers(
            &choice_response("code", 1.0, Some(("missing/thing", 1.0))),
            &registry,
            CHOOSER_MIN_CONFIDENCE,
            &[],
        );
        assert_eq!(unknown_workflow.lane, Some("code".to_string()));
        assert_eq!(unknown_workflow.workflow_id, None);
    }

    #[test]
    fn chooser_state_stops_at_two_thousand_characters() {
        let long = "a".repeat(3_000);
        let clipped = chooser_state(&long);
        assert_eq!(clipped.chars().count(), 2_001);
        assert!(clipped.starts_with(&"a".repeat(2_000)));
        assert!(clipped.ends_with('…'));
    }
}
