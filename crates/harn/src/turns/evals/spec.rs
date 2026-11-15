//! Spec-driven bench. One spec file, then read, plan, code, and research.
//!
//! The script chooses the lane. A pass is one case. The bench score is the
//! number of passing cases.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{EvalModel, Script, finish_prompt, has, offered, scratch};
use crate::config::CoordinationMode;

const SPEC_FILE: &str = "SPEC.md";
pub(super) const ACCEPT_SUM: &str = "add returns the sum of two integers.";
pub(super) const ACCEPT_SIGN: &str = "a negative addend is allowed.";
pub(super) const ACCEPT_TEST: &str = "the unit test covers both cases.";
pub(super) const SPEC_TEXT: &str = "\
# Add\n\
\n\
Acceptance:\n\
- add returns the sum of two integers.\n\
- a negative addend is allowed.\n\
- the unit test covers both cases.\n\
";
const SPEC_DRAFT: &str = r#"{"steps":[
{"id":"1","intent":"add returns the sum of two integers.","tools":["read"],"expected":"the function exists","risk":"read"},
{"id":"2","intent":"a negative addend is allowed.","tools":["read"],"expected":"the sign is kept","risk":"read"},
{"id":"3","intent":"the unit test covers both cases.","tools":["read"],"expected":"both tests pass","risk":"read"}
]}"#;
const SHORT_DRAFT: &str = r#"{"steps":[
{"id":"1","intent":"add returns the sum of two integers.","tools":["read"],"expected":"the function exists","risk":"read"},
{"id":"2","intent":"a negative addend is allowed.","tools":["read"],"expected":"the sign is kept","risk":"read"}
]}"#;
const CODE_REPLY: &str = "Implemented add from SPEC.md.";

fn with_spec() -> super::Scratch {
    let scratch = scratch();
    match std::fs::write(scratch.0.join(SPEC_FILE), SPEC_TEXT) {
        Ok(()) => scratch,
        Err(error) => panic!("spec file: {error}"),
    }
}

#[tokio::test]
async fn spec_read_returns_the_acceptance_line() {
    let scratch = with_spec();
    let model = EvalModel::new("read", Script::ReadFile(SPEC_FILE));
    let text = finish_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        &scratch.0,
        "Read SPEC.md and report the acceptance checks.",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some("read".to_string()));
    assert!(has(&names, "read"));
    assert!(!has(&names, "write"));
    assert!(text.contains(ACCEPT_SUM));
}

#[tokio::test]
async fn spec_plan_keeps_each_acceptance_check() {
    let scratch = with_spec();
    let model = EvalModel::new(
        "plan_execute",
        Script::Draft {
            body: SPEC_DRAFT,
            step: "checked the spec",
        },
    );
    let text = finish_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        &scratch.0,
        "Plan the work in SPEC.md.",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("plan_execute".to_string()));
    assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    assert!(text.contains("Plan summary:"));
    assert!(text.contains(ACCEPT_SUM));
    assert!(text.contains(ACCEPT_SIGN));
    assert!(text.contains(ACCEPT_TEST));
}

#[tokio::test]
async fn spec_plan_with_two_steps_still_runs() {
    let scratch = with_spec();
    let model = EvalModel::new(
        "plan_execute",
        Script::Draft {
            body: SHORT_DRAFT,
            step: "checked the spec",
        },
    );
    let text = finish_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        &scratch.0,
        "Plan a short change from SPEC.md.",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("plan_execute".to_string()));
    assert!(text.contains("Plan summary:"));
    assert!(text.contains(ACCEPT_SUM));
    assert!(text.contains(ACCEPT_SIGN));
}

#[tokio::test]
async fn spec_code_runs_once() {
    let scratch = with_spec();
    let model = EvalModel::new("code", Script::Reply(CODE_REPLY));
    let text = finish_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        &scratch.0,
        "Implement SPEC.md.",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("code".to_string()));
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(text.contains(CODE_REPLY));
}

#[tokio::test]
async fn spec_research_cites_the_spec_and_cannot_write() {
    let scratch = with_spec();
    let model = EvalModel::new("research", Script::Cite(SPEC_FILE));
    let text = finish_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        &scratch.0,
        "Cite the acceptance checks in SPEC.md.",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some("research".to_string()));
    assert!(!has(&names, "write"));
    assert!(text.contains("Source: SPEC.md"));
    assert!(text.contains(ACCEPT_SUM));
}
