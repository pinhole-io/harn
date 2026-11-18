//! Append-only jsonl sessions.
//!
//! One file is one conversation tree. The leaf path is the model context.
//! The file is created on the first user message.

mod error;
mod format;
mod persistence;
mod session;
mod tree;
mod wire;

pub(crate) use error::SessionError;
pub(crate) use format::{
    ConversationOrigin, ConversationVisibility, MAX_SESSION_BYTES, StoredImage, StoredPending,
};
pub(crate) use persistence::{ConversationSummary, apply_pending_disk, session_root};
pub(crate) use session::{AssistantDraft, SavedRole, Session, ToolDraft};

/// New vocabulary for the durable message tree.
pub(crate) type Conversation = Session;
pub(crate) use tree::{ProjectedMessage, ProjectedRole, Projection};

#[cfg(test)]
pub(crate) use persistence::format_utc;

#[cfg(test)]
mod tests;
