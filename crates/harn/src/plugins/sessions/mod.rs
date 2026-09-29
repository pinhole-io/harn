//! Persistent JSONL sessions.

mod plugin;
mod route;
mod store;

pub(crate) use plugin::Sessions;
pub(crate) use store::{
    AssistantDraft, MAX_SESSION_BYTES, ProjectedMessage, ProjectedRole, Projection, Session,
    SessionError, ToolDraft, session_root,
};
