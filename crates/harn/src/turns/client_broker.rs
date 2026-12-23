//! Bridge between a conversation tool and the attached editor.
//!
//! The tool publishes a `ClientRequest` on the turn lane and waits.
//! The editor answers with `ClientResponse`. A missing id, a late answer,
//! and an oversized body fail closed.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use harn_protocol::v1;
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

use super::stream::{ClientPiece, PieceLane, StreamPiece};

const MAX_PENDING: usize = 8;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);

struct Pending {
    sender: oneshot::Sender<ClientAnswer>,
}

struct BrokerState {
    command_id: Option<String>,
    cancel: Option<CancellationToken>,
    lane: Option<Arc<PieceLane>>,
    pending: HashMap<String, Pending>,
}

/// In-memory bridge for editor filesystem and terminal calls.
pub(crate) struct ClientBroker {
    next_id: AtomicU64,
    timeout: Duration,
    state: Mutex<BrokerState>,
}

/// One editor answer. `text` is already bounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClientAnswer {
    pub(crate) ok: bool,
    pub(crate) error: String,
    pub(crate) text: String,
    pub(crate) terminal_id: String,
    pub(crate) exit_code: i32,
    pub(crate) exited: bool,
}

/// Capabilities the editor offered, plus the opt-in from config.
#[derive(Clone)]
pub(crate) struct ClientSession {
    pub(crate) delegate: bool,
    pub(crate) fs_read: bool,
    pub(crate) fs_write: bool,
    pub(crate) terminal: bool,
    pub(crate) elicitation: bool,
    /// The host supplies memory. Harn's Porque plugin stays out of this conversation.
    pub(crate) external_host: bool,
    pub(crate) broker: Arc<ClientBroker>,
}

impl ClientSession {
    /// The editor can answer a text question with elicitation.
    pub(crate) fn offers_elicitation(&self) -> bool {
        self.elicitation
    }

    pub(crate) fn inactive(broker: Arc<ClientBroker>) -> Self {
        Self {
            delegate: false,
            fs_read: false,
            fs_write: false,
            terminal: false,
            elicitation: false,
            external_host: false,
            broker,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientWaitError {
    Cancelled,
    Unavailable,
    Timeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientAnswerError {
    Invalid,
    Unknown,
    WrongTurn,
    TooLarge,
}

impl ClientBroker {
    pub(crate) fn new() -> Self {
        Self::with_timeout(REQUEST_TIMEOUT)
    }

    pub(crate) fn with_timeout(timeout: Duration) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            timeout,
            state: Mutex::new(BrokerState {
                command_id: None,
                cancel: None,
                lane: None,
                pending: HashMap::new(),
            }),
        }
    }

    pub(crate) async fn begin_turn(&self, command_id: &str, cancel: CancellationToken) {
        let mut state = self.state.lock().await;
        state.command_id = Some(command_id.to_string());
        state.cancel = Some(cancel);
        state.pending.clear();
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
            let _ = pending.sender.send(ClientAnswer::failed("cancelled"));
        }
        state.command_id = None;
        state.cancel = None;
        state.lane = None;
    }

    pub(crate) async fn request(
        &self,
        request: v1::client_request::Request,
    ) -> Result<ClientAnswer, ClientWaitError> {
        let request_id = self.next_request_id();
        let (receiver, cancel) = {
            let mut state = self.state.lock().await;
            let Some(command_id) = state.command_id.clone() else {
                return Err(ClientWaitError::Unavailable);
            };
            let Some(lane) = state.lane.clone() else {
                return Err(ClientWaitError::Unavailable);
            };
            let Some(cancel) = state.cancel.clone() else {
                return Err(ClientWaitError::Unavailable);
            };
            if state.pending.len() >= MAX_PENDING {
                return Err(ClientWaitError::Unavailable);
            }
            let (sender, receiver) = oneshot::channel();
            let event = v1::ClientRequest {
                command_id,
                request_id: request_id.clone(),
                request: Some(request),
            };
            state.pending.insert(request_id.clone(), Pending { sender });
            lane.push(StreamPiece::Client(ClientPiece { request: event }));
            (receiver, cancel)
        };
        let wait = async {
            tokio::select! {
                result = receiver => match result {
                    Ok(answer) => Ok(answer),
                    Err(_) => Err(ClientWaitError::Cancelled),
                },
                () = cancel.cancelled() => Err(ClientWaitError::Cancelled),
            }
        };
        match tokio::time::timeout(self.timeout, wait).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(err)) => {
                self.drop_pending(&request_id).await;
                Err(err)
            }
            Err(_) => {
                self.drop_pending(&request_id).await;
                Err(ClientWaitError::Timeout)
            }
        }
    }

    pub(crate) async fn answer(
        &self,
        command_id: &str,
        response: &v1::ClientResponse,
    ) -> Result<(), ClientAnswerError> {
        if !valid_request_id(&response.request_id) {
            return Err(ClientAnswerError::Invalid);
        }
        if response.text.len() > MAX_TEXT_BYTES || response.error.len() > 512 {
            return Err(ClientAnswerError::TooLarge);
        }
        let mut state = self.state.lock().await;
        if state.command_id.as_deref() != Some(command_id) {
            return Err(ClientAnswerError::WrongTurn);
        }
        let Some(pending) = state.pending.remove(&response.request_id) else {
            return Err(ClientAnswerError::Unknown);
        };
        let answer = if response.ok {
            ClientAnswer {
                ok: true,
                error: String::new(),
                text: response.text.clone(),
                terminal_id: response.terminal_id.clone(),
                exit_code: response.exit_code,
                exited: response.exited,
            }
        } else {
            ClientAnswer::failed(if response.error.is_empty() {
                "editor request failed"
            } else {
                response.error.as_str()
            })
        };
        let _ = pending.sender.send(answer);
        Ok(())
    }

    async fn drop_pending(&self, request_id: &str) {
        let mut state = self.state.lock().await;
        if let Some(pending) = state.pending.remove(request_id) {
            let _ = pending.sender.send(ClientAnswer::failed("timed out"));
        }
    }

    fn next_request_id(&self) -> String {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("client-{}-{id}", std::process::id())
    }
}

impl ClientAnswer {
    pub(crate) fn failed(reason: &str) -> Self {
        Self {
            ok: false,
            error: reason.to_string(),
            text: String::new(),
            terminal_id: String::new(),
            exit_code: 0,
            exited: false,
        }
    }

    pub(crate) fn text(self) -> Result<String, String> {
        if self.ok {
            Ok(self.text)
        } else {
            Err(self.error)
        }
    }
}

impl ClientAnswerError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Invalid => "invalid client response",
            Self::Unknown => "unknown client request",
            Self::WrongTurn => "turn in progress",
            Self::TooLarge => "client response is too large",
        }
    }
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answer_rejects_an_unknown_id() {
        let broker = ClientBroker::new();
        let err = broker
            .answer(
                "turn",
                &v1::ClientResponse {
                    request_id: "client-1-1".to_string(),
                    ok: true,
                    error: String::new(),
                    text: String::new(),
                    terminal_id: String::new(),
                    exit_code: 0,
                    exited: false,
                },
            )
            .await;
        assert_eq!(err, Err(ClientAnswerError::WrongTurn));
    }

    #[tokio::test]
    async fn request_times_out_when_nobody_answers() {
        let broker = ClientBroker::with_timeout(Duration::from_millis(20));
        broker.begin_turn("turn", CancellationToken::new()).await;
        broker.install_lane(Arc::new(PieceLane::new())).await;
        let err = broker
            .request(v1::client_request::Request::FsRead(v1::ClientFsRead {
                path: "a.txt".to_string(),
                line: 1,
                limit: 1,
            }))
            .await;
        assert_eq!(err, Err(ClientWaitError::Timeout));
    }

    #[tokio::test]
    async fn answer_returns_the_matching_request() {
        let broker = Arc::new(ClientBroker::new());
        broker.begin_turn("turn", CancellationToken::new()).await;
        let lane = Arc::new(PieceLane::new());
        broker.install_lane(Arc::clone(&lane)).await;
        let waiting = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker
                    .request(v1::client_request::Request::FsRead(v1::ClientFsRead {
                        path: "a.txt".to_string(),
                        line: 1,
                        limit: 1,
                    }))
                    .await
            })
        };
        let request_id = wait_for_request(&lane).await;
        broker
            .answer(
                "turn",
                &v1::ClientResponse {
                    request_id,
                    ok: true,
                    error: String::new(),
                    text: "hello".to_string(),
                    terminal_id: String::new(),
                    exit_code: 0,
                    exited: false,
                },
            )
            .await
            .unwrap_or_else(|error| panic!("answer: {error:?}"));
        let answer = waiting
            .await
            .unwrap_or_else(|error| panic!("join: {error:?}"))
            .unwrap_or_else(|error| panic!("request: {error:?}"));
        assert_eq!(answer.text, "hello");
    }

    async fn wait_for_request(lane: &PieceLane) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            for piece in lane.take() {
                if let StreamPiece::Client(piece) = piece {
                    return piece.request.request_id;
                }
            }
            if tokio::time::Instant::now() > deadline {
                panic!("missing client request");
            }
            tokio::task::yield_now().await;
        }
    }
}
