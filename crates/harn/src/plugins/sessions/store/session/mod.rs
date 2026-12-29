use std::collections::HashMap;
#[cfg(test)]
use std::path::Path;
#[cfg(not(test))]
use std::path::Path;
use std::path::PathBuf;

use super::error::SessionError;
use super::format::{
    Body, ConversationOrigin, ConversationVisibility, Entry, Header, SESSION_VERSION, StoredImage,
    StoredPending, activated_line, cancelled_line, non_empty, pending_line,
};
use super::persistence::{entries_len, fresh_id, line_len, timestamp_now};

mod append_finish;
mod origin_saved;

#[derive(Clone)]
pub(super) enum Persist {
    Memory,
    Disk { root: PathBuf },
}

/// One saved transcript line.
pub(crate) struct SavedLine {
    pub role: SavedRole,
    pub text: String,
}

/// Who wrote a [`SavedLine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SavedRole {
    User,
    Assistant,
    Thinking,
    Tool,
}

impl SavedLine {
    fn user(text: String) -> Self {
        Self {
            role: SavedRole::User,
            text,
        }
    }

    fn assistant(text: String) -> Self {
        Self {
            role: SavedRole::Assistant,
            text,
        }
    }

    fn thinking(text: String) -> Self {
        Self {
            role: SavedRole::Thinking,
            text,
        }
    }

    fn tool(text: String) -> Self {
        Self {
            role: SavedRole::Tool,
            text,
        }
    }
}

/// One conversation tree.
pub(crate) struct Session {
    pub(super) header: Header,
    pub(super) entries: Vec<Entry>,
    pub(super) index: HashMap<String, usize>,
    pub(super) leaf_id: Option<String>,
    pub(super) file: Option<PathBuf>,
    pub(super) bytes: u64,
    pub(super) sealed: bool,
    pub(super) persist: Persist,
    pub(super) pending: Vec<(String, StoredPending)>,
    pub(super) defer_disk: bool,
    pub(super) disk_busy: bool,
    pub(super) pending_disk: Option<super::persistence::PendingDisk>,
}

/// Assistant fields stored on one reply entry.
pub(crate) struct AssistantDraft {
    pub(crate) text: String,
    pub(crate) model: String,
    pub(crate) thinking: String,
    pub(crate) reasoning: String,
    pub(crate) prompt_tokens: Option<u32>,
    pub(crate) cached_tokens: Option<u32>,
    pub(crate) command_id: String,
}

/// Tool fields stored on one tool entry.
pub(crate) struct ToolDraft {
    pub(crate) name: String,
    pub(crate) phase: String,
    pub(crate) ok: bool,
    pub(crate) error: String,
    pub(crate) arguments: String,
    pub(crate) command_id: String,
    pub(crate) call_id: String,
    pub(crate) result: String,
}

fn preview_text(text: &str) -> String {
    const MAX_PREVIEW_CHARS: usize = 160;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= MAX_PREVIEW_CHARS {
        return normalized;
    }
    let mut preview = normalized
        .chars()
        .take(MAX_PREVIEW_CHARS.saturating_sub(1))
        .collect::<String>();
    preview.push('…');
    preview
}
