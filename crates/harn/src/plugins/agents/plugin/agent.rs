use super::task_brief::{
    brief_fields, call_id, explicit_id, implied_action, merge_fields, required_string, spawn_tasks,
    swarm_briefs,
};
use super::*;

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
                            .any(|brief| brief.role == super::super::swarm::Role::Implementer)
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
                        Err(error) if error == super::super::swarm::CHUNK_SCOPE => {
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

pub(super) fn agent_ids(arguments: &Value) -> Result<Vec<String>, ToolInvokeError> {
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

pub(super) fn agents_parameters(orchestrate: bool, cap: usize) -> Value {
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

pub(super) fn finished_agents() -> Value {
    json!({
        "finished": true,
        "close_tools": true,
        "message": "The child agents have replied. Use the previous result. Do not call list, status, or log again."
    })
}
