use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};

use super::coordinator::DispatcherCoordinator;
use super::job::{DispatchRequest, MAX_DELAY_MS, valid_id};
use crate::turns::{
    PluginRouter, PluginSpec, PluginTool, RuntimePluginContext, StartedRuntime, TurnError,
    TurnPlugin,
};

pub(crate) const ID: &str = "dispatcher";
const SPEC: PluginSpec = PluginSpec::new(
    ID,
    "Run a prompt now or on a schedule in a new conversation.",
);

pub(crate) struct Dispatcher {
    coordinator: Arc<DispatcherCoordinator>,
}

impl Dispatcher {
    pub(crate) fn new(coordinator: Arc<DispatcherCoordinator>) -> Self {
        Self { coordinator }
    }

    pub(super) fn tools_for(&self, dispatcher_origin: bool) -> Vec<Arc<dyn Tool>> {
        if dispatcher_origin {
            vec![Arc::new(SchedulesTool {
                coordinator: Arc::clone(&self.coordinator),
            })]
        } else {
            vec![
                Arc::new(DispatchTool {
                    coordinator: Arc::clone(&self.coordinator),
                }),
                Arc::new(SchedulesTool {
                    coordinator: Arc::clone(&self.coordinator),
                }),
            ]
        }
    }
}

impl TurnPlugin for Dispatcher {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a RuntimePluginContext,
    ) -> Pin<Box<dyn Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>> {
        let coordinator = Arc::clone(&self.coordinator);
        let conversation_id = context.parent_id.clone();
        Box::pin(async move {
            let dispatcher_origin = tokio::task::spawn_blocking(move || {
                coordinator.conversation_is_dispatcher(&conversation_id)
            })
            .await
            .unwrap_or(true);
            if dispatcher_origin {
                Ok(StartedRuntime::Replace(Arc::new(SchedulesOnly {
                    coordinator: Arc::clone(&self.coordinator),
                })))
            } else {
                Ok(StartedRuntime::Keep)
            }
        })
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.tools_for(false)
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        registrations(self.tools())
    }

    fn routes(&self) -> PluginRouter {
        super::route::router(Arc::clone(&self.coordinator))
    }
}

struct SchedulesOnly {
    coordinator: Arc<DispatcherCoordinator>,
}

impl TurnPlugin for SchedulesOnly {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(SchedulesTool {
            coordinator: Arc::clone(&self.coordinator),
        })]
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        registrations(self.tools())
    }
}

fn registrations(tools: Vec<Arc<dyn Tool>>) -> Vec<PluginTool> {
    tools
        .into_iter()
        .map(|tool| {
            let name = tool.spec().name;
            let mut registration = PluginTool::new(tool);
            registration.approval_resource = Some(Arc::new(approval_resource));
            registration.skip_approvals_allowed = false;
            if name == "dispatch" {
                registration.audit_result = Some(Arc::new(|_request, result| result.clone()));
            }
            registration
        })
        .collect()
}

fn approval_resource(arguments: &Value) -> String {
    match arguments.get("id").and_then(Value::as_str) {
        Some(id) if valid_id(id) => format!("dispatcher://{id}"),
        _ => "dispatcher://schedule".to_string(),
    }
}

struct DispatchTool {
    coordinator: Arc<DispatcherCoordinator>,
}

#[async_trait]
impl Tool for DispatchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "dispatch".to_string(),
            description: Some(DISPATCH_DESCRIPTION.to_string()),
            static_tool: false,
            parameters_schema: dispatch_schema(),
        }
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let request = tool_request(arguments)?;
        let view = self
            .coordinator
            .dispatch_from_tool(request)
            .await
            .map_err(|error| invalid(error.message()))?;
        serde_json::to_value(view).map_err(|_| invalid("dispatch result unavailable"))
    }
}

const MAX_WAKE_AT_BYTES: usize = 64;

/// Map the tool fields onto a [`DispatchRequest`]. The tool takes `wake_at` in place of `wake_at_ms`.
fn tool_request(arguments: Value) -> Result<DispatchRequest, ToolInvokeError> {
    let Value::Object(mut fields) = arguments else {
        return Err(invalid("invalid dispatch input"));
    };
    if fields.contains_key("wake_at_ms") {
        return Err(invalid("use delay_ms or wake_at in place of wake_at_ms"));
    }
    let wake_at = fields.remove("wake_at");
    let mut request: DispatchRequest = serde_json::from_value(Value::Object(fields))
        .map_err(|_| invalid("invalid dispatch input"))?;
    request.wake_at_ms = match wake_at {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(parse_wake_at(&text)?),
        Some(_) => return Err(invalid("invalid wake_at")),
    };
    Ok(request)
}

fn parse_wake_at(text: &str) -> Result<u64, ToolInvokeError> {
    let refused = || invalid("wake_at must be an RFC 3339 time with an offset");
    if text.len() > MAX_WAKE_AT_BYTES {
        return Err(refused());
    }
    let at: jiff::Timestamp = text.parse().map_err(|_| refused())?;
    u64::try_from(at.as_millisecond()).map_err(|_| refused())
}

struct SchedulesTool {
    coordinator: Arc<DispatcherCoordinator>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleRequest {
    action: String,
    id: Option<String>,
}

#[async_trait]
impl Tool for SchedulesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "schedules".to_string(),
            description: Some(
                "List, pause, resume, or cancel durable dispatcher schedules. \
list rejects id. pause, resume, and cancel require the dispatch id."
                    .to_string(),
            ),
            static_tool: false,
            parameters_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "pause", "resume", "cancel"]
                    },
                    "id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "Dispatch id. Required for pause, resume, and cancel. Rejected by list."
                    }
                },
                "required": ["action"]
            }),
        }
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let request: ScheduleRequest =
            serde_json::from_value(arguments).map_err(|_| invalid("invalid schedule input"))?;
        match request.action.as_str() {
            "list" => {
                if request.id.is_some() {
                    return Err(invalid("list does not accept an id"));
                }
                let schedules = self
                    .coordinator
                    .list()
                    .await
                    .map_err(|error| invalid(error.message()))?;
                Ok(json!({"schedules": schedules}))
            }
            "pause" | "resume" | "cancel" => {
                let id = request
                    .id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| invalid("schedule id is required"))?;
                let view = match request.action.as_str() {
                    "pause" => self.coordinator.pause(id).await,
                    "resume" => self.coordinator.resume(id).await,
                    "cancel" => self.coordinator.cancel(id).await,
                    _ => return Err(invalid("unknown schedule action")),
                }
                .map_err(|error| invalid(error.message()))?;
                serde_json::to_value(view).map_err(|_| invalid("schedule result unavailable"))
            }
            _ => Err(invalid("unknown schedule action")),
        }
    }
}

const DISPATCH_DESCRIPTION: &str = "\
Start a request in a new conversation now or on a durable schedule. \
Use one stable id for idempotency. That id is the schedule id for the schedules tool. \
Omit interval_ms and rrule for one run. Send one of them for a repeat, never both. \
An interval requires max_runs or until_ms. timezone is valid only with rrule. \
When the user names a delay, such as in one minute, set delay_ms. \
When the user names a clock time, set wake_at in RFC 3339 with a UTC offset. \
Omit delay_ms, wake_at, interval_ms, and rrule to start one run now. \
Set only delay_ms or only wake_at for one run later. \
Set delay_ms or wake_at with interval_ms or rrule to start the repeat at that time. \
A one-shot that starts now returns after that conversation finishes.";

fn dispatch_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "id": {
                "type": "string",
                "minLength": 1,
                "maxLength": 128,
                "description": "Stable idempotency id. Also the schedules tool id."
            },
            "name": {"type": ["string", "null"], "maxLength": 128},
            "prompt": {"type": "string", "minLength": 1, "maxLength": 16384},
            "delay_ms": {
                "type": ["integer", "null"],
                "minimum": 1,
                "maximum": MAX_DELAY_MS,
                "description": "Delay from now in milliseconds. Use 60000 for one minute. With interval_ms or rrule, this sets the first run of the repeat. Do not combine with wake_at."
            },
            "wake_at": {
                "type": ["string", "null"],
                "maxLength": MAX_WAKE_AT_BYTES,
                "description": "Future start time in RFC 3339 with a UTC offset, such as 2027-01-15T09:00:00-08:00. With interval_ms or rrule, this is the first run of the repeat. Do not combine with delay_ms."
            },
            "interval_ms": {
                "type": ["integer", "null"],
                "minimum": 60000,
                "description": "Repeat interval. Requires max_runs or until_ms. Do not combine with rrule."
            },
            "max_runs": {
                "type": ["integer", "null"],
                "minimum": 1,
                "maximum": 10000,
                "description": "Maximum interval runs. Required for an interval when until_ms is omitted."
            },
            "until_ms": {
                "type": ["integer", "null"],
                "minimum": 0,
                "description": "Last interval start time in milliseconds. Required for an interval when max_runs is omitted."
            },
            "rrule": {
                "type": ["string", "null"],
                "maxLength": 4096,
                "description": "RFC 5545 recurrence. Do not combine with interval_ms."
            },
            "timezone": {
                "type": ["string", "null"],
                "maxLength": 128,
                "description": "Timezone for rrule only."
            }
        },
        "required": ["id", "prompt"]
    })
}

fn invalid(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("dispatcher".to_string()))
}

#[cfg(test)]
mod tests {
    use super::{DISPATCH_DESCRIPTION, dispatch_schema};

    #[test]
    fn dispatch_schema_states_omitted_and_combined_time_fields() {
        assert!(
            DISPATCH_DESCRIPTION
                .contains("Omit delay_ms, wake_at, interval_ms, and rrule to start one run now.")
        );
        assert!(DISPATCH_DESCRIPTION.contains(
            "Set delay_ms or wake_at with interval_ms or rrule to start the repeat at that time."
        ));
        let schema = dispatch_schema();
        for field in ["delay_ms", "wake_at"] {
            let text = schema["properties"][field]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(text.contains("With interval_ms or rrule"), "{field}");
        }
        assert!(schema["properties"].get("wake_at_ms").is_none());
    }
}
