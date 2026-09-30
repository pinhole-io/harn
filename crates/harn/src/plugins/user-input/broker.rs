use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use harn_protocol::v1;
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

use super::question::{
    ApprovalDecision, ApprovalScope, InputAnswer, InputKind, InputQuestion, valid_answer, valid_id,
};
use crate::turns::{InputPiece, PieceLane, StreamPiece};

const MAX_PENDING_INPUTS: usize = 64;
const INVALID_INPUT: &str = "invalid input";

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

    pub(crate) async fn is_waiting(&self) -> bool {
        self.state.lock().await.active.is_some()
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
                InputQuestion::Text { .. }
                | InputQuestion::Boolean { .. }
                | InputQuestion::Approval { .. } => Vec::new(),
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
            Some(v1::answer_input::Answer::Approval(value))
                if pending.kind == InputKind::Approval =>
            {
                let decision = match v1::ApprovalDecision::try_from(value.decision).ok() {
                    Some(v1::ApprovalDecision::Allow) => ApprovalDecision::Allow,
                    Some(v1::ApprovalDecision::Deny) => ApprovalDecision::Deny,
                    _ => return Err(InputAnswerError::Invalid),
                };
                let scope = match v1::ApprovalScope::try_from(value.scope).ok() {
                    Some(v1::ApprovalScope::Once) => ApprovalScope::Once,
                    Some(v1::ApprovalScope::Session) => ApprovalScope::Session,
                    Some(v1::ApprovalScope::Project) => ApprovalScope::Project,
                    _ => return Err(InputAnswerError::Invalid),
                };
                InputAnswer::Approval { decision, scope }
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
                | v1::answer_input::Answer::Select(_)
                | v1::answer_input::Answer::Approval(_),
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
