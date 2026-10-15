use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;

use super::store::{Conversation, Session};
use crate::server::state::AppState;
use crate::turns::{PluginRouter, SessionHandle, TurnPlugin};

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

    fn from_session(session: Conversation) -> Self {
        Self {
            session: Arc::new(Mutex::new({
                let mut session = session;
                session.defer_disk();
                session
            })),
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
            axum::routing::get(move || super::route::session_view(Arc::clone(&session))),
        );
        router
    }
}
