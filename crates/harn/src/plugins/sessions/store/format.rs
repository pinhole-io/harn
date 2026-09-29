//! Jsonl line types for one session file.
//!
//! The names follow pi. The message body is harn's. Pi cannot read the file.

use serde::{Deserialize, Serialize};

pub(crate) const SESSION_VERSION: u32 = 2;
pub(crate) const MAX_SESSION_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const CONTEXT_WINDOW_TOKENS: u32 = 128_000;
pub(crate) const COMPACT_RESERVE_TOKENS: u32 = 16_384;
pub(crate) const KEEP_RECENT_TOKENS: u32 = 20_000;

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
    User { text: String },
    /// Final model reply. `reasoning` is for the client, not the next request.
    Assistant {
        text: String,
        model: Option<String>,
        thinking: Option<String>,
        reasoning: Option<String>,
        prompt_tokens: Option<u32>,
        cached_tokens: Option<u32>,
    },
    /// One tool notice. The model projection skips this body.
    Tool {
        name: String,
        phase: String,
        ok: bool,
        error: String,
        arguments: String,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Header {
    pub(super) version: u32,
    pub(super) id: String,
    pub(super) timestamp: String,
    pub(super) cwd: String,
    pub(super) parent_session: Option<String>,
    pub(super) visibility: ConversationVisibility,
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
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub(super) enum JsonMessage {
    User {
        text: String,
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
    },
    Tool {
        name: String,
        phase: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        error: String,
        arguments: String,
    },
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
        }
    }
}

impl Entry {
    pub(super) fn to_line(&self) -> JsonLine {
        let id = self.id.clone();
        let parent_id = self.parent_id.clone();
        let timestamp = self.timestamp.clone();
        match &self.body {
            Body::User { text } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::User { text: text.clone() },
            },
            Body::Assistant {
                text,
                model,
                thinking,
                reasoning,
                prompt_tokens,
                cached_tokens,
            } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::Assistant {
                    text: text.clone(),
                    model: model.clone(),
                    thinking: thinking.clone(),
                    reasoning: reasoning.clone(),
                    prompt_tokens: *prompt_tokens,
                    cached_tokens: *cached_tokens,
                },
            },
            Body::Tool {
                name,
                phase,
                ok,
                error,
                arguments,
            } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::Tool {
                    name: name.clone(),
                    phase: phase.clone(),
                    ok: *ok,
                    error: error.clone(),
                    arguments: arguments.clone(),
                },
            },
            Body::Model { model } => JsonLine::ModelChange {
                id,
                parent_id,
                timestamp,
                model: model.clone(),
            },
            Body::Thinking { level } => JsonLine::ThinkingLevelChange {
                id,
                parent_id,
                timestamp,
                thinking_level: level.clone(),
            },
            Body::Compaction {
                summary,
                first_kept_id,
                tokens_before,
            } => JsonLine::Compaction {
                id,
                parent_id,
                timestamp,
                summary: summary.clone(),
                first_kept_entry_id: first_kept_id.clone(),
                tokens_before: *tokens_before,
            },
            Body::Branch { from_id, summary } => JsonLine::BranchSummary {
                id,
                parent_id,
                timestamp,
                from_id: from_id.clone(),
                summary: summary.clone(),
            },
        }
    }
}

pub(super) fn entry_from_line(line: JsonLine) -> Result<Entry, ()> {
    match line {
        JsonLine::Session { .. } => Err(()),
        JsonLine::Message {
            id,
            parent_id,
            timestamp,
            message,
        } => Ok(Entry {
            id,
            parent_id,
            timestamp,
            body: body_from_message(message),
        }),
        JsonLine::ModelChange {
            id,
            parent_id,
            timestamp,
            model,
        } => Ok(Entry {
            id,
            parent_id,
            timestamp,
            body: Body::Model { model },
        }),
        JsonLine::ThinkingLevelChange {
            id,
            parent_id,
            timestamp,
            thinking_level,
        } => Ok(Entry {
            id,
            parent_id,
            timestamp,
            body: Body::Thinking {
                level: thinking_level,
            },
        }),
        JsonLine::Compaction {
            id,
            parent_id,
            timestamp,
            summary,
            first_kept_entry_id,
            tokens_before,
        } => Ok(Entry {
            id,
            parent_id,
            timestamp,
            body: Body::Compaction {
                summary,
                first_kept_id: first_kept_entry_id,
                tokens_before,
            },
        }),
        JsonLine::BranchSummary {
            id,
            parent_id,
            timestamp,
            from_id,
            summary,
        } => Ok(Entry {
            id,
            parent_id,
            timestamp,
            body: Body::Branch { from_id, summary },
        }),
    }
}

fn body_from_message(message: JsonMessage) -> Body {
    match message {
        JsonMessage::User { text } => Body::User { text },
        JsonMessage::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
        } => Body::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
        },
        JsonMessage::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
        } => Body::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
        },
    }
}

pub(super) fn header_from_line(line: JsonLine) -> Result<Header, ()> {
    match line {
        JsonLine::Session {
            version,
            id,
            timestamp,
            cwd,
            parent_session,
            visibility,
        } if (version == 1 || version == SESSION_VERSION) && !id.is_empty() && !cwd.is_empty() => {
            Ok(Header {
                version: SESSION_VERSION,
                id,
                timestamp,
                cwd,
                parent_session,
                visibility: visibility
                    .as_deref()
                    .map(ConversationVisibility::parse)
                    .unwrap_or(ConversationVisibility::User),
            })
        }
        _ => Err(()),
    }
}

/// Estimate tokens as `chars / 4`.
pub(crate) fn estimate_tokens(chars: usize) -> u32 {
    u32::try_from(chars / 4).unwrap_or(u32::MAX)
}

/// Directory name for `cwd`, matching pi's `--path--` encoding.
pub(crate) fn encode_cwd(cwd: &str) -> String {
    let trimmed = cwd.trim_start_matches(['/', '\\']);
    let mut safe = String::with_capacity(trimmed.len() + 4);
    safe.push_str("--");
    for ch in trimmed.chars() {
        match ch {
            '/' | '\\' | ':' => safe.push('-'),
            other => safe.push(other),
        }
    }
    safe.push_str("--");
    safe
}

pub(super) fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
