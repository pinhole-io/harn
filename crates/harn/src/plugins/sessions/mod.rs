//! Persistent JSONL sessions.

mod plugin;
mod route;
mod store;

pub(crate) use plugin::Sessions;
pub(crate) use store::{
    AssistantDraft, Conversation, ConversationOrigin, ConversationSummary, ConversationVisibility,
    MAX_SESSION_BYTES, ProjectedMessage, ProjectedRole, Projection, SavedRole, Session,
    SessionError, StoredImage, StoredPending, ToolDraft, apply_pending_disk, session_root,
};
