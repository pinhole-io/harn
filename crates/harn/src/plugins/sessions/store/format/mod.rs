//! Jsonl line types for one session file.
//!
//! The names follow pi. The message body is harn's. Pi cannot read the file.

use std::sync::Arc;

use base64::Engine;
use harn_protocol::v1;
use serde::{Deserialize, Serialize};

mod body;
mod line;

#[cfg(test)]
use body::body_from_message;
use line::json_image;
pub(super) use line::{
    activated_line, cancelled_line, entry_from_line, header_from_line, non_empty,
    pending_from_line, proto_image, valid_store_id,
};
#[cfg(test)]
use line::{allowed_media_type, matches_media_type, stored_image};
pub(crate) use line::{encode_cwd, estimate_tokens};

pub(crate) const SESSION_VERSION: u32 = 3;
pub(crate) const MAX_SESSION_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const MAX_STORE_ID_BYTES: usize = 128;
pub(crate) const KEEP_RECENT_TOKENS: u32 = 20_000;
const MAX_STORED_IMAGE_COUNT: usize = 4;
const MAX_STORED_IMAGE_BYTES: usize = 900 * 1024;
const MAX_STORED_IMAGE_PIXELS: usize = 16_000_000;

/// Image bytes stored with a user message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredImage {
    pub(crate) data: Arc<[u8]>,
    pub(crate) media_type: String,
    pub(crate) filename: String,
}

/// Visibility controls whether a conversation appears in normal listings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConversationVisibility {
    User,
    Internal,
}

impl ConversationVisibility {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Internal => "internal",
        }
    }

    pub(crate) fn parse(value: &str) -> Self {
        match value {
            "internal" => Self::Internal,
            _ => Self::User,
        }
    }
}

/// Origin identifies how a visible conversation started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConversationOrigin {
    User,
    Dispatcher,
}

impl ConversationOrigin {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Dispatcher => "dispatcher",
        }
    }

    pub(crate) fn parse(value: &str) -> Self {
        match value {
            "dispatcher" => Self::Dispatcher,
            _ => Self::User,
        }
    }
}

/// One stored conversation entry. The header is not an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) parent_id: Option<String>,
    pub(crate) timestamp: String,
    pub(crate) body: Body,
}

/// Payload of one [`Entry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// Text from the caller.
    User {
        /// Transcript text shown to the user.
        text: String,
        /// Model history text when it differs from [`Self::User::text`] (skill body).
        model_text: Option<String>,
        images: Vec<StoredImage>,
        /// Client command that wrote this entry. Empty on older files.
        command_id: String,
    },
    /// Final model reply. `reasoning` is for the client, not the next request.
    Assistant {
        text: String,
        model: Option<String>,
        thinking: Option<String>,
        reasoning: Option<String>,
        prompt_tokens: Option<u32>,
        cached_tokens: Option<u32>,
        /// Client command that wrote this entry. Empty on older files.
        command_id: String,
    },
    /// One tool notice. The model projection skips this body.
    Tool {
        name: String,
        phase: String,
        ok: bool,
        error: String,
        arguments: String,
        /// Client command that wrote this entry. Empty on older files.
        command_id: String,
        /// One id for the call, the result, and a block. Empty on older files.
        call_id: String,
        /// Tool return value. Empty on a call, a block, and older files.
        result: String,
    },
    /// The model selected for later turns.
    Model { model: String },
    /// The thinking level selected for later turns.
    Thinking { level: String },
    /// A summary that replaces older context.
    Compaction {
        summary: String,
        first_kept_id: String,
        tokens_before: u32,
    },
    /// A branch navigation marker, optionally carrying a summary.
    Branch { from_id: String, summary: String },
    /// A turn that stopped before a reply. The model projection skips this body.
    Failure { text: String, command_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Header {
    pub(super) version: u32,
    pub(super) id: String,
    pub(super) timestamp: String,
    pub(super) cwd: String,
    pub(super) parent_session: Option<String>,
    pub(super) visibility: ConversationVisibility,
    pub(super) origin: ConversationOrigin,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum JsonLine {
    Session {
        version: u32,
        id: String,
        timestamp: String,
        cwd: String,
        #[serde(
            rename = "parentSession",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        parent_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        visibility: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    Message {
        id: String,
        #[serde(rename = "parentId")]
        parent_id: Option<String>,
        timestamp: String,
        message: JsonMessage,
    },
    ModelChange {
        id: String,
        #[serde(rename = "parentId")]
        parent_id: Option<String>,
        timestamp: String,
        model: String,
    },
    ThinkingLevelChange {
        id: String,
        #[serde(rename = "parentId")]
        parent_id: Option<String>,
        timestamp: String,
        #[serde(rename = "thinkingLevel")]
        thinking_level: String,
    },
    Compaction {
        id: String,
        #[serde(rename = "parentId")]
        parent_id: Option<String>,
        timestamp: String,
        summary: String,
        #[serde(rename = "firstKeptEntryId")]
        first_kept_entry_id: String,
        #[serde(rename = "tokensBefore")]
        tokens_before: u32,
    },
    BranchSummary {
        id: String,
        #[serde(rename = "parentId")]
        parent_id: Option<String>,
        timestamp: String,
        #[serde(rename = "fromId")]
        from_id: String,
        summary: String,
    },
    PromptPending {
        id: String,
        timestamp: String,
        #[serde(rename = "commandId")]
        command_id: String,
        mode: String,
        #[serde(
            rename = "targetCommandId",
            default,
            skip_serializing_if = "String::is_empty"
        )]
        target_command_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<JsonImage>,
    },
    PromptActivated {
        id: String,
        timestamp: String,
        #[serde(rename = "commandId")]
        command_id: String,
    },
    PromptCancelled {
        id: String,
        timestamp: String,
        #[serde(rename = "commandId")]
        command_id: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub(super) enum JsonMessage {
    User {
        text: String,
        #[serde(default, rename = "modelText", skip_serializing_if = "Option::is_none")]
        model_text: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<JsonImage>,
        #[serde(
            default,
            rename = "commandId",
            skip_serializing_if = "String::is_empty"
        )]
        command_id: String,
    },
    Assistant {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<String>,
        #[serde(
            default,
            rename = "promptTokens",
            skip_serializing_if = "Option::is_none"
        )]
        prompt_tokens: Option<u32>,
        #[serde(
            default,
            rename = "cachedTokens",
            skip_serializing_if = "Option::is_none"
        )]
        cached_tokens: Option<u32>,
        #[serde(
            default,
            rename = "commandId",
            skip_serializing_if = "String::is_empty"
        )]
        command_id: String,
    },
    Tool {
        name: String,
        phase: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        error: String,
        arguments: String,
        #[serde(
            default,
            rename = "commandId",
            skip_serializing_if = "String::is_empty"
        )]
        command_id: String,
        #[serde(default, rename = "callId", skip_serializing_if = "String::is_empty")]
        call_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        result: String,
    },
    Error {
        text: String,
        #[serde(
            default,
            rename = "commandId",
            skip_serializing_if = "String::is_empty"
        )]
        command_id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct JsonImage {
    data: String,
    #[serde(rename = "mediaType")]
    media_type: String,
    filename: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredPending {
    pub(crate) command_id: String,
    pub(crate) mode: String,
    pub(crate) target_command_id: String,
    pub(crate) text: String,
    pub(crate) images: Vec<StoredImage>,
}

impl Header {
    pub(super) fn to_line(&self) -> JsonLine {
        JsonLine::Session {
            version: self.version,
            id: self.id.clone(),
            timestamp: self.timestamp.clone(),
            cwd: self.cwd.clone(),
            parent_session: self.parent_session.clone(),
            visibility: Some(self.visibility.as_str().to_string()),
            origin: Some(self.origin.as_str().to_string()),
        }
    }
}

pub(super) fn pending_line(id: &str, pending: &StoredPending, timestamp: &str) -> JsonLine {
    JsonLine::PromptPending {
        id: id.to_string(),
        timestamp: timestamp.to_string(),
        command_id: pending.command_id.clone(),
        mode: pending.mode.clone(),
        target_command_id: pending.target_command_id.clone(),
        text: pending.text.clone(),
        images: pending.images.iter().map(json_image).collect(),
    }
}

#[cfg(test)]
mod tests;
