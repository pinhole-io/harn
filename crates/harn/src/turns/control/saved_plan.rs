//! Store a drafted plan-execute run in the plan registry.

use serde_json::{Value, json};

use super::state::Step;

pub(crate) struct SavedPlan {
    pub(crate) public_id: String,
    pub(crate) task_refs: Vec<String>,
}

pub(crate) async fn save_drafted_plan(
    tools: &superglue::tools::ToolRegistry,
    title: &str,
    steps: &[Step],
    criteria: &str,
) -> Result<SavedPlan, String> {
    if steps.is_empty() {
        return Err("plan has no steps".to_string());
    }
    if tools
        .resolve_invocation(notepad::PLAN_TOOL_NAME)
        .await
        .is_err()
    {
        return Err("plan tool unavailable".to_string());
    }
    let committed = tools
        .invoke(
            notepad::PLAN_TOOL_NAME,
            commit_arguments(title, steps, criteria),
        )
        .await
        .map_err(|error| clip_line(&error.to_string(), 160))?;
    let public_id = committed
        .get("plan_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if public_id.is_empty() {
        return Err("plan commit returned no id".to_string());
    }
    let task_refs = match tools
        .invoke(
            notepad::PLAN_TOOL_NAME,
            json!({ "action": "get", "plan_id": public_id }),
        )
        .await
    {
        Ok(value) => task_refs_from(&value),
        Err(error) => {
            tracing::warn!(error = %error, "saved plan has no task refs");
            Vec::new()
        }
    };
    Ok(SavedPlan {
        public_id,
        task_refs,
    })
}

pub(crate) async fn set_status(
    tools: &superglue::tools::ToolRegistry,
    plan_id: &str,
    status: &str,
) -> Result<(), String> {
    tools
        .invoke(
            notepad::PLAN_TOOL_NAME,
            json!({
                "action": "set_status",
                "plan_id": plan_id,
                "status": status,
            }),
        )
        .await
        .map(|_| ())
        .map_err(|error| clip_line(&error.to_string(), 160))
}

pub(crate) async fn mark_task(
    tools: &superglue::tools::ToolRegistry,
    plan_id: Option<&str>,
    task_id: Option<&str>,
    status: &str,
) {
    let (Some(plan_id), Some(task_id)) = (plan_id, task_id) else {
        return;
    };
    if plan_id.is_empty() || task_id.is_empty() {
        return;
    }
    if let Err(error) = tools
        .invoke(
            notepad::PLAN_TOOL_NAME,
            json!({
                "action": "update_task",
                "plan_id": plan_id,
                "task_id": task_id,
                "status": status,
            }),
        )
        .await
    {
        tracing::warn!(error = %error, "plan task status was not stored");
    }
}

fn commit_arguments(title: &str, steps: &[Step], criteria: &str) -> Value {
    let overview = clip_line(title, 400);
    let title = clip_line(title, 80);
    let title = if title.is_empty() {
        "Saved plan".to_string()
    } else {
        title
    };
    let overview = if overview.is_empty() {
        title.clone()
    } else {
        overview
    };
    let tasks: Vec<Value> = steps
        .iter()
        .enumerate()
        .map(|(index, step)| task_json(step, index))
        .collect();
    let mut body = json!({
        "action": "commit",
        "title": title,
        "overview": overview,
        "tasks": tasks,
    });
    let criteria = clip_line(criteria, 200);
    if !criteria.is_empty() {
        body["verification"] = json!([criteria]);
    }
    body
}

fn task_json(step: &Step, index: usize) -> Value {
    let title = clip_line(&step.intent, 120);
    let title = if title.is_empty() {
        format!("Step {}", index + 1)
    } else {
        title
    };
    let mut task = json!({ "title": title });
    let expected = clip_line(&step.expected, 200);
    if !expected.is_empty() {
        task["description"] = Value::String(expected);
    }
    task
}

fn task_refs_from(value: &Value) -> Vec<String> {
    value
        .get("tasks")
        .and_then(Value::as_array)
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|task| task.get("id").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn clip_line(value: &str, max: usize) -> String {
    let trimmed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= max {
        return trimmed;
    }
    let clipped: String = trimmed.chars().take(max).collect();
    format!("{clipped}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::plan::Plans;
    use crate::turns::TurnPlugin;
    use crate::turns::control::state::{Risk, StepStatus};

    fn step(intent: &str) -> Step {
        Step {
            id: "1".to_string(),
            intent: intent.to_string(),
            tools: vec!["read".to_string()],
            expected: "seen".to_string(),
            risk: Risk::Read,
            status: StepStatus::Pending,
            result: String::new(),
        }
    }

    #[test]
    fn commit_arguments_keep_each_step() {
        let value = commit_arguments(
            "Close the session hole",
            &[
                step("read the store"),
                step("bind the owner"),
                step("add a test"),
            ],
            "tests pass",
        );
        assert_eq!(
            value.get("title").and_then(Value::as_str),
            Some("Close the session hole")
        );
        assert_eq!(
            value.get("tasks").and_then(Value::as_array).map(Vec::len),
            Some(3)
        );
    }

    #[tokio::test]
    async fn save_drafted_plan_writes_the_registry() {
        let path = std::env::temp_dir().join(format!(
            "harn-saved-plan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let plugin = Plans::new(path.join("registry.json"));
        let tool = std::sync::Arc::clone(&plugin.tool_registrations()[0].tool);
        let tools = superglue::tools::ToolRegistry::new();
        tools
            .register_with_policy(tool, notepad::plan_tool_retry_policy())
            .await
            .unwrap_or_else(|error| panic!("register plan: {error:?}"));
        let saved = match save_drafted_plan(
            &tools,
            "Close the session hole",
            &[
                step("read the store"),
                step("bind the owner"),
                step("add a test"),
            ],
            "tests pass",
        )
        .await
        {
            Ok(saved) => saved,
            Err(error) => panic!("save: {error}"),
        };
        assert!(notepad::is_public_plan_id(&saved.public_id));
        assert_eq!(saved.task_refs.len(), 3);
        set_status(&tools, &saved.public_id, "active")
            .await
            .unwrap_or_else(|error| panic!("mark active: {error:?}"));
        mark_task(
            &tools,
            Some(saved.public_id.as_str()),
            saved.task_refs.first().map(String::as_str),
            "completed",
        )
        .await;
        let stored = std::fs::read_to_string(path.join("registry.json"))
            .unwrap_or_else(|error| panic!("registry: {error:?}"));
        assert!(stored.contains(&saved.public_id), "{stored}");
        assert!(stored.contains("\"completed\""), "{stored}");
        let _ = std::fs::remove_dir_all(path);
    }
}
