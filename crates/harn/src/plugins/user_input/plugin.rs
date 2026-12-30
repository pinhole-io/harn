use std::sync::Arc;

use super::broker::{InputBroker, InputWaitError};
use super::question::{InputAnswer, parse_question};
use crate::turns::{PluginSpec, StartedRuntime, TurnError, TurnPlugin};
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

const ID: &str = "user-input";
const SPEC: PluginSpec = PluginSpec::new(ID, "Ask the user a question and wait for the answer.");
const INPUT_CANCELLED: &str = "input cancelled";
const INPUT_UNAVAILABLE: &str = "input unavailable";

pub(crate) struct UserInput {
    broker: Arc<InputBroker>,
}

impl UserInput {
    /// Build the plugin with the broker owned by the active server.
    pub(crate) fn new(broker: Arc<InputBroker>) -> Self {
        Self { broker }
    }
}

impl TurnPlugin for UserInput {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a crate::turns::RuntimePluginContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>,
    > {
        Box::pin(async move {
            Ok(StartedRuntime::Replace(Arc::new(UserInput::new(
                Arc::clone(&context.input),
            ))))
        })
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(AskUser {
            broker: Arc::clone(&self.broker),
        })]
    }
}
struct AskUser {
    broker: Arc<InputBroker>,
}

#[async_trait::async_trait]
impl Tool for AskUser {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ask_user",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string"},
                    "kind": {
                        "type": "string",
                        "enum": ["text", "boolean", "select"],
                        "description": "Question kind. options is required for select only. default applies only to boolean."
                    },
                    "default": {
                        "type": "boolean",
                        "description": "Default for kind boolean only."
                    },
                    "options": {
                        "type": "array",
                        "description": "Choices for kind select only. Required when kind is select.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "value": {"type": "string"},
                                "label": {"type": "string"}
                            },
                            "required": ["value", "label"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["prompt", "kind"],
                "additionalProperties": false
            }),
        )
        .with_description(
            "Ask the user one bounded text, boolean, or single-choice question and wait for the answer. \
When the user asks you to let them decide during this turn, call this tool. \
Do not guess that answer or act on it before the user replies. \
options is required for select only. default is a boolean and applies only to boolean.",
        )
    }

    fn context_policy(&self) -> ToolContextPolicy {
        ToolContextPolicy::Inline
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        // A handler error ends the turn. Return a bad question so the model can fix it.
        let question = match parse_question(&arguments) {
            Ok(question) => question,
            Err(message) => return Ok(serde_json::json!({"ok": false, "error": message})),
        };
        match self.broker.request(question).await {
            Ok(InputAnswer::Text(value)) => Ok(serde_json::json!({
                "ok": true,
                "kind": "text",
                "value": value
            })),
            Ok(InputAnswer::Boolean(value)) => Ok(serde_json::json!({
                "ok": true,
                "kind": "boolean",
                "value": value
            })),
            Ok(InputAnswer::Select(value)) => Ok(serde_json::json!({
                "ok": true,
                "kind": "select",
                "value": value
            })),
            Ok(InputAnswer::Approval { .. }) => Err(ToolInvokeError::handler(
                INPUT_UNAVAILABLE,
                Some("plugin".to_string()),
            )),
            Err(InputWaitError::Cancelled) => Err(ToolInvokeError::handler(
                INPUT_CANCELLED,
                Some("plugin".to_string()),
            )),
            Err(InputWaitError::Unavailable) => Err(ToolInvokeError::handler(
                INPUT_UNAVAILABLE,
                Some("plugin".to_string()),
            )),
        }
    }
}
