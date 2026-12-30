use super::*;

pub(super) fn bounded_tasks(raw: &Value, cap: usize) -> Result<Vec<Value>, ToolInvokeError> {
    let tasks = match raw {
        Value::Array(items) => items.clone(),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => return Err(invalid("tasks must be an array")),
        },
        _ => return Err(invalid("tasks must be an array")),
    };
    if tasks.is_empty() || tasks.len() > cap {
        return Err(invalid("spawn exceeds the parallel cap"));
    }
    Ok(tasks)
}

pub(super) fn swarm_briefs(
    arguments: &Value,
    cap: usize,
    policy: &harn_lua::PolicySpec,
) -> Result<Vec<super::super::swarm::Brief>, ToolInvokeError> {
    let Some(tasks) = arguments.get("tasks") else {
        return Ok(vec![
            super::super::swarm::parse_brief_with(arguments, policy).map_err(invalid)?,
        ]);
    };
    let tasks = bounded_tasks(tasks, cap)?;
    let parent_worktree = arguments.get("worktree").cloned();
    tasks
        .iter()
        .map(|task| {
            let owned;
            let brief = if task.get("worktree").is_none() {
                if let Some(worktree) = parent_worktree.as_ref() {
                    let mut copy = task.clone();
                    if let Some(object) = copy.as_object_mut() {
                        object.insert("worktree".to_string(), worktree.clone());
                    }
                    owned = copy;
                    &owned
                } else {
                    task
                }
            } else {
                task
            };
            super::super::swarm::parse_brief_with(brief, policy).map_err(invalid)
        })
        .collect()
}

pub(super) fn spawn_tasks(
    arguments: &Value,
    cap: usize,
) -> Result<Vec<AgentTask>, ToolInvokeError> {
    let Some(tasks) = arguments.get("tasks") else {
        return Ok(vec![spawn_task(arguments)?]);
    };
    if arguments.get("label").is_some()
        || arguments.get("profile").is_some()
        || arguments.get("prompt").is_some()
    {
        return Err(invalid("use tasks or singular spawn fields, not both"));
    }
    let tasks = bounded_tasks(tasks, cap)?;
    let tasks = tasks
        .iter()
        .map(spawn_task)
        .collect::<Result<Vec<_>, _>>()?;
    if tasks
        .iter()
        .enumerate()
        .any(|(index, task)| tasks[..index].iter().any(|other| other.label == task.label))
    {
        return Err(invalid("agent labels must be unique"));
    }
    Ok(tasks)
}

pub(super) fn spawn_task(arguments: &Value) -> Result<AgentTask, ToolInvokeError> {
    let label = required_string(arguments, "label")?;
    validate_label(label).map_err(invalid)?;
    let profile = match arguments.get("profile") {
        None => AgentProfile::Generic,
        Some(value) => {
            let text = value
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| invalid("invalid profile"))?;
            AgentProfile::parse(text).ok_or_else(|| invalid("invalid profile"))?
        }
    };
    let prompt = required_string(arguments, "prompt")?;
    validate_prompt(prompt).map_err(invalid)?;
    Ok(AgentTask {
        label: label.to_string(),
        profile,
        prompt: prompt.to_string(),
    })
}

pub(super) fn implied_action(arguments: &Value) -> Option<&'static str> {
    if arguments.get("tasks").is_some()
        || arguments.get("label").is_some()
        || arguments.get("prompt").is_some()
    {
        return Some("spawn");
    }
    if arguments.get("id").is_some()
        || arguments.get("task_id").is_some()
        || arguments.get("agent_id").is_some()
        || arguments.get("ids").is_some()
    {
        return Some("wait");
    }
    None
}

pub(super) fn required_string<'a>(
    arguments: &'a Value,
    key: &str,
) -> Result<&'a str, ToolInvokeError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid(missing_argument(key)))
}

pub(super) fn missing_argument(key: &str) -> &'static str {
    match key {
        "prompt" => "resume needs `prompt`",
        _ => "required agent field is missing",
    }
}

pub(super) fn explicit_id(arguments: &Value) -> Option<&str> {
    ["id", "task_id", "agent_id"].into_iter().find_map(|key| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    })
}

/// Resolve `id` or `ids` for wait. Accepts a JSON array string when models stringify it.
pub(super) fn call_id(arguments: &Value) -> Result<&str, ToolInvokeError> {
    explicit_id(arguments)
        .or_else(|| {
            arguments
                .get("label")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .ok_or_else(|| invalid("status, wait, cancel, and resume need `id` or `ids`"))
}

pub(super) fn role_description() -> String {
    use super::super::swarm::Role;
    format!(
        "Omit this for generic. {} {} {} {} {}",
        Role::Generic.description(),
        Role::Explorer.description(),
        Role::Reviewer.description(),
        Role::Tester.description(),
        Role::Implementer.description(),
    )
}

pub(super) fn brief_fields() -> Value {
    json!({
        "role": {
            "type": "string",
            "enum": ["generic", "explorer", "implementer", "tester", "reviewer"],
            "description": role_description()
        },
        "objective": {
            "type": "string",
            "minLength": 1,
            "maxLength": 4096,
            "description": "Optional. Use this or `prompt` for the task."
        },
        "context": {
            "type": "string",
            "minLength": 1,
            "maxLength": 4096,
            "description": "Plan steps, known file paths, constraints, and prior findings this child needs. Do not paste the full parent transcript."
        },
        "scope": {
            "type": "array",
            "minItems": 1,
            "maxItems": 32,
            "description": "Existing file or directory in the workspace. `.` is the workspace. A new file uses its parent directory. A sentence is not a scope.",
            "items": {"type": "string", "minLength": 1, "maxLength": 2048}
        },
        "allowed_tools": {
            "type": "array",
            "minItems": 1,
            "maxItems": 16,
            "items": {"type": "string", "minLength": 1, "maxLength": 64},
            "description": "Omit this to use the role list. Explorer and reviewer: read, ls, grep. Tester adds shell. Implementer adds write, apply_patch, delete, and shell. Names outside the role are dropped. A list that keeps no tool is rejected. Call manage_worktrees from the parent."
        },
        "output_format": {"type": "string", "minLength": 1, "maxLength": 1024},
        "definition_of_done": {
            "type": "string",
            "minLength": 1,
            "maxLength": 1024,
            "description": "The state that must be true when the task is done. Judges check this state."
        },
        "dependency": {
            "type": "string",
            "enum": ["independent", "dependent"],
            "description": "independent when this chunk waits on nothing. dependent when it names tasks in depends_on."
        },
        "depends_on": {
            "type": "array",
            "maxItems": 8,
            "items": {"type": "string", "minLength": 1, "maxLength": 128},
            "description": "Task ids, spawn ids, or labels this task waits on. Each entry must name a task in this run or in this spawn. Use an empty array when dependency is independent."
        },
        "worktree": {
            "type": "string",
            "maxLength": 64,
            "description": "Workspace mode for an implementer. On a singular spawn, set this field. On a tasks spawn, set it on each task; a task that omits it uses the top-level worktree. Omit or use \"shared\" to edit the current workspace with no auto-commit. Use a feature slug (e.g. \"auth\") so tasks for one feature share one harn/<slug> worktree. Use \"isolated\" for a dedicated harn/<task_id> worktree."
        }
    })
}

pub(super) fn merge_fields(target: &mut Value, fields: &Value) {
    let Some(target) = target.as_object_mut() else {
        return;
    };
    let Some(fields) = fields.as_object() else {
        return;
    };
    for (key, value) in fields {
        target.insert(key.clone(), value.clone());
    }
}

pub(super) fn invalid(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("agents".to_string()))
}

/// A later read of the same finished children is a repeat.
///
/// The flag stays clear until the caller returns that snapshot.
pub(super) fn repeated_terminal_read(told: &AtomicBool, any: bool, all_terminal: bool) -> bool {
    told.load(Ordering::Acquire) && any && all_terminal
}
