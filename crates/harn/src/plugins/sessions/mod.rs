//! Persistent JSONL sessions.

mod store;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use harn_protocol::PROTOBUF_CONTENT_TYPE;
use prost::Message;

use crate::server::state::AppState;
use crate::turns::{PluginRouter, SessionHandle, TurnPlugin};

pub(crate) use store::{
    AssistantDraft, MAX_SESSION_BYTES, ProjectedMessage, ProjectedRole, Projection, Session,
    SessionError, ToolDraft, session_root,
};

/// The optional plugin that owns the active JSONL session.
pub(crate) struct Sessions {
    session: SessionHandle,
}

impl Sessions {
    /// Open the newest session for an explicit workspace and root.
    pub(crate) fn new(root: PathBuf, cwd: String) -> Self {
        Self::from_session(Session::resume(&root, &cwd))
    }

    /// Build an in-memory session for tests.
    #[cfg(test)]
    pub(crate) fn memory(cwd: &str) -> Self {
        Self::from_session(Session::memory(cwd))
    }

    fn from_session(session: Session) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
        }
    }
}

impl TurnPlugin for Sessions {
    fn id(&self) -> &'static str {
        "sessions"
    }

    fn session(&self) -> Option<SessionHandle> {
        Some(Arc::clone(&self.session))
    }

    fn routes(&self) -> PluginRouter {
        let session = Arc::clone(&self.session);
        let router: Router<AppState> = Router::new().route(
            "/v1/session",
            get(move || session_view(Arc::clone(&session))),
        );
        router
    }
}

async fn session_view(session: SessionHandle) -> Response {
    let guard = match session.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    (
        [(axum::http::header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE)],
        guard.snapshot().encode_to_vec(),
    )
        .into_response()
}
