use harn_protocol::v1;

const MAX_PROMPT_BYTES: usize = 16 * 1024;
pub(super) const MAX_ANSWER_BYTES: usize = 16 * 1024;
const MAX_OPTION_COUNT: usize = 64;
/// Machine key for a select choice. Keep short.
const MAX_OPTION_VALUE_BYTES: usize = 256;
/// Human label for a select choice. Models often write a short paragraph here.
const MAX_OPTION_LABEL_BYTES: usize = 4 * 1024;
const INVALID_PROMPT: &str = "prompt must be non-empty text of at most 16 KiB with no control characters except line breaks and tabs";
const INVALID_KIND: &str = "kind must be text, boolean, or select";
const INVALID_OPTIONS: &str = "select needs 1 to 64 options, each with value and label";
const INVALID_OPTION_VALUE: &str =
    "each option value must be a unique one-line string of at most 256 bytes";
const INVALID_OPTION_LABEL: &str = "each option label must be non-empty text of at most 4 KiB with no control characters except line breaks and tabs";

pub(crate) enum InputQuestion {
    Text {
        prompt: String,
    },
    Boolean {
        prompt: String,
        default: bool,
    },
    Select {
        prompt: String,
        options: Vec<InputOption>,
    },
    Approval {
        tool: String,
        resources: Vec<String>,
        detail: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct InputOption {
    pub(super) value: String,
    pub(super) label: String,
}

impl InputQuestion {
    pub(super) fn request(&self, command_id: &str, request_id: &str) -> v1::InputRequest {
        let question = match self {
            Self::Text { .. } => v1::input_request::Question::Text(v1::TextQuestion {}),
            Self::Boolean { default, .. } => {
                v1::input_request::Question::Boolean(v1::BooleanQuestion {
                    default_value: *default,
                })
            }
            Self::Select { options, .. } => {
                v1::input_request::Question::Select(v1::SelectQuestion {
                    options: options
                        .iter()
                        .map(|option| v1::InputOption {
                            value: option.value.clone(),
                            label: option.label.clone(),
                        })
                        .collect(),
                })
            }
            Self::Approval {
                tool,
                resources,
                detail,
            } => v1::input_request::Question::Approval(v1::ApprovalQuestion {
                tool: tool.clone(),
                resources: resources.clone(),
                detail: detail.clone(),
            }),
        };
        v1::InputRequest {
            command_id: command_id.to_string(),
            request_id: request_id.to_string(),
            prompt: self.prompt(),
            question: Some(question),
            agent_id: String::new(),
        }
    }

    pub(super) fn prompt(&self) -> String {
        match self {
            Self::Text { prompt } | Self::Boolean { prompt, .. } | Self::Select { prompt, .. } => {
                prompt.clone()
            }
            Self::Approval { tool, .. } => format!("Approve tool call: {tool}"),
        }
    }

    pub(super) fn answer_kind(&self) -> InputKind {
        match self {
            Self::Text { .. } => InputKind::Text,
            Self::Boolean { .. } => InputKind::Boolean,
            Self::Select { .. } => InputKind::Select,
            Self::Approval { .. } => InputKind::Approval,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputKind {
    Text,
    Boolean,
    Select,
    Approval,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputAnswer {
    Text(String),
    Boolean(bool),
    Select(String),
    Approval {
        decision: ApprovalDecision,
        scope: ApprovalScope,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalDecision {
    Allow,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalScope {
    Once,
    Session,
    Project,
}

pub(crate) fn parse_question(arguments: &serde_json::Value) -> Result<InputQuestion, &'static str> {
    let object = arguments
        .as_object()
        .ok_or("ask_user arguments must be an object")?;
    let prompt = object
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .filter(|prompt| valid_display_text(prompt, MAX_PROMPT_BYTES))
        .ok_or(INVALID_PROMPT)?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or(INVALID_KIND)?;
    match kind {
        "text" => Ok(InputQuestion::Text {
            prompt: prompt.to_string(),
        }),
        "boolean" => Ok(InputQuestion::Boolean {
            prompt: prompt.to_string(),
            default: object
                .get("default")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        }),
        "select" => Ok(InputQuestion::Select {
            prompt: prompt.to_string(),
            options: parse_options(object.get("options"))?,
        }),
        _ => Err(INVALID_KIND),
    }
}

fn parse_options(value: Option<&serde_json::Value>) -> Result<Vec<InputOption>, &'static str> {
    let values = value
        .and_then(serde_json::Value::as_array)
        .ok_or(INVALID_OPTIONS)?;
    if values.is_empty() || values.len() > MAX_OPTION_COUNT {
        return Err(INVALID_OPTIONS);
    }
    let mut seen = Vec::with_capacity(values.len());
    let mut options = Vec::with_capacity(values.len());
    for item in values {
        let object = item.as_object().ok_or(INVALID_OPTIONS)?;
        let value = object
            .get("value")
            .and_then(serde_json::Value::as_str)
            .filter(|value| valid_text(value, MAX_OPTION_VALUE_BYTES))
            .ok_or(INVALID_OPTION_VALUE)?;
        let label = object
            .get("label")
            .and_then(serde_json::Value::as_str)
            .filter(|label| valid_display_text(label, MAX_OPTION_LABEL_BYTES))
            .ok_or(INVALID_OPTION_LABEL)?;
        if seen.iter().any(|item| item == value) {
            return Err(INVALID_OPTION_VALUE);
        }
        seen.push(value.to_string());
        options.push(InputOption {
            value: value.to_string(),
            label: label.to_string(),
        });
    }
    Ok(options)
}

fn valid_text(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

/// Text the user reads. Models write paragraphs here, so line breaks and tabs pass.
fn valid_display_text(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && !value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

pub(crate) fn valid_answer(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ANSWER_BYTES
        && !value.as_bytes().contains(&0)
        && !value.chars().any(char::is_control)
}

pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.chars().any(|character| {
            character.is_whitespace() || character.is_control() || character == '/'
        })
}
