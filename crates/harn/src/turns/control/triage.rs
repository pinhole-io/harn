//! Select a workflow and lane for one turn.
//!
//! The chooser and the lane table live in `jig`. This module adapts
//! Harn drivers onto that table.

use std::sync::Arc;

use jig::control::{LaneSpec, triage as triage_lanes};

use super::driver::TurnDriver;
#[cfg(test)]
pub(crate) use jig::control::is_chooser_prompt;
#[cfg(test)]
pub(crate) use jig::control::{
    CHOOSER_MIN_CONFIDENCE, chooser_questions, chooser_state, pick_from_answers,
};
pub(crate) use jig::control::{
    ChooserPick, TRIAGE_MODEL, TriageDecision, chooser_prompt, parse_chooser_reply,
};

use super::workflow::WorkflowRegistry;

/// Pick a workflow and lane. Unknown chooser output selects `chat`.
pub(crate) fn triage(
    registry: &WorkflowRegistry,
    pick: Option<&ChooserPick>,
    allowed: &[&str],
    drivers: &[Arc<dyn TurnDriver>],
) -> TriageDecision {
    let lanes: Vec<LaneSpec> = drivers
        .iter()
        .map(|driver| LaneSpec {
            id: driver.id(),
            budget: driver.budget(),
            task: driver.task_override(),
        })
        .collect();
    triage_lanes(registry, pick, allowed, &lanes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANE_ORDER: &[&str] = &[
        "answer",
        "read",
        "tool_loop",
        "code",
        "research",
        "plan_execute",
    ];

    fn all_lanes() -> Vec<(&'static str, &'static str)> {
        let drivers = super::super::driver::catalog();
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

    use crate::turns::control::state::TaskType;
    use crate::turns::control::verify::UNCHECKED_ID;
    use crate::turns::control::workflow::{CHAT_ID, WorkflowSpec};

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
            .unwrap_or_else(|error| panic!("demo workflow: {error:?}"));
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
        let read = criteria["read"]
            .as_str()
            .unwrap_or_else(|| panic!("read text"));
        let research = criteria["research"]
            .as_str()
            .unwrap_or_else(|| panic!("research text"));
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
