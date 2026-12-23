//! Plan steps taken from a successful `plan` tool result.
//!
//! The ACP server and the embedded session both use this list.

use harn_protocol::v1::ToolPhase;
use serde_json::Value;

/// A plan document plus its task list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDraw {
    /// Plan title. Empty when the result had none.
    pub title: String,
    /// Markdown document. Empty when the result had none.
    pub body: String,
    /// Task list. Empty clears the plan.
    pub steps: Vec<PlanStep>,
}

/// One step in a plan the client can draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanStep {
    /// Task text.
    pub content: String,
    /// `high`, `medium`, or `low`.
    pub priority: String,
    /// `pending`, `in_progress`, or `completed`.
    pub status: String,
}

const MAX_PLAN_BODY: usize = 24_000;

/// The plan to draw from a `plan` tool result.
///
/// `None` means this call did not replace the plan.
pub(crate) fn plan_draw(
    name: &str,
    arguments: &str,
    result: &str,
    ok: bool,
    phase: i32,
) -> Option<PlanDraw> {
    let steps = plan_steps(name, arguments, result, ok, phase)?;
    let body = parse_json(result);
    let title = text_value(body.get("title"))
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    let document = text_value(body.get("document"))
        .unwrap_or_default()
        .chars()
        .take(MAX_PLAN_BODY)
        .collect();
    Some(PlanDraw {
        title,
        body: document,
        steps,
    })
}

fn text_value(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Steps from a `plan` tool result.
///
/// `None` means this call did not replace the plan. `Some` empty clears it.
pub(crate) fn plan_steps(
    name: &str,
    arguments: &str,
    result: &str,
    ok: bool,
    phase: i32,
) -> Option<Vec<PlanStep>> {
    if name != "plan" || !ok || phase != ToolPhase::Result as i32 {
        return None;
    }
    let args = parse_json(arguments);
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if action == "delete" {
        return Some(Vec::new());
    }
    if !action.is_empty() && !matches!(action, "commit" | "update" | "update_task") {
        return None;
    }
    let body = parse_json(result);
    nonempty(body.get("tasks"))
        .or_else(|| nonempty(args.get("tasks")))
        .or_else(|| nonempty(args.get("entries")))
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn nonempty(value: Option<&Value>) -> Option<Vec<PlanStep>> {
    let array = value?.as_array()?;
    let steps = array.iter().filter_map(step_from).collect::<Vec<_>>();
    if steps.is_empty() { None } else { Some(steps) }
}

fn step_from(entry: &Value) -> Option<PlanStep> {
    let content = text_field(entry, "title").or_else(|| text_field(entry, "content"))?;
    Some(PlanStep {
        content,
        priority: priority_name(entry.get("priority").and_then(Value::as_str)),
        status: status_name(entry.get("status").and_then(Value::as_str)),
    })
}

fn text_field(entry: &Value, key: &str) -> Option<String> {
    let text = entry.get(key)?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn priority_name(value: Option<&str>) -> String {
    match value {
        Some("high") => "high".to_string(),
        Some("low") => "low".to_string(),
        _ => "medium".to_string(),
    }
}

fn status_name(value: Option<&str>) -> String {
    match value {
        Some("in_progress") => "in_progress".to_string(),
        Some("completed") => "completed".to_string(),
        _ => "pending".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{plan_draw, plan_steps};
    use harn_protocol::v1::ToolPhase;

    fn result_phase() -> i32 {
        ToolPhase::Result as i32
    }

    #[test]
    fn a_commit_with_tasks_becomes_entries() {
        let steps = plan_steps(
            "plan",
            r#"{"action":"commit","tasks":[{"title":"Add the model","status":"pending"},{"title":"Write the test","status":"in_progress","priority":"high"}]}"#,
            r#"{"message":"plan committed to registry"}"#,
            true,
            result_phase(),
        )
        .unwrap_or_else(|| panic!("steps"));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].content, "Add the model");
        assert_eq!(steps[0].priority, "medium");
        assert_eq!(steps[0].status, "pending");
        assert_eq!(steps[1].content, "Write the test");
        assert_eq!(steps[1].priority, "high");
        assert_eq!(steps[1].status, "in_progress");
    }

    #[test]
    fn an_entries_payload_still_works() {
        let steps = plan_steps(
            "plan",
            r#"{"entries":[{"content":"Ship it","priority":"low","status":"completed"}]}"#,
            "",
            true,
            result_phase(),
        )
        .unwrap_or_else(|| panic!("steps"));
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].content, "Ship it");
        assert_eq!(steps[0].priority, "low");
        assert_eq!(steps[0].status, "completed");
    }

    #[test]
    fn a_commit_result_keeps_the_document() {
        let draw = plan_draw(
            "plan",
            r#"{"detail":"[REDACTED]"}"#,
            r##"{"title":"Add the route","document":"# Add the route\n\n## Overview\n\nShip it.\n","tasks":[{"title":"Add the route","status":"pending"}]}"##,
            true,
            result_phase(),
        )
        .unwrap_or_else(|| panic!("plan"));
        assert_eq!(draw.title, "Add the route");
        assert!(draw.body.contains("## Overview"));
        assert_eq!(draw.steps[0].content, "Add the route");
    }

    #[test]
    fn a_redacted_argument_list_uses_the_result_tasks() {
        let steps = plan_steps(
            "plan",
            r#"{"detail":"[REDACTED]"}"#,
            r#"{"plan_id":"AWKXJ7BC","tasks":[{"title":"Add the route","status":"pending"}],"message":"plan committed to registry"}"#,
            true,
            result_phase(),
        )
        .unwrap_or_else(|| panic!("steps"));
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].content, "Add the route");
        assert_eq!(steps[0].status, "pending");
    }

    #[test]
    fn a_result_task_list_wins_over_the_arguments() {
        let steps = plan_steps(
            "plan",
            r#"{"action":"update_task","tasks":[{"title":"Old"}]}"#,
            r#"{"tasks":[{"title":"Kept","status":"completed"},{"title":"Next","status":"skipped"}]}"#,
            true,
            result_phase(),
        )
        .unwrap_or_else(|| panic!("steps"));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].content, "Kept");
        assert_eq!(steps[0].status, "completed");
        assert_eq!(steps[1].status, "pending");
    }

    #[test]
    fn get_and_list_do_not_emit_a_plan() {
        let tasks = r#"{"tasks":[{"title":"Read"}]}"#;
        assert!(plan_steps("plan", r#"{"action":"get"}"#, tasks, true, result_phase()).is_none());
        assert!(plan_steps("plan", r#"{"action":"list"}"#, tasks, true, result_phase()).is_none());
    }

    #[test]
    fn delete_emits_an_empty_plan() {
        let steps = plan_steps(
            "plan",
            r#"{"action":"delete","plan_id":"WPSHQA62"}"#,
            r#"{"message":"plan deleted"}"#,
            true,
            result_phase(),
        )
        .unwrap_or_else(|| panic!("clear"));
        assert!(steps.is_empty());
    }

    #[test]
    fn a_call_and_a_failed_result_stay_quiet() {
        assert!(
            plan_steps(
                "plan",
                r#"{"action":"commit","tasks":[{"title":"Add"}]}"#,
                "",
                true,
                ToolPhase::Call as i32,
            )
            .is_none()
        );
        assert!(
            plan_steps(
                "plan",
                r#"{"action":"commit","tasks":[{"title":"Add"}]}"#,
                "",
                false,
                result_phase(),
            )
            .is_none()
        );
        assert!(
            plan_steps(
                "plan",
                r#"{"action":"update"}"#,
                r#"{"message":"plan updated"}"#,
                true,
                result_phase(),
            )
            .is_none()
        );
    }
}
