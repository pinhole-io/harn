use super::*;
use crate::turns::control::state::TaskType;

#[test]
fn draft_prompt_names_the_read_tool_and_acceptance_checks() {
    let text = draft_prompt("", "Plan the work in SPEC.md.");
    assert!(text.contains("read tool"));
    assert!(text.contains("stop calling tools"));
    assert!(text.contains("as many as the work needs"));
    assert!(text.contains("not a script for the steps"));
    assert!(!text.contains("3 to 8"));
    assert!(text.contains("Plan the work in SPEC.md."));
}

#[test]
fn parse_plan_accepts_any_useful_length() {
    let one = r#"{"steps":[{"id":"1","intent":"read the spec","tools":["read"],"expected":"seen","risk":"read"}]}"#;
    assert_eq!(
        parse_plan(one).unwrap_or_else(|| panic!("one step")).len(),
        1
    );
    let mut steps = Vec::new();
    for id in 1..=9 {
        steps.push(format!(
            r#"{{"id":"{id}","intent":"step {id}","tools":["read"],"expected":"done","risk":"read"}}"#
        ));
    }
    let nine = format!(r#"{{"steps":[{}]}}"#, steps.join(","));
    assert_eq!(
        parse_plan(&nine)
            .unwrap_or_else(|| panic!("nine steps"))
            .len(),
        9
    );
    assert!(parse_plan(r#"{"steps":[]}"#).is_none());
}

#[test]
fn parse_plan_keeps_a_short_plan_and_its_risk() {
    let one = parse_plan(r#"{"steps":[{"intent":"a","risk":"read"}]}"#)
        .unwrap_or_else(|| panic!("one step"));
    assert_eq!(one.len(), 1);
    let plan = parse_plan(
        r#"{"steps":[
            {"id":"1","intent":"a","tools":["read"],"expected":"x","risk":"read"},
            {"id":"2","intent":"b","tools":["read"],"expected":"y","risk":"read"},
            {"id":"3","intent":"c","tools":["write"],"expected":"z","risk":"write"}
            ]}"#,
    )
    .unwrap_or_else(|| panic!("plan"));
    assert_eq!(plan.len(), 3);
    assert_eq!(plan[2].risk, Risk::Write);
}

#[test]
fn failure_tracker_detects_repeat() {
    let mut tracker = FailureTracker::default();
    assert!(!tracker.note("shell", "boom", r#"{"command":"ls"}"#));
    assert!(tracker.note("shell", "boom", r#"{"command":"ls"}"#));
    assert!(tracker.stuck);
}

#[test]
fn failure_tracker_allows_different_arguments() {
    let mut tracker = FailureTracker::default();
    assert!(!tracker.note(
        "apply_patch",
        "patch hunk 1 in a.rs did not match",
        r#"{"patch":"one"}"#
    ));
    assert!(!tracker.note(
        "apply_patch",
        "patch hunk 1 in a.rs did not match",
        r#"{"patch":"two"}"#
    ));
    assert!(!tracker.stuck);
}

#[test]
fn decide_continues_when_unchecked() {
    let mut state = RunState {
        workflow_id: "chat".to_string(),
        lane: "plan_execute".to_string(),
        task_type: TaskType::Chat,
        success_criteria: "x".to_string(),
        verifier_id: "unchecked".to_string(),
        plan: Vec::new(),
        step_idx: 0,
        retries: 0,
        failure_signatures: Vec::new(),
        budget: crate::turns::control::state::Budget::code(),
        pending_approval: None,
        notes: String::new(),
        verified: false,
        verify_evidence: String::new(),
        saved_plan_id: None,
        saved_task_refs: Vec::new(),
        saved_plan_error: String::new(),
    };
    let verify = VerifyResult {
        ok: true,
        evidence: "unchecked".to_string(),
        confidence: 0.0,
    };
    assert!(matches!(
        decide(&mut state, &verify, false),
        DecideAction::Continue
    ));
}

#[test]
fn decide_escalates_after_a_retry_and_a_replan() {
    let mut state = RunState {
        workflow_id: "chat".to_string(),
        lane: "plan_execute".to_string(),
        task_type: TaskType::Chat,
        success_criteria: "x".to_string(),
        verifier_id: "tests".to_string(),
        plan: Vec::new(),
        step_idx: 0,
        retries: 0,
        failure_signatures: Vec::new(),
        budget: crate::turns::control::state::Budget::code(),
        pending_approval: None,
        notes: String::new(),
        verified: false,
        verify_evidence: String::new(),
        saved_plan_id: None,
        saved_task_refs: Vec::new(),
        saved_plan_error: String::new(),
    };
    let verify = VerifyResult {
        ok: false,
        evidence: "still wrong".to_string(),
        confidence: 1.0,
    };
    assert!(matches!(
        decide(&mut state, &verify, false),
        DecideAction::Retry
    ));
    assert!(matches!(
        decide(&mut state, &verify, false),
        DecideAction::Replan
    ));
    assert!(matches!(
        decide(&mut state, &verify, false),
        DecideAction::Escalate(_)
    ));
}

#[test]
fn a_read_label_does_not_hide_a_shell_step() {
    let step = Step {
        id: "1".to_string(),
        intent: "run".to_string(),
        tools: vec!["shell".to_string()],
        expected: String::new(),
        risk: Risk::Read,
        status: crate::turns::control::state::StepStatus::Pending,
        result: String::new(),
    };
    assert_eq!(effective_risk(&step), Risk::Destructive);
}

#[test]
fn unfinished_plan_is_kept_for_the_next_turn() {
    let mut next = RunState {
        workflow_id: "chat".to_string(),
        lane: "plan_execute".to_string(),
        task_type: TaskType::Chat,
        success_criteria: "new".to_string(),
        verifier_id: "unchecked".to_string(),
        plan: Vec::new(),
        step_idx: 0,
        retries: 4,
        failure_signatures: Vec::new(),
        budget: crate::turns::control::state::Budget::code(),
        pending_approval: None,
        notes: String::new(),
        verified: false,
        verify_evidence: String::new(),
        saved_plan_id: None,
        saved_task_refs: Vec::new(),
        saved_plan_error: String::new(),
    };
    let previous = RunState {
        plan: vec![Step {
            id: "2".to_string(),
            intent: "Write notes/step-2.txt with the text two.".to_string(),
            tools: vec!["write".to_string()],
            expected: "the file exists".to_string(),
            risk: Risk::Write,
            status: StepStatus::Pending,
            result: String::new(),
        }],
        step_idx: 0,
        saved_plan_id: Some("plan-1".to_string()),
        notes: "step 1 is done".to_string(),
        success_criteria: "both files exist".to_string(),
        budget: crate::turns::control::state::Budget {
            steps_left: 0,
            tokens_left: 1,
        },
        ..next.clone()
    };
    keep_unfinished_plan(previous, &mut next);
    assert_eq!(next.plan.len(), 1);
    assert_eq!(next.step_idx, 0);
    assert_eq!(next.budget.steps_left, 1);
    assert_eq!(next.saved_plan_id.as_deref(), Some("plan-1"));
    assert_eq!(next.notes, "step 1 is done");
}

#[test]
fn answer_lane_names_mcp_tools() {
    let note = answer_lane_note(
        true,
        true,
        false,
        false,
        false,
        &["mancer_services".to_string()],
    );
    assert!(note.contains("`plan`"));
    assert!(note.contains("`skill`"));
    assert!(note.contains("`mancer_services`"));
    assert!(!note.contains("The tools are `plan` and `skill`."));
    let plain = answer_lane_note(true, true, false, false, false, &[]);
    assert!(plain.contains("The tools are `plan` and `skill`."));
    let spawn = answer_lane_note(true, true, true, true, true, &[]);
    assert!(spawn.contains("`agents`"));
    assert!(spawn.contains("`dispatch`"));
    assert!(spawn.contains("`schedules`"));
    assert!(!spawn.contains("The tools are `plan` and `skill`."));
}

struct NamedTool(&'static str);

#[async_trait::async_trait]
impl superglue::tools::Tool for NamedTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.0, serde_json::json!({}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::Value::Null)
    }
}

#[tokio::test]
async fn answer_registry_keeps_mcp_tools() {
    let source = superglue::tools::ToolRegistry::new();
    for name in [
        "plan",
        "skill",
        "agents",
        "dispatch",
        "schedules",
        "shell",
        "mancer_services",
        "mcp__other__ping",
    ] {
        source
            .register(std::sync::Arc::new(NamedTool(name)))
            .await
            .unwrap_or_else(|error| panic!("register: {error:?}"));
    }
    let (kept, mcp) = answer_registry(&source).await;
    let mut names = kept
        .list_specs()
        .await
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        vec![
            "agents".to_string(),
            "dispatch".to_string(),
            "mancer_services".to_string(),
            "mcp__other__ping".to_string(),
            "plan".to_string(),
            "schedules".to_string(),
            "skill".to_string(),
        ]
    );
    assert_eq!(
        mcp,
        vec![
            "mancer_services".to_string(),
            "mcp__other__ping".to_string(),
        ]
    );
    assert!(!answer_keeps("shell"));
    assert!(!answer_keeps("mcp"));
    assert!(!answer_keeps("mancer"));
}
