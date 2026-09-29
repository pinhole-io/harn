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
pub(crate) use format::MAX_SESSION_BYTES;
pub(crate) use persistence::session_root;
pub(crate) use session::{AssistantDraft, Session, ToolDraft};
pub(crate) use tree::{ProjectedMessage, ProjectedRole, Projection};

#[cfg(test)]
pub(crate) use persistence::format_utc;

#[cfg(test)]
mod tests;
