//! ACP method handlers. Long work runs off the dispatch loop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, AuthenticateRequest, AuthenticateResponse, CancelNotification,
    ClientCapabilities, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, Implementation, InitializeRequest, InitializeResponse,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    LogoutRequest, LogoutResponse, McpCapabilities, NewSessionRequest, NewSessionResponse,
    PromptCapabilities, PromptRequest, PromptResponse, ResumeSessionRequest, ResumeSessionResponse,
    SessionCapabilities, SessionCloseCapabilities, SessionConfigOption, SessionDeleteCapabilities,
    SessionId, SessionInfo, SessionListCapabilities, SessionMode, SessionModeState,
    SessionNotification, SessionResumeCapabilities, SessionSystemPromptCapabilities, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse,
};
use agent_client_protocol::{Agent, Client, ConnectTo};
use harn_protocol::v1::{self, session_entry::Body};

use super::command;
use super::options::Choices;
use super::replay;
use super::turn;

mod serve_server;
mod session;

#[cfg(test)]
use serve_server::LastCallUsage;
pub use serve_server::serve;
#[cfg(test)]
use session::{client_system_prompt, last_call_usage};

struct Bridge {
    base_url: String,
    client: Mutex<ClientCapabilities>,
    choices: Choices,
    turns: Turns,
}

struct Turns {
    active: Mutex<HashMap<String, CancellationToken>>,
}

impl Turns {
    fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
        }
    }

    fn begin(&self, session: &str) -> CancellationToken {
        let token = CancellationToken::new();
        let Ok(mut active) = self.active.lock() else {
            return token;
        };
        if active.len() >= 128
            && !active.contains_key(session)
            && let Some(key) = active.keys().next().cloned()
            && let Some(old) = active.remove(&key)
        {
            old.cancel();
        }
        if let Some(old) = active.insert(session.to_string(), token.clone()) {
            old.cancel();
        }
        token
    }

    fn end(&self, session: &str, token: &CancellationToken) {
        let Ok(mut active) = self.active.lock() else {
            return;
        };
        if active.get(session).is_some_and(|current| current == token) {
            active.remove(session);
        }
    }

    fn cancel(&self, session: &str) {
        let token = self
            .active
            .lock()
            .ok()
            .and_then(|active| active.get(session).cloned());
        if let Some(token) = token {
            token.cancel();
        }
    }
}

enum AcpError {
    Message(&'static str),
    Detail(String),
    Client(crate::client::ClientError),
    Protocol(agent_client_protocol::Error),
}

fn acp_error(reason: &'static str) -> AcpError {
    AcpError::Message(reason)
}

fn ack_error(fallback: &'static str, error: &str) -> AcpError {
    if error.is_empty() {
        AcpError::Message(fallback)
    } else {
        AcpError::Detail(crate::fault::sanitize(error))
    }
}

fn log_acp(error: &AcpError) {
    match error {
        AcpError::Message(reason) => tracing::warn!(reason, "acp request failed"),
        AcpError::Detail(reason) => tracing::warn!(reason, "acp request failed"),
        AcpError::Client(err) => tracing::warn!(error = %err, "acp request failed"),
        AcpError::Protocol(err) => tracing::warn!(error = %err, "acp request failed"),
    }
}

fn protocol_error(error: AcpError) -> agent_client_protocol::Error {
    match error {
        AcpError::Message(reason) => agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INVALID_PARAMS,
            reason,
        ),
        AcpError::Detail(reason) => agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INVALID_PARAMS,
            reason,
        ),
        AcpError::Protocol(error) => error,
        AcpError::Client(error) => client_protocol_error(error),
    }
}

fn client_protocol_error(error: crate::client::ClientError) -> agent_client_protocol::Error {
    use crate::client::ClientError;

    let code = match &error {
        ClientError::Status {
            status: 400 | 409 | 422,
            ..
        }
        | ClientError::Url
        | ClientError::Meta => agent_client_protocol::ErrorCode::INVALID_PARAMS,
        ClientError::Status {
            status: 401 | 403, ..
        } => agent_client_protocol::ErrorCode::AUTH_REQUIRED,
        ClientError::Status { status: 404, .. } => {
            agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
        }
        _ => agent_client_protocol::ErrorCode::INTERNAL_ERROR,
    };
    agent_client_protocol::Error::new(code, crate::fault::safe_error(&error))
}

impl AcpError {
    #[cfg(test)]
    fn text(&self) -> String {
        match self {
            AcpError::Message(reason) => (*reason).to_string(),
            AcpError::Detail(reason) => reason.clone(),
            AcpError::Client(error) => error.to_string(),
            AcpError::Protocol(error) => error.message.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
