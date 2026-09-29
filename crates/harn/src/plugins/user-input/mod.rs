//! Model-driven questions answered by an attached client.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use harn_protocol::v1;
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

use crate::turns::{InputPiece, PieceLane, StreamPiece, TurnPlugin};

const ID: &str = "user-input";
const MAX_PROMPT_BYTES: usize = 16 * 1024;
const MAX_ANSWER_BYTES: usize = 16 * 1024;
const MAX_OPTION_COUNT: usize = 64;
const MAX_OPTION_BYTES: usize = 128;
const MAX_PENDING_INPUTS: usize = 64;
const INPUT_CANCELLED: &str = "input cancelled";
const INPUT_UNAVAILABLE: &str = "input unavailable";
const INVALID_INPUT: &str = "invalid input";

/// Built-in plugin that lets the model ask the attached client a question.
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
    fn id(&self) -> &'static str {
        ID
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
                        "enum": ["text", "boolean", "select"]
                    },
                    "default": {"type": "boolean"},
                    "options": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "value": {"type": "string"},
                                "label": {"type": "string"}
                            },
                            "required": ["value", "label"]
                        }
                    }
                },
                "required": ["prompt", "kind"]
            }),
        )
        .with_description(
            "Ask the user one bounded text, boolean, or single-choice question and wait for the answer.",
        )
    }

    fn context_policy(&self) -> ToolContextPolicy {
        ToolContextPolicy::Inline
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let question = parse_question(&arguments)
            .map_err(|message| ToolInvokeError::handler(message, Some("plugin".to_string())))?;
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

/// One validated question that can cross the event boundary.
#[derive(Clone, Debug)]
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
}

#[derive(Clone, Debug)]
pub(crate) struct InputOption {
    value: String,
    label: String,
}

impl InputQuestion {
    fn request(&self, command_id: &str, request_id: &str) -> v1::InputRequest {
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
        };
        v1::InputRequest {
            command_id: command_id.to_string(),
            request_id: request_id.to_string(),
            prompt: self.prompt().to_string(),
            question: Some(question),
        }
    }

    fn prompt(&self) -> &str {
        match self {
            Self::Text { prompt } | Self::Boolean { prompt, .. } | Self::Select { prompt, .. } => {
                prompt
            }
        }
    }

    fn answer_kind(&self) -> InputKind {
        match self {
            Self::Text { .. } => InputKind::Text,
            Self::Boolean { .. } => InputKind::Boolean,
            Self::Select { .. } => InputKind::Select,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    Text,
    Boolean,
    Select,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputAnswer {
    Text(String),
    Boolean(bool),
    Select(String),
}

struct PendingInput {
    kind: InputKind,
    options: Vec<String>,
    request: v1::InputRequest,
    sender: oneshot::Sender<Result<InputAnswer, InputWaitError>>,
}

struct BrokerState {
    command_id: Option<String>,
    cancel: Option<CancellationToken>,
    lane: Option<Arc<PieceLane>>,
    pending: HashMap<String, PendingInput>,
    queue: VecDeque<String>,
    active: Option<String>,
}

/// In-memory bridge between an `ask_user` tool and an attached client.
pub(crate) struct InputBroker {
    next_id: AtomicU64,
    state: Mutex<BrokerState>,
}

impl InputBroker {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            state: Mutex::new(BrokerState {
                command_id: None,
                cancel: None,
                lane: None,
                pending: HashMap::new(),
                queue: VecDeque::new(),
                active: None,
            }),
        }
    }

    pub(crate) async fn begin_turn(&self, command_id: &str, cancel: CancellationToken) {
        let mut state = self.state.lock().await;
        state.command_id = Some(command_id.to_string());
        state.cancel = Some(cancel);
        state.pending.clear();
        state.queue.clear();
        state.active = None;
    }

    pub(crate) async fn install_lane(&self, lane: Arc<PieceLane>) {
        self.state.lock().await.lane = Some(lane);
    }

    pub(crate) async fn clear_lane(&self) {
        self.state.lock().await.lane = None;
    }

    pub(crate) async fn end_turn(&self) {
        let mut state = self.state.lock().await;
        for (_, pending) in state.pending.drain() {
            let _ = pending.sender.send(Err(InputWaitError::Cancelled));
        }
        state.queue.clear();
        state.active = None;
        state.command_id = None;
        state.cancel = None;
        state.lane = None;
    }

    pub(crate) async fn request(
        &self,
        question: InputQuestion,
    ) -> Result<InputAnswer, InputWaitError> {
        let request_id = self.next_request_id();
        let (receiver, cancel) = {
            let mut state = self.state.lock().await;
            let Some(command_id) = state.command_id.clone() else {
                return Err(InputWaitError::Unavailable);
            };
            if state.lane.is_none() {
                return Err(InputWaitError::Unavailable);
            }
            let Some(cancel) = state.cancel.clone() else {
                return Err(InputWaitError::Unavailable);
            };
            if state.pending.len() >= MAX_PENDING_INPUTS {
                return Err(InputWaitError::Unavailable);
            }
            let (sender, receiver) = oneshot::channel();
            let options = match &question {
                InputQuestion::Select { options, .. } => {
                    options.iter().map(|option| option.value.clone()).collect()
                }
                InputQuestion::Text { .. } | InputQuestion::Boolean { .. } => Vec::new(),
            };
            let request = question.request(&command_id, &request_id);
            state.pending.insert(
                request_id.clone(),
                PendingInput {
                    kind: question.answer_kind(),
                    options,
                    request,
                    sender,
                },
            );
            state.queue.push_back(request_id.clone());
            publish_next(&mut state);
            (receiver, cancel)
        };
        tokio::select! {
            result = receiver => match result {
                Ok(result) => result,
                Err(_) => Err(InputWaitError::Cancelled),
            },
            () = cancel.cancelled() => {
                self.remove_pending(&request_id).await;
                Err(InputWaitError::Cancelled)
            }
        }
    }

    pub(crate) async fn answer(
        &self,
        command_id: &str,
        request_id: &str,
        answer: Option<v1::answer_input::Answer>,
    ) -> Result<(), InputAnswerError> {
        if !valid_id(request_id) {
            return Err(InputAnswerError::Invalid);
        }
        let mut state = self.state.lock().await;
        if state.command_id.as_deref() != Some(command_id) {
            return Err(InputAnswerError::WrongTurn);
        }
        if state.active.as_deref() != Some(request_id) {
            return Err(InputAnswerError::Unknown);
        }
        let Some(pending) = state.pending.get(request_id) else {
            return Err(InputAnswerError::Unknown);
        };
        let answer = match answer.as_ref() {
            Some(v1::answer_input::Answer::Text(value))
                if pending.kind == InputKind::Text && valid_answer(value) =>
            {
                InputAnswer::Text(value.clone())
            }
            Some(v1::answer_input::Answer::Boolean(value))
                if pending.kind == InputKind::Boolean =>
            {
                InputAnswer::Boolean(*value)
            }
            Some(v1::answer_input::Answer::Select(value))
                if pending.kind == InputKind::Select
                    && valid_answer(value)
                    && pending.options.iter().any(|item| item == value) =>
            {
                InputAnswer::Select(value.clone())
            }
            Some(v1::answer_input::Answer::Cancelled(_)) => {
                let pending = state
                    .pending
                    .remove(request_id)
                    .ok_or(InputAnswerError::Unknown)?;
                finish_active(&mut state, request_id);
                let _ = pending.sender.send(Err(InputWaitError::Cancelled));
                return Ok(());
            }
            Some(
                v1::answer_input::Answer::Text(_)
                | v1::answer_input::Answer::Boolean(_)
                | v1::answer_input::Answer::Select(_),
            )
            | None => {
                return Err(InputAnswerError::Invalid);
            }
        };
        let pending = state
            .pending
            .remove(request_id)
            .ok_or(InputAnswerError::Unknown)?;
        finish_active(&mut state, request_id);
        let _ = pending.sender.send(Ok(answer));
        Ok(())
    }

    async fn remove_pending(&self, request_id: &str) {
        let mut state = self.state.lock().await;
        state.pending.remove(request_id);
        state.queue.retain(|queued| queued != request_id);
        if state.active.as_deref() == Some(request_id) {
            state.active = None;
            if !state
                .cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                publish_next(&mut state);
            }
        }
    }

    fn next_request_id(&self) -> String {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("input-{}-{id}", std::process::id())
    }
}

fn finish_active(state: &mut BrokerState, request_id: &str) {
    if state.active.as_deref() != Some(request_id) {
        return;
    }
    state.active = None;
    let _ = state.queue.pop_front();
    publish_next(state);
}

fn publish_next(state: &mut BrokerState) {
    if state.active.is_some() {
        return;
    }
    let Some(request_id) = state.queue.front() else {
        return;
    };
    let Some(pending) = state.pending.get(request_id) else {
        let _ = state.queue.pop_front();
        publish_next(state);
        return;
    };
    let Some(lane) = state.lane.as_ref() else {
        return;
    };
    state.active = Some(request_id.clone());
    lane.push(StreamPiece::Input(InputPiece {
        request: pending.request.clone(),
    }));
}

impl InputAnswerError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Invalid => INVALID_INPUT,
            Self::Unknown => "unknown input request",
            Self::WrongTurn => "turn in progress",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputWaitError {
    Cancelled,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputAnswerError {
    Invalid,
    Unknown,
    WrongTurn,
}

fn parse_question(arguments: &serde_json::Value) -> Result<InputQuestion, &'static str> {
    let object = arguments.as_object().ok_or(INVALID_INPUT)?;
    let prompt = object
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .ok_or(INVALID_INPUT)?;
    valid_text(prompt, MAX_PROMPT_BYTES)?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or(INVALID_INPUT)?;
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
        _ => Err(INVALID_INPUT),
    }
}

fn parse_options(value: Option<&serde_json::Value>) -> Result<Vec<InputOption>, &'static str> {
    let values = value
        .and_then(serde_json::Value::as_array)
        .ok_or(INVALID_INPUT)?;
    if values.is_empty() || values.len() > MAX_OPTION_COUNT {
        return Err(INVALID_INPUT);
    }
    let mut seen = Vec::with_capacity(values.len());
    let mut options = Vec::with_capacity(values.len());
    for item in values {
        let object = item.as_object().ok_or(INVALID_INPUT)?;
        let value = object
            .get("value")
            .and_then(serde_json::Value::as_str)
            .ok_or(INVALID_INPUT)?;
        let label = object
            .get("label")
            .and_then(serde_json::Value::as_str)
            .ok_or(INVALID_INPUT)?;
        valid_text(value, MAX_OPTION_BYTES)?;
        valid_text(label, MAX_OPTION_BYTES)?;
        if seen.iter().any(|item| item == value) {
            return Err(INVALID_INPUT);
        }
        seen.push(value.to_string());
        options.push(InputOption {
            value: value.to_string(),
            label: label.to_string(),
        });
    }
    Ok(options)
}

fn valid_text(value: &str, max_bytes: usize) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > max_bytes
        || value.as_bytes().contains(&0)
        || value.chars().any(char::is_control)
    {
        return Err(INVALID_INPUT);
    }
    Ok(())
}

fn valid_answer(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ANSWER_BYTES
        && !value.as_bytes().contains(&0)
        && !value.chars().any(char::is_control)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.chars().any(|character| {
            character.is_whitespace() || character.is_control() || character == '/'
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harn_protocol::v1;
    use tokio_util::sync::CancellationToken;

    use crate::turns::{InputPiece, PieceLane, StreamPiece};

    use super::{InputAnswer, InputAnswerError, InputBroker, InputQuestion, parse_question};

    fn joined<T>(result: Result<T, tokio::task::JoinError>) -> T {
        match result {
            Ok(value) => value,
            Err(err) => panic!("task failed: {err}"),
        }
    }

    #[test]
    fn parses_each_question_kind() {
        assert!(matches!(
            parse_question(&serde_json::json!({"prompt": "Name", "kind": "text"})),
            Ok(InputQuestion::Text { .. })
        ));
        assert!(matches!(
            parse_question(&serde_json::json!({
                "prompt": "Continue?",
                "kind": "boolean",
                "default": true
            })),
            Ok(InputQuestion::Boolean { default: true, .. })
        ));
        assert!(matches!(
            parse_question(&serde_json::json!({
                "prompt": "Color",
                "kind": "select",
                "options": [{"value": "red", "label": "Red"}]
            })),
            Ok(InputQuestion::Select { .. })
        ));
    }

    #[test]
    fn rejects_invalid_options() {
        assert!(
            parse_question(&serde_json::json!({
                "prompt": "Color",
                "kind": "select",
                "options": [
                    {"value": "red", "label": "Red"},
                    {"value": "red", "label": "Again"}
                ]
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn answer_releases_the_waiting_tool() {
        let broker = Arc::new(InputBroker::new());
        let cancel = CancellationToken::new();
        let lane = Arc::new(PieceLane::new());
        broker.begin_turn("turn-1", cancel).await;
        broker.install_lane(Arc::clone(&lane)).await;
        let waiting = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker
                    .request(InputQuestion::Text {
                        prompt: "Name".to_string(),
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;
        let request_id = match lane.take().as_slice() {
            [StreamPiece::Input(InputPiece { request })] => request.request_id.clone(),
            _ => panic!("missing input request"),
        };
        match broker
            .answer(
                "turn-1",
                &request_id,
                Some(v1::answer_input::Answer::Text("Ada".to_string())),
            )
            .await
        {
            Ok(()) => {}
            Err(err) => panic!("answer: {err:?}"),
        }
        assert_eq!(
            joined(waiting.await),
            Ok(InputAnswer::Text("Ada".to_string()))
        );
    }

    #[tokio::test]
    async fn multiple_requests_are_published_in_fifo_order() {
        let broker = Arc::new(InputBroker::new());
        let cancel = CancellationToken::new();
        let lane = Arc::new(PieceLane::new());
        broker.begin_turn("turn-1", cancel).await;
        broker.install_lane(Arc::clone(&lane)).await;

        let first = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker
                    .request(InputQuestion::Text {
                        prompt: "First".to_string(),
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;
        let second = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker
                    .request(InputQuestion::Boolean {
                        prompt: "Second".to_string(),
                        default: false,
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;

        let first_id = match lane.take().as_slice() {
            [StreamPiece::Input(InputPiece { request })] => request.request_id.clone(),
            _ => panic!("missing first input request"),
        };

        match broker
            .answer(
                "turn-1",
                &first_id,
                Some(v1::answer_input::Answer::Text("Ada".to_string())),
            )
            .await
        {
            Ok(()) => {}
            Err(err) => panic!("first answer: {err:?}"),
        }

        let second_id = match lane.take().as_slice() {
            [StreamPiece::Input(InputPiece { request })] => {
                assert_eq!(request.prompt, "Second");
                request.request_id.clone()
            }
            _ => panic!("missing second input request"),
        };
        match broker
            .answer(
                "turn-1",
                &second_id,
                Some(v1::answer_input::Answer::Boolean(true)),
            )
            .await
        {
            Ok(()) => {}
            Err(err) => panic!("second answer: {err:?}"),
        }

        assert_eq!(
            joined(first.await),
            Ok(InputAnswer::Text("Ada".to_string()))
        );
        assert_eq!(joined(second.await), Ok(InputAnswer::Boolean(true)));
    }

    #[tokio::test]
    async fn invalid_answer_does_not_consume_the_request() {
        let broker = Arc::new(InputBroker::new());
        let cancel = CancellationToken::new();
        let lane = Arc::new(PieceLane::new());
        broker.begin_turn("turn-1", cancel).await;
        broker.install_lane(Arc::clone(&lane)).await;
        let waiting = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker
                    .request(InputQuestion::Select {
                        prompt: "Color".to_string(),
                        options: vec![super::InputOption {
                            value: "red".to_string(),
                            label: "Red".to_string(),
                        }],
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;
        let request_id = match lane.take().as_slice() {
            [StreamPiece::Input(InputPiece { request })] => request.request_id.clone(),
            _ => panic!("missing input request"),
        };
        assert_eq!(
            broker
                .answer(
                    "turn-1",
                    &request_id,
                    Some(v1::answer_input::Answer::Text("red".to_string())),
                )
                .await,
            Err(InputAnswerError::Invalid)
        );
        match broker
            .answer(
                "turn-1",
                &request_id,
                Some(v1::answer_input::Answer::Select("red".to_string())),
            )
            .await
        {
            Ok(()) => {}
            Err(err) => panic!("answer: {err:?}"),
        }
        assert_eq!(
            joined(waiting.await),
            Ok(InputAnswer::Select("red".to_string()))
        );
    }

    #[tokio::test]
    async fn cancellation_releases_the_waiting_tool() {
        let broker = Arc::new(InputBroker::new());
        let cancel = CancellationToken::new();
        let lane = Arc::new(PieceLane::new());
        broker.begin_turn("turn-1", cancel.clone()).await;
        broker.install_lane(lane).await;
        let waiting = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker
                    .request(InputQuestion::Text {
                        prompt: "Name".to_string(),
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;
        cancel.cancel();
        assert_eq!(joined(waiting.await), Err(super::InputWaitError::Cancelled));
    }
}
