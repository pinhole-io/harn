use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};

use super::coordinator::{AgentCoordinator, AgentProfile, public_record};
use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{Hook, TurnError, TurnPlugin};

const AGENTS_DESCRIPTION: &str = "Manage durable background sub-agents. \
Use profile `explorer` for read-only investigation and `generic` for tasks \
that may use the parent's approved tools. Child agents cannot spawn agents \
or ask the user directly.";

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

impl TurnPlugin for Agents {
    fn id(&self) -> &'static str {
        "agents"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let Some(parent_id) = self.parent_id.clone() else {
            return Vec::new();
        };
        vec![Arc::new(AgentsTool {
            coordinator: Arc::clone(&self.coordinator),
            parent_id,
        })]
    }

    fn for_runtime(&self, parent_id: &str) -> Option<Arc<dyn TurnPlugin>> {
        Some(Arc::new(self.for_parent(parent_id)))
    }

    fn contribute_prompt(
        &self,
        _context: &PromptContext<'_>,
        slots: &mut PromptSlots,
    ) -> Result<(), &'static str> {
        let Some(parent_id) = &self.parent_id else {
            return Ok(());
        };
        if let Some(text) = self.coordinator.pending_result_prompt(parent_id) {
            slots.add(PromptSlot::DynamicPlugin, &text)?;
        }
        Ok(())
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
}

#[async_trait]
impl Tool for AgentsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agents".to_string(),
            description: Some(AGENTS_DESCRIPTION.to_string()),
            static_tool: false,
            parameters_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["spawn", "list", "status", "wait", "cancel", "resume"]
                    },
                    "id": {"type": "string", "maxLength": 128},
                    "label": {"type": "string", "maxLength": 32},
                    "profile": {"type": "string", "enum": ["explorer", "generic"]},
                    "prompt": {"type": "string", "minLength": 1, "maxLength": 16384}
                },
                "required": ["action"]
            }),
        }
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("action is required"))?;
        match action {
            "spawn" => {
                let label = required_string(&arguments, "label")?;
                let profile = required_string(&arguments, "profile").and_then(|value| {
                    AgentProfile::parse(value).ok_or_else(|| invalid("invalid profile"))
                })?;
                let prompt = required_string(&arguments, "prompt")?;
                let record = self
                    .coordinator
                    .start(&self.parent_id, label, profile, prompt)
                    .await
                    .map_err(invalid)?;
                Ok(public_record(&record))
            }
            "list" => {
                let records = self.coordinator.list(&self.parent_id).await;
                Ok(Value::Array(records.iter().map(public_record).collect()))
            }
            "status" => {
                let id = required_string(&arguments, "id")?;
                let record = self
                    .coordinator
                    .status(&self.parent_id, id)
                    .await
                    .map_err(invalid)?;
                Ok(public_record(&record))
            }
            "wait" => {
                let id = required_string(&arguments, "id")?;
                let record = self
                    .coordinator
                    .wait(&self.parent_id, id)
                    .await
                    .map_err(invalid)?;
                Ok(public_record(&record))
            }
            "cancel" => {
                let id = required_string(&arguments, "id")?;
                let record = self
                    .coordinator
                    .cancel(&self.parent_id, id)
                    .await
                    .map_err(invalid)?;
                Ok(public_record(&record))
            }
            "resume" => {
                let id = required_string(&arguments, "id")?;
                let prompt = required_string(&arguments, "prompt")?;
                let record = self
                    .coordinator
                    .resume(&self.parent_id, id, prompt)
                    .await
                    .map_err(invalid)?;
                serde_json::to_value(record).map_err(|_| invalid("agent result unavailable"))
            }
            _ => Err(invalid("unknown agent action")),
        }
    }
}

fn required_string<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolInvokeError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("required agent field is missing"))
}

fn invalid(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("agents".to_string()))
}
