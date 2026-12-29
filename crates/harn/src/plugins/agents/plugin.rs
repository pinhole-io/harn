use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
`prompt` is the task. `objective` may replace `prompt`. \
Optional fields are `scope`, `context`, `worktree`, and `depends_on`. \
Omit `scope` to use the workspace root. \
`context` holds plan steps, file paths, or prior findings the child needs. \
Harn attaches the original user request to the child prompt. \
Omit `allowed_tools` to use the role list. \
Roles are `generic`, `explorer`, `implementer`, `tester`, and `reviewer`. \
Omit `role` for generic. \
`worktree` on one child is the top-level field. \
On a `tasks` spawn, set `worktree` on each task. A task that omits `worktree` uses the top-level `worktree`. \
Omit `worktree` or set `shared` to edit the current workspace. \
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
Client MCP tools stay on this lead. Call them yourself. \
A child has no desk tools. Spawn a child for workspace, shell, or web work. "
    } else {
        "Manage durable background sub-agents. \
Spawn a child only for a chunk of work. Do the rest of the turn yourself. "
    };
    let spawn = if orchestrate {
        format!(
            "Spawn one child with `label`, `role`, and `prompt`. \
Use `tasks` (one to {cap}) only to start several children. \
Each child needs `label` and `prompt`. "
        )
    } else {
        format!(
            "Spawn with `tasks` (one to {cap}) or with singular `label`, `profile`, and `prompt`. "
        )
    };
    format!("{lead}{spawn}{AGENTS_DESCRIPTION_REST}")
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
    inspected: Mutex<HashSet<String>>,
}

impl AgentsTool {
    fn new(coordinator: Arc<AgentCoordinator>, parent_id: String) -> Self {
        Self {
            coordinator,
            parent_id,
            told: AtomicBool::new(false),
            inspected: Mutex::new(HashSet::new()),
        }
    }

    fn reset_told(&self) {
        self.told.store(false, Ordering::Release);
        match self.inspected.lock() {
            Ok(mut set) => set.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }

    fn already_inspected(&self, id: &str) -> bool {
        match self.inspected.lock() {
            Ok(set) => set.contains(id),
            Err(poisoned) => poisoned.into_inner().contains(id),
        }
    }

    fn mark_inspected<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let mut set = match self.inspected.lock() {
            Ok(set) => set,
            Err(poisoned) => poisoned.into_inner(),
        };
        for id in ids {
            set.insert(id.to_string());
        }
    }

    async fn settled_records(
        &self,
    ) -> Result<Vec<super::coordinator::AgentRecord>, ToolInvokeError> {
        let mut records = self.coordinator.list(&self.parent_id).await;
        if records.iter().any(|record| !record.state.terminal()) {
            self.reset_told();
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
        Ok(records)
    }

    /// Wait for every running child, then return their records.
    ///
    /// `None` means this parent already received that finished snapshot.
    async fn snapshot(
        &self,
    ) -> Result<Option<Vec<super::coordinator::AgentRecord>>, ToolInvokeError> {
        let records = self.settled_records().await?;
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
                    if self.coordinator.review_closed(&self.parent_id)
                        && !briefs
                            .iter()
                            .any(|brief| brief.role == super::swarm::Role::Implementer)
                    {
                        return Ok(json!({
                            "ok": false,
                            "error": "The review wave is complete. Answer the user from the wave results."
                        }));
                    }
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
                    self.reset_told();
                    return Ok(json!({ "agents": agents, "handoff": true }));
                }
                let tasks = spawn_tasks(&arguments, cap)?;
                let records = self
                    .coordinator
                    .start_many(&self.parent_id, tasks)
                    .await
                    .map_err(invalid)?;
                self.reset_told();
                Ok(json!({
                    "agents": records.iter().map(public_record).collect::<Vec<_>>()
                }))
            }
            "list" => {
                if self.coordinator.in_lead_graph(&self.parent_id) {
                    let records = self.coordinator.list(&self.parent_id).await;
                    return Ok(Value::Array(
                        self.coordinator
                            .public_records_for(&self.parent_id, &records)
                            .await,
                    ));
                }
                match self.snapshot().await? {
                    None => Ok(finished_agents()),
                    Some(records) => {
                        self.mark_told(
                            !records.is_empty(),
                            records.iter().all(|record| record.state.terminal()),
                        );
                        self.mark_inspected(
                            records
                                .iter()
                                .filter(|record| record.state.terminal())
                                .map(|record| record.id.as_str()),
                        );
                        Ok(Value::Array(
                            self.coordinator
                                .public_records_for(&self.parent_id, &records)
                                .await,
                        ))
                    }
                }
            }
            "status" => {
                let id = call_id(&arguments)?;
                // An unknown id is an error. The finished-snapshot guard must not hide it.
                if let Err(error) = self.coordinator.status(&self.parent_id, id).await {
                    return self
                        .coordinator
                        .unstarted_task_status(&self.parent_id, id)
                        .await
                        .ok_or_else(|| invalid(error));
                }
                if self.coordinator.in_lead_graph(&self.parent_id) {
                    let record = self
                        .coordinator
                        .status(&self.parent_id, id)
                        .await
                        .map_err(invalid)?;
                    return Ok(self
                        .coordinator
                        .public_record_for(&self.parent_id, &record)
                        .await);
                }
                let records = self.settled_records().await?;
                let record = self
                    .coordinator
                    .status(&self.parent_id, id)
                    .await
                    .map_err(invalid)?;
                let all_terminal =
                    !records.is_empty() && records.iter().all(|item| item.state.terminal());
                if all_terminal && self.already_inspected(&record.id) {
                    return Ok(finished_agents());
                }
                if record.state.terminal() {
                    self.mark_inspected([record.id.as_str()]);
                }
                if all_terminal && records.iter().all(|item| self.already_inspected(&item.id)) {
                    self.mark_told(true, true);
                }
                Ok(self
                    .coordinator
                    .public_record_for(&self.parent_id, &record)
                    .await)
            }
            "wait" => {
                // `wait` looks up one id. A second id is not a repeat of the first reply.
                let ids = agent_ids(&arguments)?;
                if self.coordinator.in_lead_graph(&self.parent_id) {
                    return Ok(json!({
                        "ok": true,
                        "handoff": true,
                        "message": "Orchestrate graph manages this wave. Stop calling tools and return now."
                    }));
                }
                let mut records = Vec::with_capacity(ids.len());
                for id in &ids {
                    records.push(
                        self.coordinator
                            .wait(&self.parent_id, id)
                            .await
                            .map_err(invalid)?,
                    );
                }
                let all_records = self.coordinator.list(&self.parent_id).await;
                let all_terminal =
                    !all_records.is_empty() && all_records.iter().all(|item| item.state.terminal());
                let all_waited = all_terminal
                    && all_records
                        .iter()
                        .all(|item| records.iter().any(|waited| waited.id == item.id));
                self.mark_told(true, all_waited);
                if records.len() == 1 {
                    return Ok(self
                        .coordinator
                        .public_record_for(&self.parent_id, &records[0])
                        .await);
                }
                Ok(json!({
                    "agents": self
                        .coordinator
                        .public_records_for(&self.parent_id, &records)
                        .await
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
                self.reset_told();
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
            super::swarm::parse_brief_with(brief, policy).map_err(invalid)
        })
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

fn explicit_id(arguments: &Value) -> Option<&str> {
    ["id", "task_id", "agent_id"].into_iter().find_map(|key| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    })
}

/// Resolve `id` or `ids` for wait. Accepts a JSON array string when models stringify it.
fn call_id(arguments: &Value) -> Result<&str, ToolInvokeError> {
    explicit_id(arguments)
        .or_else(|| {
            arguments
                .get("label")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .ok_or_else(|| invalid("status, wait, cancel, and resume need `id` or `ids`"))
}

fn agent_ids(arguments: &Value) -> Result<Vec<String>, ToolInvokeError> {
    let single = explicit_id(arguments);
    let Some(raw) = arguments.get("ids") else {
        return Ok(vec![call_id(arguments)?.to_string()]);
    };
    let values = match raw {
        Value::Array(items) => items.clone(),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => return Err(invalid("ids must be an array of agent ids")),
        },
        _ => return Err(invalid("ids must be an array of agent ids")),
    };
    if values.is_empty() {
        if let Some(id) = single {
            return Ok(vec![id.to_string()]);
        }
        return Err(invalid("wait requires one to sixteen agent ids"));
    }
    if values.len() > 16 {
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
    if let Some(id) = single
        && !ids.iter().any(|item| item == id)
    {
        return Err(invalid("use id or ids, not both"));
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
            "prompt": {
                "type": "string",
                "minLength": 1,
                "maxLength": 16384,
                "description": "The task for this child. Required on spawn unless `objective` is set."
            },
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
                        "prompt": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 16384,
                            "description": "The task for this child. Required unless `objective` is set."
                        }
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
            "description": "Task ids, spawn ids, or labels this task waits on. Each entry must name a task in this run or in this spawn. Use an empty array when dependency is independent."
        },
        "worktree": {
            "type": "string",
            "maxLength": 64,
            "description": "Workspace mode for an implementer. On a singular spawn, set this field. On a tasks spawn, set it on each task; a task that omits it uses the top-level worktree. Omit or use \"shared\" to edit the current workspace with no auto-commit. Use a feature slug (e.g. \"auth\") so tasks for one feature share one harn/<slug> worktree. Use \"isolated\" for a dedicated harn/<task_id> worktree."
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
    async fn orchestrate_schema_accepts_a_short_spawn() {
        let coordinator = AgentCoordinator::new(std::env::temp_dir());
        let limits = crate::config::SwarmLimits {
            max_parallel_agents: 16,
            ..crate::config::SwarmLimits::default()
        };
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
            .unwrap_or_else(|| panic!("task required"));
        assert_eq!(task_required, &vec![json!("label")]);
        assert!(!task_required.iter().any(|item| item == "role"));
        let role_description = schema["properties"]["role"]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("role description"));
        assert!(role_description.contains(
            "Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
        ));
        assert!(role_description.contains("Explorer is read-only: read, ls, and grep."));
        assert!(schema.get("allOf").is_none());
        assert!(schema.get("oneOf").is_none());
        assert_eq!(schema["type"], "object");
        let description = spec.description.unwrap_or_else(|| panic!("description"));
        assert!(description.contains("`label`, `role`, and `prompt`"));
        assert!(!description.contains("brief is required"));
        assert_eq!(
            schema["properties"]["tasks"]["items"]["required"],
            json!(["label"])
        );
        let scope = schema["properties"]["scope"]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("scope description"));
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
        assert!(orchestrate.contains("Spawn a child for workspace, shell, or web work."));
        assert!(orchestrate.contains("Client MCP tools stay on this lead. Call them yourself."));
        assert!(orchestrate.contains("A child has no desk tools."));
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
            .unwrap_or_else(|| panic!("enum"));
        assert!(actions.iter().any(|item| item == "graph"));
        let value = tool
            .call(json!({"action": "graph"}))
            .await
            .unwrap_or_else(|error| panic!("graph: {error:?}"));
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
        let tasks = spawn_tasks(&arguments, 16).unwrap_or_else(|error| panic!("spawn: {error:?}"));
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
            .map_or_else(|error| error, |_| panic!("wait"));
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
        let runtime = TurnPlugin::for_runtime(&plugin, "aa").unwrap_or_else(|| panic!("runtime"));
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
            agent_ids(&json!({"id": "agent-1"})).unwrap_or_else(|error| panic!("id: {error:?}")),
            vec!["agent-1".to_string()]
        );
        assert_eq!(
            agent_ids(&json!({"ids": ["a", "b", "c"]}))
                .unwrap_or_else(|error| panic!("ids: {error:?}")),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(
            agent_ids(&json!({"ids": "[\"a\", \"b\"]"}))
                .unwrap_or_else(|error| panic!("ids string: {error:?}")),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(agent_ids(&json!({})).is_err());
        assert!(agent_ids(&json!({"id": "a", "ids": ["b"]})).is_err());
    }

    #[test]
    fn wait_handles_strict_schema_fields_alongside_ids() {
        let with_label = agent_ids(&json!({
            "action": "wait",
            "id": "",
            "label": "wait",
            "ids": ["a", "b"]
        }));
        assert_eq!(
            with_label.ok(),
            Some(vec!["a".to_string(), "b".to_string()])
        );

        let with_overlap = agent_ids(&json!({
            "action": "wait",
            "id": "a",
            "label": "wait",
            "ids": ["a", "b"]
        }));
        assert_eq!(
            with_overlap.ok(),
            Some(vec!["a".to_string(), "b".to_string()])
        );

        let empty_ids = agent_ids(&json!({
            "action": "wait",
            "id": "a",
            "ids": []
        }));
        assert_eq!(empty_ids.ok(), Some(vec!["a".to_string()]));
    }

    #[test]
    fn spawn_accepts_tasks_as_a_json_string() {
        let tasks = r#"[{"label":"project-survey","role":"explorer","objective":"Identify the project.","context":"Read README and name the project.","scope":["README"],"output_format":"Markdown","definition_of_done":"The report names the project.","dependency":"independent","depends_on":[]}]"#;
        let briefs = swarm_briefs(
            &json!({"action": "spawn", "tasks": tasks}),
            16,
            &harn_lua::PolicySpec::default(),
        )
        .unwrap_or_else(|error| panic!("stringified tasks: {error:?}"));
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].label, "project-survey");
        assert_eq!(briefs[0].scope, vec!["README".to_string()]);
        let err = swarm_briefs(
            &json!({"action": "spawn", "tasks": "not-json"}),
            16,
            &harn_lua::PolicySpec::default(),
        )
        .map_or_else(|error| error, |_| panic!("prose tasks"));
        assert!(err.to_string().contains("tasks must be an array"));
    }

    #[test]
    fn a_task_without_worktree_uses_the_top_level_worktree() {
        let task = json!({
            "label": "api",
            "role": "implementer",
            "objective": "Add the route.",
            "context": "The route is missing.",
            "scope": ["src"],
            "output_format": "Markdown",
            "definition_of_done": "The route exists.",
            "dependency": "independent",
            "depends_on": []
        });
        let briefs = swarm_briefs(
            &json!({"action": "spawn", "worktree": "auth", "tasks": [task.clone()]}),
            16,
            &harn_lua::PolicySpec::default(),
        )
        .unwrap_or_else(|error| panic!("inherited worktree: {error:?}"));
        assert_eq!(
            briefs[0].worktree,
            crate::plugins::agents::swarm::WorktreeMode::Named("auth".to_string())
        );
        let mut own = task;
        own["worktree"] = json!("isolated");
        let briefs = swarm_briefs(
            &json!({"action": "spawn", "worktree": "auth", "tasks": [own]}),
            16,
            &harn_lua::PolicySpec::default(),
        )
        .unwrap_or_else(|error| panic!("task worktree: {error:?}"));
        assert_eq!(
            briefs[0].worktree,
            crate::plugins::agents::swarm::WorktreeMode::Isolated
        );
        let description = agents_description(16, true);
        assert!(
            description.contains("A task that omits `worktree` uses the top-level `worktree`.")
        );
    }

    fn completed_record(
        parent_id: &str,
        id: &str,
        label: &str,
    ) -> super::super::coordinator::AgentRecord {
        super::super::coordinator::AgentRecord {
            id: id.to_string(),
            parent_id: parent_id.to_string(),
            child_id: format!("child-{id}"),
            label: label.to_string(),
            profile: AgentProfile::Generic,
            state: super::super::coordinator::AgentState::Completed,
            run_number: 1,
            current_step: "completed".to_string(),
            result: "done".to_string(),
            error: String::new(),
            created_at: "1".to_string(),
            updated_at: "1".to_string(),
            delivered: false,
        }
    }

    struct QuietCompleter;

    impl crate::turns::Completer for QuietCompleter {
        fn complete<'a>(
            &'a self,
            _request: crate::turns::CompletionRequest<'a>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async {
                Ok(crate::turns::ModelReply {
                    text: "ok".to_string(),
                    usage: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn orchestrate_wait_status_and_list_include_task_status_branch_and_merged() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("harn-agents-status-{stamp}"));
        let _ = std::fs::remove_dir_all(&root);
        let coordinator = AgentCoordinator::new(root.clone());
        coordinator
            .configure(
                crate::config::CoordinationMode::Orchestrate,
                crate::config::SwarmLimits::default(),
                root.clone(),
            )
            .await;

        let parent = "parent";
        let mut run = super::super::swarm::new_run("run-1".to_string(), "fix it");
        let impl_brief = super::super::swarm::parse_brief(&json!({
            "label": "Implement fixes",
            "role": "implementer",
            "objective": "Fix it.",
            "context": "Use the known task facts.",
            "scope": ["."],
            "output_format": "Diff",
            "definition_of_done": "Tests pass"
        }))
        .unwrap_or_else(|error| panic!("impl brief: {error:?}"));
        let mut impl_task = super::super::swarm::new_task("task-impl".to_string(), impl_brief);
        impl_task.status = super::super::swarm::TaskStatus::AwaitingVerify;
        impl_task.agent_id = "agent-impl".to_string();
        impl_task.branch = "harn/task-impl".to_string();

        let rev_brief = super::super::swarm::parse_brief(&json!({
            "label": "Review fixes",
            "role": "reviewer",
            "objective": "Review it.",
            "context": "Use the known task facts.",
            "scope": ["."],
            "output_format": "Verdict",
            "definition_of_done": "Verdict posted"
        }))
        .unwrap_or_else(|error| panic!("rev brief: {error:?}"));
        let mut rev_task = super::super::swarm::new_task("task-rev".to_string(), rev_brief);
        rev_task.status = super::super::swarm::TaskStatus::Verified;
        rev_task.agent_id = "agent-rev".to_string();

        run.tasks.push(impl_task);
        run.tasks.push(rev_task);
        let dir = super::super::swarm::run_dir(&root, parent, "run-1");
        super::super::swarm::save_run(&dir, &run)
            .unwrap_or_else(|error| panic!("save run: {error:?}"));
        super::super::swarm::set_open_run(&root, parent, "run-1")
            .unwrap_or_else(|error| panic!("set open run: {error:?}"));
        super::super::coordinator::seed_records_for_test(
            &root,
            parent,
            &[
                completed_record(parent, "agent-impl", "Implement fixes"),
                completed_record(parent, "agent-rev", "Review fixes"),
            ],
        )
        .unwrap_or_else(|error| panic!("seed records: {error:?}"));

        let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
        let waited = tool
            .call(json!({"action": "wait", "id": "agent-impl"}))
            .await
            .unwrap_or_else(|error| panic!("wait: {error:?}"));
        assert_eq!(waited["task_status"], "awaiting_verify");
        assert_eq!(waited["branch"], "harn/task-impl");
        assert_eq!(waited["merged"], false);

        let rev_status = tool
            .call(json!({"action": "status", "id": "agent-rev"}))
            .await
            .unwrap_or_else(|error| panic!("status rev: {error:?}"));
        assert!(rev_status.get("finished").is_none(), "{rev_status}");
        assert_eq!(rev_status["task_status"], "verified");
        assert_eq!(rev_status["branch"], "");
        assert_eq!(rev_status["merged"], false);

        let impl_status = tool
            .call(json!({"action": "status", "id": "agent-impl"}))
            .await
            .unwrap_or_else(|error| panic!("status impl: {error:?}"));
        assert!(impl_status.get("finished").is_none(), "{impl_status}");
        assert_eq!(impl_status["task_status"], "awaiting_verify");
        assert_eq!(impl_status["branch"], "harn/task-impl");
        assert_eq!(impl_status["merged"], false);

        let repeat_status = tool
            .call(json!({"action": "status", "id": "agent-impl"}))
            .await
            .unwrap_or_else(|error| panic!("repeat status: {error:?}"));
        assert_eq!(repeat_status["finished"], true);

        run.merged.push("harn/task-impl".to_string());
        super::super::swarm::save_run(&dir, &run)
            .unwrap_or_else(|error| panic!("save merged: {error:?}"));

        let list_tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
        let listed = list_tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list: {error:?}"));
        let items = listed.as_array().unwrap_or_else(|| panic!("list array"));
        assert_eq!(items.len(), 2);
        let listed_impl = items
            .iter()
            .find(|item| item["id"] == "agent-impl")
            .unwrap_or_else(|| panic!("listed impl"));
        assert_eq!(listed_impl["task_status"], "awaiting_verify");
        assert_eq!(listed_impl["branch"], "harn/task-impl");
        assert_eq!(listed_impl["merged"], true);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn lead_graph_wait_returns_handoff_without_blocking() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("harn-agents-handoff-{stamp}"));
        let _ = std::fs::remove_dir_all(&root);
        let coordinator = AgentCoordinator::new(root.clone());
        coordinator
            .configure(
                crate::config::CoordinationMode::Orchestrate,
                crate::config::SwarmLimits::default(),
                root.clone(),
            )
            .await;
        let parent = "parent";
        let mut running = completed_record(parent, "agent-run", "Implement");
        running.state = super::super::coordinator::AgentState::Running;
        running.result.clear();
        super::super::coordinator::seed_records_for_test(&root, parent, &[running])
            .unwrap_or_else(|error| panic!("seed: {error:?}"));
        let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());

        let guard = coordinator.enter_lead_graph(parent);
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(300),
            tool.call(json!({"action": "wait", "id": "agent-run"})),
        )
        .await
        .unwrap_or_else(|error| panic!("wait must not block: {error:?}"))
        .unwrap_or_else(|error| panic!("wait: {error:?}"));
        assert_eq!(waited["handoff"], true);
        assert_eq!(waited["ok"], true);
        let listed = tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list: {error:?}"));
        assert!(listed.is_array(), "{listed}");
        assert_eq!(listed[0]["id"], "agent-run");
        let status = tool
            .call(json!({"action": "status", "id": "agent-run"}))
            .await
            .unwrap_or_else(|error| panic!("status: {error:?}"));
        assert_eq!(status["id"], "agent-run");
        drop(guard);

        super::super::coordinator::seed_records_for_test(
            &root,
            parent,
            &[completed_record(parent, "agent-run", "Implement")],
        )
        .unwrap_or_else(|error| panic!("seed done: {error:?}"));
        let finished = tool
            .call(json!({"action": "wait", "id": "agent-run"}))
            .await
            .unwrap_or_else(|error| panic!("blocking wait: {error:?}"));
        assert_eq!(finished["id"], "agent-run");
        assert!(finished.get("handoff").is_none(), "{finished}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn review_brief(label: &str, role: &str) -> Value {
        json!({
            "label": label,
            "role": role,
            "objective": "Review the crate.",
            "context": "Review the crate and end with a verdict.",
            "scope": ["."],
            "output_format": "findings",
            "definition_of_done": "the review ends with a verdict",
            "dependency": "independent",
            "depends_on": []
        })
    }

    #[tokio::test]
    async fn status_reports_a_task_that_has_not_started() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("harn-agents-pending-status-{stamp}"));
        let _ = std::fs::remove_dir_all(&root);
        let coordinator = AgentCoordinator::new(root.clone());
        coordinator
            .configure(
                crate::config::CoordinationMode::Orchestrate,
                crate::config::SwarmLimits::default(),
                root.clone(),
            )
            .await;
        let parent = "parent";
        let mut run = super::super::swarm::new_run("run-1".to_string(), "review");
        let brief = super::super::swarm::parse_brief(&review_brief("queued-review", "reviewer"))
            .unwrap_or_else(|error| panic!("brief: {error:?}"));
        run.tasks
            .push(super::super::swarm::new_task("task-q".to_string(), brief));
        super::super::swarm::save_run(&super::super::swarm::run_dir(&root, parent, "run-1"), &run)
            .unwrap_or_else(|error| panic!("save run: {error:?}"));
        super::super::swarm::set_open_run(&root, parent, "run-1")
            .unwrap_or_else(|error| panic!("set open run: {error:?}"));
        let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
        for id in ["task-q", "queued-review"] {
            let status = tool
                .call(json!({"action": "status", "id": id}))
                .await
                .unwrap_or_else(|error| panic!("status {id}: {error:?}"));
            assert_eq!(status["task_id"], "task-q", "{status}");
            assert_eq!(status["task_status"], "pending", "{status}");
        }
        assert!(
            tool.call(json!({"action": "status", "id": "nobody"}))
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_closed_review_refuses_another_read_only_spawn() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("harn-agents-review-closed-{stamp}"));
        let workspace = root.join("repo");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&workspace).unwrap_or_else(|error| panic!("repo: {error:?}"));
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .unwrap_or_else(|error| panic!("git init: {error:?}"));
        assert!(git.success());
        let coordinator = AgentCoordinator::new(root.clone());
        coordinator
            .configure(
                crate::config::CoordinationMode::Orchestrate,
                crate::config::SwarmLimits::default(),
                workspace.clone(),
            )
            .await;
        let parent = "parent";
        let mut run = super::super::swarm::new_run("run-1".to_string(), "review");
        let brief = super::super::swarm::parse_brief(&review_brief("runtime-review", "reviewer"))
            .unwrap_or_else(|error| panic!("brief: {error:?}"));
        let mut task = super::super::swarm::new_task("task-rev".to_string(), brief);
        task.status = super::super::swarm::TaskStatus::Verified;
        task.result = "found a defect\nverdict: reject".to_string();
        run.tasks.push(task);
        run.status = super::super::swarm::RunStatus::Done;
        let dir = super::super::swarm::run_dir(&root, parent, "run-1");
        super::super::swarm::save_run(&dir, &run)
            .unwrap_or_else(|error| panic!("save run: {error:?}"));
        super::super::swarm::set_open_run(&root, parent, "run-1")
            .unwrap_or_else(|error| panic!("set open run: {error:?}"));
        coordinator
            .close_review_wave(parent, &["task-rev".to_string()])
            .await;
        assert!(coordinator.review_closed(parent));

        let tool = AgentsTool::new(Arc::clone(&coordinator), parent.to_string());
        let refused = tool
            .call(json!({
                "action": "spawn",
                "tasks": [review_brief("second-review", "reviewer")]
            }))
            .await
            .unwrap_or_else(|error| panic!("structured refusal: {error:?}"));
        assert_eq!(refused["ok"], false);
        assert_eq!(
            refused["error"],
            "The review wave is complete. Answer the user from the wave results."
        );

        let mut implementer = review_brief("fix-review", "implementer");
        implementer["dependency"] = json!("dependent");
        implementer["depends_on"] = json!(["task-held"]);
        let mut held = run.clone();
        let held_brief =
            super::super::swarm::parse_brief(&review_brief("held-write", "implementer"))
                .unwrap_or_else(|error| panic!("held brief: {error:?}"));
        let mut held_task = super::super::swarm::new_task("task-held".to_string(), held_brief);
        held_task.status = super::super::swarm::TaskStatus::AwaitingVerify;
        held.tasks.push(held_task);
        super::super::swarm::save_run(&dir, &held)
            .unwrap_or_else(|error| panic!("held run: {error:?}"));
        let spawned = tool
            .call(json!({
                "action": "spawn",
                "tasks": [implementer]
            }))
            .await
            .unwrap_or_else(|error| panic!("implementer spawn: {error:?}"));
        assert!(spawned["agents"].is_array(), "{spawned}");
        assert!(!coordinator.review_closed(parent));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn spawn_and_resume_reset_told_guard() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("harn-agents-reset-ws-{stamp}"));
        let sessions = std::env::temp_dir().join(format!("harn-agents-reset-sess-{stamp}"));
        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&sessions);
        std::fs::create_dir_all(&workspace).unwrap_or_else(|error| panic!("ws: {error:?}"));
        std::fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
        let workspace = workspace
            .canonicalize()
            .unwrap_or_else(|error| panic!("ws path: {error:?}"));

        let coordinator = AgentCoordinator::new(sessions.clone());
        coordinator
            .configure(
                crate::config::CoordinationMode::Single,
                crate::config::SwarmLimits::default(),
                workspace.clone(),
            )
            .await;
        let initial =
            crate::plugins::sessions::Conversation::disk(&sessions, &workspace.to_string_lossy());
        let manager = Arc::new(
            crate::turns::ConversationManager::new(crate::turns::ConversationManagerConfig {
                root: sessions.clone(),
                cwd: workspace.to_string_lossy().into_owned(),
                completer: Arc::new(QuietCompleter),
                plugins: Vec::new(),
                model: Arc::new(std::sync::Mutex::new(String::new())),
                thinking: Arc::new(std::sync::Mutex::new(String::new())),
                initial: Some(Arc::new(std::sync::Mutex::new(initial))),
                approval_policy: Arc::new(crate::turns::ApprovalPolicy::safe(&workspace)),
                agent_coordinator: Some(Arc::clone(&coordinator)),
                max_tool_rounds: 4,
                tool_loop_rounds: 4,
                host_bins: harn_sandbox::HostBins::none(),
                shell_host: false,
                context_windows: crate::turns::ContextWindows::new(),
                coordination: crate::config::CoordinationMode::Single,
                swarm: crate::config::SwarmLimits::default(),
                delegate_client: false,
            })
            .await
            .unwrap_or_else(|error| panic!("manager: {error:?}")),
        );
        coordinator.set_manager(Arc::downgrade(&manager)).await;
        let hub = manager
            .create_with_client(
                crate::plugins::sessions::ConversationVisibility::User,
                crate::plugins::sessions::ConversationOrigin::User,
                Some(workspace.clone()),
                crate::turns::ClientOffer::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("parent: {error:?}"));
        let tool = AgentsTool::new(Arc::clone(&coordinator), hub.conversation_id());

        let first = tool
            .call(json!({
                "action": "spawn",
                "label": "first",
                "profile": "explorer",
                "prompt": "Check files."
            }))
            .await
            .unwrap_or_else(|error| panic!("spawn first: {error:?}"));
        let first_id = first["agents"][0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("first id"))
            .to_string();

        let listed = tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list 1: {error:?}"));
        assert!(listed.is_array(), "{listed}");
        let repeat = tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list 2: {error:?}"));
        assert_eq!(repeat["finished"], true);

        tool.call(json!({
            "action": "spawn",
            "label": "second",
            "profile": "explorer",
            "prompt": "Check more."
        }))
        .await
        .unwrap_or_else(|error| panic!("spawn second: {error:?}"));
        assert!(!tool.told.load(Ordering::Acquire));
        let after_spawn = tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list after spawn: {error:?}"));
        assert!(after_spawn.is_array(), "{after_spawn}");

        let repeat_again = tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list repeat again: {error:?}"));
        assert_eq!(repeat_again["finished"], true);

        tool.call(json!({
            "action": "resume",
            "id": first_id,
            "prompt": "Check again."
        }))
        .await
        .unwrap_or_else(|error| panic!("resume: {error:?}"));
        assert!(!tool.told.load(Ordering::Acquire));
        let after_resume = tool
            .call(json!({"action": "list"}))
            .await
            .unwrap_or_else(|error| panic!("list after resume: {error:?}"));
        assert!(after_resume.is_array(), "{after_resume}");

        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&sessions);
    }
}
