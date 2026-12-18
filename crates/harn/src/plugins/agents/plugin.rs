use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::tools::{OnToolError, Tool, ToolInvokeError, ToolRetryPolicy, ToolSpec};

use super::coordinator::{
    AgentCoordinator, AgentProfile, AgentTask, public_record, validate_label, validate_prompt,
};
use super::manage::ManageWorktrees;
use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{Hook, PluginSpec, PluginTool, TurnError, TurnPlugin};

const AGENTS_DESCRIPTION_REST: &str = "\
Do not send both forms. \
In orchestrate mode a brief is required: `role`, `objective`, `scope`, \
`output_format`, `definition_of_done`, `dependency`, and `depends_on`. \
Omit `allowed_tools` to use the role list. \
Roles are `generic`, `explorer`, `implementer`, `tester`, and `reviewer`. \
Omit `role` for generic. \
`log` returns the append-only run timeline. \
`graph` returns `{mermaid}` for the task dependency flowchart. \
Explorer is read-only: `read`, `ls`, and `grep`. \
Generic uses workspace tools except `agents`, `ask_user`, `dispatch`, and `schedules`. \
A child does not receive `web_search`, the headed browser, or `agentic_crawl`. \
Harn `fetch` is available to `generic` only when Charlotte is off. \
`list` returns a JSON array. `spawn` returns `{agents}`. \
`list`, `status`, and `log` wait until every running child replies. \
A later check of that finished reply does not poll. \
After a coding run, use `manage_worktrees` to diff, merge, or remove a task worktree. \
`wait` with `id` returns one record. `wait` with `ids` (array or JSON array string) returns `{agents}`. \
`status`, `wait`, `cancel`, and `resume` accept the spawn `id` or the `task_id`. \
Child agents cannot spawn agents or ask the user directly.";

fn agents_description(cap: usize, orchestrate: bool) -> String {
    let lead = if orchestrate {
        "Manage durable background sub-agents. \
You coordinate. You do not read, edit, search, run commands, or look up the web. \
Spawn a child for that work. "
    } else {
        "Manage durable background sub-agents. \
Spawn a child only for a chunk of work. Do the rest of the turn yourself. "
    };
    format!(
        "{lead}\
Spawn with `tasks` (one to {cap} briefs) or with singular `label`, `profile`, and `prompt`. \
{AGENTS_DESCRIPTION_REST}"
    )
}

pub(crate) struct Agents {
    coordinator: Arc<AgentCoordinator>,
    parent_id: Option<String>,
}

impl Agents {
    pub(crate) fn new(coordinator: Arc<AgentCoordinator>) -> Self {
        Self {
            coordinator,
            parent_id: None,
        }
    }

    fn for_parent(&self, parent_id: &str) -> Self {
        Self {
            coordinator: Arc::clone(&self.coordinator),
            parent_id: Some(parent_id.to_string()),
        }
    }
}

const SPEC: PluginSpec = PluginSpec::new("agents", "Start child agents from this conversation.");

impl TurnPlugin for Agents {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let Some(parent_id) = self.parent_id.clone() else {
            return Vec::new();
        };
        vec![
            Arc::new(AgentsTool::new(
                Arc::clone(&self.coordinator),
                parent_id.clone(),
            )),
            Arc::new(ManageWorktrees::new(
                Arc::clone(&self.coordinator),
                parent_id,
            )),
        ]
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.tools()
            .into_iter()
            .map(|tool| {
                let mut registration = PluginTool::new(tool);
                // A bad brief is data for the lead, not a reason to end the turn.
                registration.retry_policy = ToolRetryPolicy {
                    on_error: OnToolError::Skip,
                };
                registration
            })
            .collect()
    }

    fn for_runtime(&self, parent_id: &str) -> Option<Arc<dyn TurnPlugin>> {
        Some(Arc::new(self.for_parent(parent_id)))
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), &'static str>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(parent_id) = &self.parent_id else {
                return Ok(());
            };
            if let Some(text) = self.coordinator.pending_result_prompt(parent_id) {
                slots.add(PromptSlot::DynamicPlugin, &text)?;
            }
            Ok(())
        })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), TurnError>> + Send + 'a>>
    {
        let Some(parent_id) = self.parent_id.clone() else {
            return Box::pin(async { Ok(()) });
        };
        if !matches!(hook, Hook::AfterModel(_)) {
            return Box::pin(async { Ok(()) });
        }
        let coordinator = Arc::clone(&self.coordinator);
        Box::pin(async move {
            coordinator.mark_results_delivered(&parent_id).await;
            Ok(())
        })
    }
}

struct AgentsTool {
    coordinator: Arc<AgentCoordinator>,
    parent_id: String,
    told: AtomicBool,
}

impl AgentsTool {
    fn new(coordinator: Arc<AgentCoordinator>, parent_id: String) -> Self {
        Self {
            coordinator,
            parent_id,
            told: AtomicBool::new(false),
        }
    }

    /// Wait for every running child, then return their records.
    ///
    /// `None` means this parent already received that finished snapshot.
    async fn snapshot(
        &self,
    ) -> Result<Option<Vec<super::coordinator::AgentRecord>>, ToolInvokeError> {
        let mut records = self.coordinator.list(&self.parent_id).await;
        if records.iter().any(|record| !record.state.terminal()) {
            self.told.store(false, Ordering::Release);
            for record in &records {
                if !record.state.terminal() {
                    self.coordinator
                        .wait(&self.parent_id, &record.id)
                        .await
                        .map_err(invalid)?;
                }
            }
            records = self.coordinator.list(&self.parent_id).await;
        }
        if repeated_terminal_read(
            &self.told,
            !records.is_empty(),
            records.iter().all(|record| record.state.terminal()),
        ) {
            return Ok(None);
        }
        Ok(Some(records))
    }

    fn mark_told(&self, any: bool, all_terminal: bool) {
        self.told.store(any && all_terminal, Ordering::Release);
    }
}

#[async_trait]
impl Tool for AgentsTool {
    fn spec(&self) -> ToolSpec {
        let cap = self.coordinator.parallel_cap_now();
        ToolSpec {
            name: "agents".to_string(),
            description: Some(agents_description(cap, self.coordinator.orchestrates_now())),
            static_tool: false,
            parameters_schema: agents_parameters(self.coordinator.orchestrates_now(), cap),
        }
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .filter(|action| !action.is_empty())
            .or_else(|| implied_action(&arguments))
            .ok_or_else(|| invalid("action is required"))?;
        match action {
            "spawn" => {
                let cap = self.coordinator.parallel_cap().await;
                if self.coordinator.orchestrates().await {
                    let briefs = swarm_briefs(&arguments, cap, &self.coordinator.lua_policy())?;
                    let agents = match self.coordinator.enqueue(&self.parent_id, briefs).await {
                        Ok(agents) => agents,
                        Err("workspace is not a git root") => {
                            return Ok(json!({
                                "ok": false,
                                "error": "workspace is not a git root. Spawn role generic."
                            }));
                        }
                        Err(error) if error == super::swarm::CHUNK_SCOPE => {
                            return Ok(json!({
                                "ok": false,
                                "error": error
                            }));
                        }
                        Err(error) => return Err(invalid(error)),
                    };
                    return Ok(json!({ "agents": agents }));
                }
                let tasks = spawn_tasks(&arguments, cap)?;
                let records = self
                    .coordinator
                    .start_many(&self.parent_id, tasks)
                    .await
                    .map_err(invalid)?;
                Ok(json!({
                    "agents": records.iter().map(public_record).collect::<Vec<_>>()
                }))
            }
            "list" => match self.snapshot().await? {
                None => Ok(finished_agents()),
                Some(records) => {
                    self.mark_told(
                        !records.is_empty(),
                        records.iter().all(|record| record.state.terminal()),
                    );
                    Ok(Value::Array(records.iter().map(public_record).collect()))
                }
            },
            "status" => {
                let id = call_id(&arguments)?;
                // An unknown id is an error. The finished-snapshot guard must not hide it.
                if let Err(error) = self.coordinator.status(&self.parent_id, id).await {
                    return Err(invalid(error));
                }
                if self.snapshot().await?.is_none() {
                    return Ok(finished_agents());
                }
                let record = self
                    .coordinator
                    .status(&self.parent_id, id)
                    .await
                    .map_err(invalid)?;
                self.mark_told(true, record.state.terminal());
                Ok(public_record(&record))
            }
            "wait" => {
                // `wait` looks up one id. A second id is not a repeat of the first reply.
                let ids = agent_ids(&arguments)?;
                let mut records = Vec::with_capacity(ids.len());
                for id in &ids {
                    records.push(
                        self.coordinator
                            .wait(&self.parent_id, id)
                            .await
                            .map_err(invalid)?,
                    );
                }
                self.mark_told(true, records.iter().all(|record| record.state.terminal()));
                if records.len() == 1 {
                    return Ok(public_record(&records[0]));
                }
                Ok(json!({
                    "agents": records.iter().map(public_record).collect::<Vec<_>>()
                }))
            }
            "cancel" => {
                let id = call_id(&arguments)?;
                let record = self
                    .coordinator
                    .cancel(&self.parent_id, id)
                    .await
                    .map_err(invalid)?;
                Ok(public_record(&record))
            }
            "graph" => Ok(json!({
                "mermaid": self.coordinator.graph_text(&self.parent_id).await
            })),
            "log" => match self.snapshot().await? {
                None => Ok(finished_agents()),
                Some(records) => {
                    self.mark_told(
                        !records.is_empty(),
                        records.iter().all(|record| record.state.terminal()),
                    );
                    Ok(json!({
                        "log": self.coordinator.log_text(&self.parent_id).await
                    }))
                }
            },
            "resume" => {
                let id = call_id(&arguments)?;
                let prompt = required_string(&arguments, "prompt")?;
                let record = self
                    .coordinator
                    .resume(&self.parent_id, id, prompt)
                    .await
                    .map_err(invalid)?;
                Ok(public_record(&record))
            }
            _ => Err(invalid("unknown agent action")),
        }
    }
}

fn bounded_tasks(raw: &Value, cap: usize) -> Result<Vec<Value>, ToolInvokeError> {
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

fn swarm_briefs(
    arguments: &Value,
    cap: usize,
    policy: &harn_lua::PolicySpec,
) -> Result<Vec<super::swarm::Brief>, ToolInvokeError> {
    let Some(tasks) = arguments.get("tasks") else {
        return Ok(vec![
            super::swarm::parse_brief_with(arguments, policy).map_err(invalid)?,
        ]);
    };
    let tasks = bounded_tasks(tasks, cap)?;
    tasks
        .iter()
        .map(|task| super::swarm::parse_brief_with(task, policy).map_err(invalid))
        .collect()
}

fn spawn_tasks(arguments: &Value, cap: usize) -> Result<Vec<AgentTask>, ToolInvokeError> {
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

fn spawn_task(arguments: &Value) -> Result<AgentTask, ToolInvokeError> {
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

fn implied_action(arguments: &Value) -> Option<&'static str> {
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

fn required_string<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolInvokeError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid(missing_argument(key)))
}

fn missing_argument(key: &str) -> &'static str {
    match key {
        "prompt" => "resume needs `prompt`",
        _ => "required agent field is missing",
    }
}

/// Resolve `id` or `ids` for wait. Accepts a JSON array string when models stringify it.
fn call_id(arguments: &Value) -> Result<&str, ToolInvokeError> {
    ["id", "task_id", "agent_id", "label"]
        .into_iter()
        .find_map(|key| {
            arguments
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .ok_or_else(|| invalid("status, wait, cancel, and resume need `id` or `ids`"))
}

fn agent_ids(arguments: &Value) -> Result<Vec<String>, ToolInvokeError> {
    if arguments.get("ids").is_some() && call_id(arguments).is_ok() {
        return Err(invalid("use id or ids, not both"));
    }
    if arguments.get("ids").is_none() {
        return Ok(vec![call_id(arguments)?.to_string()]);
    }
    let Some(raw) = arguments.get("ids") else {
        return Err(invalid("id or ids is required"));
    };
    let values = match raw {
        Value::Array(items) => items.clone(),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => return Err(invalid("ids must be an array of agent ids")),
        },
        _ => return Err(invalid("ids must be an array of agent ids")),
    };
    if values.is_empty() || values.len() > 16 {
        return Err(invalid("wait requires one to sixteen agent ids"));
    }
    let mut ids = Vec::with_capacity(values.len());
    for value in values {
        let id = value
            .as_str()
            .filter(|item| !item.is_empty() && item.len() <= 128)
            .ok_or_else(|| invalid("ids must be an array of agent ids"))?;
        ids.push(id.to_string());
    }
    Ok(ids)
}

fn agents_parameters(orchestrate: bool, cap: usize) -> Value {
    let brief = brief_fields();
    let action = if orchestrate {
        "spawn starts a child for workspace, shell, or web work."
    } else {
        "spawn starts one chunk of work. Do the rest of this turn yourself."
    };
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "action": {
                "type": "string",
                "enum": ["spawn", "list", "status", "wait", "cancel", "resume", "log", "graph"],
                "description": action
            },
            "id": {
                "type": "string",
                "maxLength": 128,
                "description": "One agent id for status, wait, cancel, or resume."
            },
            "ids": {
                "type": "array",
                "minItems": 1,
                "maxItems": 16,
                "items": {"type": "string", "maxLength": 128},
                "description": "One or more agent ids for wait (or a JSON array string)."
            },
            "label": {
                "type": "string",
                "minLength": 1,
                "maxLength": 32,
                "description": "A short unique display label. Spaces are allowed."
            },
            "profile": {
                "type": "string",
                "enum": ["generic", "explorer"],
                "description": "Omit this for generic. Explorer is read-only: read, ls, and grep. Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
            },
            "prompt": {"type": "string", "minLength": 1, "maxLength": 16384},
            "tasks": {
                "type": "array",
                "minItems": 1,
                "maxItems": cap,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "label": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 32,
                            "description": "A short unique display label. Spaces are allowed."
                        },
                        "profile": {
                            "type": "string",
                            "enum": ["generic", "explorer"],
                            "description": "Omit this for generic. Explorer is read-only: read, ls, and grep. Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
                        },
                        "prompt": {"type": "string", "minLength": 1, "maxLength": 16384}
                    },
                    "required": ["label"]
                }
            }
        },
        "required": ["action"]
    });
    merge_fields(&mut schema["properties"], &brief);
    merge_fields(
        &mut schema["properties"]["tasks"]["items"]["properties"],
        &brief,
    );
    if orchestrate {
        let required = json!([
            "label",
            "objective",
            "scope",
            "output_format",
            "definition_of_done",
            "dependency",
            "depends_on"
        ]);
        schema["properties"]["tasks"]["items"]["required"] = required;
    }
    schema
}

fn role_description() -> String {
    use super::swarm::Role;
    format!(
        "Omit this for generic. {} {} {} {} {}",
        Role::Generic.description(),
        Role::Explorer.description(),
        Role::Reviewer.description(),
        Role::Tester.description(),
        Role::Implementer.description(),
    )
}

fn brief_fields() -> Value {
    json!({
        "role": {
            "type": "string",
            "enum": ["generic", "explorer", "implementer", "tester", "reviewer"],
            "description": role_description()
        },
        "objective": {"type": "string", "minLength": 1, "maxLength": 4096},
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
        "definition_of_done": {"type": "string", "minLength": 1, "maxLength": 1024},
        "dependency": {
            "type": "string",
            "enum": ["independent", "dependent"],
            "description": "independent when this chunk waits on nothing. dependent when it names tasks in depends_on."
        },
        "depends_on": {
            "type": "array",
            "maxItems": 8,
            "items": {"type": "string", "minLength": 1, "maxLength": 128},
            "description": "Task ids, spawn ids, or labels this task waits on. Use an empty array when dependency is independent."
        }
    })
}

fn merge_fields(target: &mut Value, fields: &Value) {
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

fn invalid(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("agents".to_string()))
}

fn finished_agents() -> Value {
    json!({
        "finished": true,
        "close_tools": true,
        "message": "The child agents have replied. Use the previous result. Do not call list, status, or log again."
    })
}

/// A later read of the same finished children is a repeat.
///
/// The flag stays clear until the caller returns that snapshot.
fn repeated_terminal_read(told: &AtomicBool, any: bool, all_terminal: bool) -> bool {
    told.load(Ordering::Acquire) && any && all_terminal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_schema_keeps_label_as_the_only_task_requirement() {
        let coordinator = AgentCoordinator::new(std::env::temp_dir());
        let tool = AgentsTool::new(coordinator, "aa".to_string());
        let schema = tool.spec().parameters_schema;
        assert_eq!(
            schema["properties"]["tasks"]["items"]["required"],
            json!(["label"])
        );
        assert!(schema.get("allOf").is_none());
        assert!(schema["properties"].get("dependency").is_some());
        assert!(schema["properties"].get("role").is_some());
        assert_eq!(
            schema["properties"]["tasks"]["maxItems"].as_u64(),
            Some(u64::from(crate::config::DEFAULT_MAX_PARALLEL_AGENTS))
        );
    }

    #[tokio::test]
    async fn orchestrate_schema_requires_a_brief_on_spawn() {
        let coordinator = AgentCoordinator::new(std::env::temp_dir());
        let mut limits = crate::config::SwarmLimits::default();
        limits.max_parallel_agents = 16;
        coordinator
            .configure(
                crate::config::CoordinationMode::Orchestrate,
                limits,
                std::path::PathBuf::from("."),
            )
            .await;
        let tool = AgentsTool::new(coordinator, "aa".to_string());
        let spec = tool.spec();
        let schema = spec.parameters_schema;
        let task_required = schema["properties"]["tasks"]["items"]["required"]
            .as_array()
            .expect("task required");
        assert!(task_required.iter().any(|item| item == "dependency"));
        assert!(!task_required.iter().any(|item| item == "role"));
        let role_description = schema["properties"]["role"]["description"]
            .as_str()
            .expect("role description");
        assert!(role_description.contains(
            "Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
        ));
        assert!(role_description.contains("Explorer is read-only: read, ls, and grep."));
        assert!(schema.get("allOf").is_none());
        assert!(schema.get("oneOf").is_none());
        assert_eq!(schema["type"], "object");
        let description = spec.description.expect("description");
        assert!(description.contains("objective"));
        assert!(description.contains("depends_on"));
        let scope = schema["properties"]["scope"]["description"]
            .as_str()
            .expect("scope description");
        assert!(scope.contains("Existing file or directory"));
        assert!(scope.contains("sentence"));
        assert!(description.contains("one to 16"));
        assert_eq!(schema["properties"]["tasks"]["maxItems"].as_u64(), Some(16));
    }

    #[test]
    fn description_keeps_public_web_search_on_the_parent() {
        let cap = crate::config::DEFAULT_MAX_PARALLEL_AGENTS as usize;
        let text = agents_description(cap, false);
        assert!(text.contains("`read`, `ls`, and `grep`"));
        assert!(text.contains("headed browser"));
        assert!(text.contains("web_search"));
        assert!(text.contains("agentic_crawl"));
        assert!(text.contains("Charlotte is off"));
        assert!(text.contains("tasks"));
        assert!(text.contains("singular"));
        assert!(text.contains("Spawn a child only for a chunk of work."));
        assert!(text.contains("Do the rest of the turn yourself."));
        assert!(text.contains(&format!("one to {cap}")));
        let orchestrate = agents_description(cap, true);
        assert!(orchestrate.contains("Spawn a child for that work."));
        assert!(
            orchestrate
                .contains("You do not read, edit, search, run commands, or look up the web.")
        );
        assert!(!orchestrate.contains("Do the rest of the turn yourself."));
        assert!(orchestrate.contains("`graph` returns `{mermaid}`"));
    }

    #[tokio::test]
    async fn graph_action_returns_the_header_when_no_run_is_open() {
        let root = std::env::temp_dir().join(format!("harn-agents-graph-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let coordinator = AgentCoordinator::new(root);
        let tool = AgentsTool::new(coordinator, "parent".to_string());
        let spec = tool.spec();
        let actions = spec.parameters_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("enum");
        assert!(actions.iter().any(|item| item == "graph"));
        let value = tool.call(json!({"action": "graph"})).await.expect("graph");
        assert_eq!(value["mermaid"], "flowchart TD");
    }

    #[test]
    fn parses_batch_with_human_readable_labels() {
        let arguments = json!({
            "action": "spawn",
            "tasks": [
                {
                    "label": "Project structure",
                    "profile": "explorer",
                    "prompt": "Map the project."
                },
                {
                    "label": "Runtime paths",
                    "profile": "explorer",
                    "prompt": "Inspect runtime paths."
                },
                {
                    "label": "Test coverage",
                    "profile": "generic",
                    "prompt": "Review test coverage."
                }
            ]
        });

        let Ok(tasks) = spawn_tasks(&arguments, 16) else {
            panic!("valid batch was rejected");
        };
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].label, "Project structure");
        assert_eq!(tasks[2].profile, AgentProfile::Generic);
    }

    #[test]
    fn omitted_profile_defaults_to_generic() {
        let arguments = json!({
            "action": "spawn",
            "label": "Inventory",
            "prompt": "Map the files."
        });
        let tasks = spawn_tasks(&arguments, 16).expect("spawn");
        assert_eq!(tasks[0].profile, AgentProfile::Generic);
    }

    #[test]
    fn keeps_singular_spawn_compatible() {
        let arguments = json!({
            "action": "spawn",
            "label": "Project structure",
            "profile": "explorer",
            "prompt": "Map the project."
        });

        let Ok(tasks) = spawn_tasks(&arguments, 16) else {
            panic!("valid singular spawn was rejected");
        };
        assert_eq!(tasks.len(), 1);
    }

    #[test]
    fn rejects_duplicate_batch_labels() {
        let arguments = json!({
            "action": "spawn",
            "tasks": [
                {"label": "Explore", "profile": "explorer", "prompt": "First."},
                {"label": "Explore", "profile": "explorer", "prompt": "Second."}
            ]
        });

        assert!(spawn_tasks(&arguments, 16).is_err());
    }

    #[test]
    fn rejects_control_characters_in_labels() {
        let arguments = json!({
            "action": "spawn",
            "label": "Explore\nproject",
            "profile": "explorer",
            "prompt": "Map the project."
        });

        assert!(spawn_tasks(&arguments, 16).is_err());
    }

    #[tokio::test]
    async fn wait_without_an_id_names_the_missing_field() {
        let coordinator = AgentCoordinator::new(std::env::temp_dir());
        let tool = AgentsTool::new(coordinator, "aa".to_string());
        let error = tool
            .call(json!({"action": "wait"}))
            .await
            .expect_err("wait");
        assert!(
            error
                .to_string()
                .contains("status, wait, cancel, and resume need `id` or `ids`"),
            "{error}"
        );
    }

    #[test]
    fn a_second_finished_read_does_not_poll() {
        let told = AtomicBool::new(false);
        assert!(!repeated_terminal_read(&told, false, true));
        assert!(!repeated_terminal_read(&told, true, false));
        assert!(!repeated_terminal_read(&told, true, true));
        told.store(true, Ordering::Release);
        assert!(repeated_terminal_read(&told, true, true));
        assert_eq!(finished_agents()["close_tools"], json!(true));
        assert!(!repeated_terminal_read(&told, true, false));
        assert!(!repeated_terminal_read(&told, false, true));
    }

    #[test]
    fn agents_registration_returns_handler_errors_to_the_model() {
        let coordinator = AgentCoordinator::new(std::env::temp_dir());
        let plugin = Agents::new(coordinator);
        let runtime = TurnPlugin::for_runtime(&plugin, "aa").expect("runtime");
        let registrations = runtime.tool_registrations();
        assert_eq!(registrations.len(), 2);
        assert!(
            registrations
                .iter()
                .all(|registration| registration.retry_policy.on_error == OnToolError::Skip)
        );
    }

    #[test]
    fn wait_accepts_id_or_ids_array_or_json_string() {
        assert_eq!(
            agent_ids(&json!({"id": "agent-1"})).expect("id"),
            vec!["agent-1".to_string()]
        );
        assert_eq!(
            agent_ids(&json!({"ids": ["a", "b", "c"]})).expect("ids"),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(
            agent_ids(&json!({"ids": "[\"a\", \"b\"]"})).expect("ids string"),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(agent_ids(&json!({})).is_err());
        assert!(agent_ids(&json!({"id": "a", "ids": ["b"]})).is_err());
    }

    #[test]
    fn spawn_accepts_tasks_as_a_json_string() {
        let tasks = r#"[{"label":"project-survey","role":"explorer","objective":"Identify the project.","scope":["README"],"output_format":"Markdown","definition_of_done":"The report names the project.","dependency":"independent","depends_on":[]}]"#;
        let briefs = swarm_briefs(
            &json!({"action": "spawn", "tasks": tasks}),
            16,
            &harn_lua::PolicySpec::default(),
        )
        .expect("stringified tasks");
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].label, "project-survey");
        assert_eq!(briefs[0].scope, vec!["README".to_string()]);
        let err = swarm_briefs(
            &json!({"action": "spawn", "tasks": "not-json"}),
            16,
            &harn_lua::PolicySpec::default(),
        )
        .expect_err("prose tasks");
        assert!(err.to_string().contains("tasks must be an array"));
    }
}
