//! Jsonl line types for one session file.
//!
//! The names follow pi. The message body is harn's. Pi cannot read the file.

use std::sync::Arc;

use base64::Engine;
use harn_protocol::v1;
use serde::{Deserialize, Serialize};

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

pub(super) fn activated_line(id: &str, command_id: &str, timestamp: &str) -> JsonLine {
    JsonLine::PromptActivated {
        id: id.to_string(),
        timestamp: timestamp.to_string(),
        command_id: command_id.to_string(),
    }
}

pub(super) fn cancelled_line(id: &str, command_id: &str, timestamp: &str) -> JsonLine {
    JsonLine::PromptCancelled {
        id: id.to_string(),
        timestamp: timestamp.to_string(),
        command_id: command_id.to_string(),
    }
}

impl Entry {
    pub(super) fn to_line(&self) -> JsonLine {
        let id = self.id.clone();
        let parent_id = self.parent_id.clone();
        let timestamp = self.timestamp.clone();
        match &self.body {
            Body::User {
                text,
                model_text,
                images,
                command_id,
            } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::User {
                    text: text.clone(),
                    model_text: model_text.clone(),
                    images: images.iter().map(json_image).collect(),
                    command_id: command_id.clone(),
                },
            },
            Body::Assistant {
                text,
                model,
                thinking,
                reasoning,
                prompt_tokens,
                cached_tokens,
                command_id,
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
                    command_id: command_id.clone(),
                },
            },
            Body::Tool {
                name,
                phase,
                ok,
                error,
                arguments,
                command_id,
                call_id,
                result,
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
                    command_id: command_id.clone(),
                    call_id: call_id.clone(),
                    result: result.clone(),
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
            Body::Failure { text, command_id } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::Error {
                    text: text.clone(),
                    command_id: command_id.clone(),
                },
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
            body: body_from_message(message)?,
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
        JsonLine::PromptPending { .. }
        | JsonLine::PromptActivated { .. }
        | JsonLine::PromptCancelled { .. } => Err(()),
    }
}

pub(super) fn pending_from_line(line: &JsonLine) -> Option<(String, Option<StoredPending>)> {
    match line {
        JsonLine::PromptPending {
            id,
            command_id,
            mode,
            target_command_id,
            text,
            images,
            ..
        } => {
            let images = images
                .iter()
                .cloned()
                .map(stored_image)
                .collect::<Option<Vec<_>>>()?;
            Some((
                id.clone(),
                Some(StoredPending {
                    command_id: command_id.clone(),
                    mode: mode.clone(),
                    target_command_id: target_command_id.clone(),
                    text: text.clone(),
                    images,
                }),
            ))
        }
        JsonLine::PromptActivated { id, .. } | JsonLine::PromptCancelled { id, .. } => {
            Some((id.clone(), None))
        }
        _ => None,
    }
}

fn body_from_message(message: JsonMessage) -> Result<Body, ()> {
    match message {
        JsonMessage::User {
            text,
            model_text,
            images,
            command_id,
        } => Ok(Body::User {
            text,
            model_text,
            images: if images.len() > MAX_STORED_IMAGE_COUNT {
                return Err(());
            } else {
                images
                    .into_iter()
                    .map(stored_image)
                    .collect::<Option<Vec<_>>>()
                    .ok_or(())?
            },
            command_id,
        }),
        JsonMessage::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
            command_id,
        } => Ok(Body::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
            command_id,
        }),
        JsonMessage::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
            command_id,
            call_id,
            result,
        } => Ok(Body::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
            command_id,
            call_id,
            result,
        }),
        JsonMessage::Error { text, command_id } => Ok(Body::Failure { text, command_id }),
    }
}

fn json_image(image: &StoredImage) -> JsonImage {
    JsonImage {
        data: base64::engine::general_purpose::STANDARD.encode(&image.data),
        media_type: image.media_type.clone(),
        filename: image.filename.clone(),
    }
}

fn stored_image(image: JsonImage) -> Option<StoredImage> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(image.data.as_bytes())
        .ok()?;
    if data.len() > MAX_STORED_IMAGE_BYTES
        || !allowed_media_type(&image.media_type)
        || !valid_filename(&image.filename)
        || !matches_media_type(&image.media_type, &data)
    {
        return None;
    }
    let size = imagesize::blob_size(&data).ok()?;
    if size.width.saturating_mul(size.height) > MAX_STORED_IMAGE_PIXELS {
        return None;
    }
    Some(StoredImage {
        data: Arc::from(data),
        media_type: image.media_type,
        filename: image.filename,
    })
}

fn allowed_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

fn matches_media_type(media_type: &str, data: &[u8]) -> bool {
    match media_type {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        "image/webp" => data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP",
        _ => false,
    }
}

fn valid_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 96
        && filename
            .chars()
            .all(|ch| !ch.is_control() && ch != '/' && ch != '\\')
}

pub(super) fn proto_image(image: &StoredImage) -> v1::ImageAttachment {
    v1::ImageAttachment {
        data: image.data.as_ref().to_vec(),
        media_type: image.media_type.clone(),
        filename: image.filename.clone(),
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
            origin,
        } if (matches!(version, 1 | 2 | SESSION_VERSION))
            && valid_store_id(&id)
            && !cwd.is_empty() =>
        {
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
                origin: origin
                    .as_deref()
                    .map(ConversationOrigin::parse)
                    .unwrap_or(ConversationOrigin::User),
            })
        }
        _ => Err(()),
    }
}

/// Estimate tokens as Unicode scalar values divided by four.
pub(crate) fn estimate_tokens(text: &str) -> u32 {
    u32::try_from(text.chars().count() / 4).unwrap_or(u32::MAX)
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

/// Reject an id that could escape the session directory or exhaust a read.
pub(super) fn valid_store_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= MAX_STORE_ID_BYTES
        && !id
            .bytes()
            .any(|byte| byte == 0 || byte == b'/' || byte == b'\\')
}

pub(super) fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{Body, Entry, StoredImage, entry_from_line};
    use base64::Engine;
    use jiff::Timestamp;

    fn image() -> StoredImage {
        StoredImage {
            data: match base64::engine::general_purpose::STANDARD.decode(
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
            ) {
                Ok(data) => Arc::from(data),
                Err(err) => panic!("test image: {err}"),
            },
            media_type: "image/png".to_string(),
            filename: "pasted-image.png".to_string(),
        }
    }

    #[test]
    fn image_bytes_round_trip_through_jsonl() {
        let entry = Entry {
            id: "entry".to_string(),
            parent_id: None,
            timestamp: Timestamp::now().to_string(),
            body: Body::User {
                text: "describe this".to_string(),
                model_text: None,
                images: vec![image()],
                command_id: String::new(),
            },
        };
        let line = entry.to_line();
        let encoded = match serde_json::to_string(&line) {
            Ok(encoded) => encoded,
            Err(err) => panic!("encode line: {err}"),
        };
        assert!(encoded.contains("\"mediaType\":\"image/png\""));
        assert!(encoded.contains("\"data\":\"iVBORw0KGgo"));
        let decoded = match serde_json::from_str(&encoded) {
            Ok(decoded) => decoded,
            Err(err) => panic!("decode line: {err}"),
        };
        let restored = match entry_from_line(decoded) {
            Ok(restored) => restored,
            Err(()) => panic!("restore entry"),
        };
        assert_eq!(restored, entry);
    }

    #[test]
    fn command_id_round_trips_on_message_roles() {
        for body in [
            Body::User {
                text: "hi".to_string(),
                model_text: None,
                images: Vec::new(),
                command_id: "cmd-user".to_string(),
            },
            Body::Assistant {
                text: "hello".to_string(),
                model: Some("openai:test".to_string()),
                thinking: None,
                reasoning: None,
                prompt_tokens: None,
                cached_tokens: None,
                command_id: "cmd-assistant".to_string(),
            },
            Body::Tool {
                name: "read".to_string(),
                phase: "call".to_string(),
                ok: true,
                error: String::new(),
                arguments: "{}".to_string(),
                command_id: "cmd-tool".to_string(),
                call_id: "call-1".to_string(),
                result: String::new(),
            },
        ] {
            let entry = Entry {
                id: "entry".to_string(),
                parent_id: None,
                timestamp: Timestamp::now().to_string(),
                body,
            };
            let encoded = match serde_json::to_string(&entry.to_line()) {
                Ok(encoded) => encoded,
                Err(err) => panic!("encode: {err}"),
            };
            assert!(encoded.contains("\"commandId\":\"cmd-"));
            let decoded = match serde_json::from_str(&encoded) {
                Ok(decoded) => decoded,
                Err(err) => panic!("decode: {err}"),
            };
            let restored = match entry_from_line(decoded) {
                Ok(restored) => restored,
                Err(()) => panic!("restore"),
            };
            assert_eq!(restored, entry);
        }
    }

    #[test]
    fn message_without_command_id_still_loads() {
        let raw = r#"{"type":"message","id":"e1","parentId":null,"timestamp":"1970-01-01T00:00:00.000Z","message":{"role":"user","text":"hi"}}"#;
        let decoded = match serde_json::from_str(raw) {
            Ok(decoded) => decoded,
            Err(err) => panic!("decode: {err}"),
        };
        let restored = match entry_from_line(decoded) {
            Ok(restored) => restored,
            Err(()) => panic!("restore"),
        };
        match restored.body {
            Body::User {
                text,
                model_text,
                command_id,
                images,
            } => {
                assert_eq!(text, "hi");
                assert!(model_text.is_none());
                assert!(command_id.is_empty());
                assert!(images.is_empty());
            }
            other => panic!("unexpected body: {other:?}"),
        }
    }

    #[test]
    fn store_id_rejects_dot_components() {
        assert!(!super::valid_store_id("."));
        assert!(!super::valid_store_id(".."));
        assert!(super::valid_store_id("session"));
    }

    fn round_trip_entry(entry: &Entry) -> Entry {
        let encoded = match serde_json::to_string(&entry.to_line()) {
            Ok(encoded) => encoded,
            Err(err) => panic!("encode: {err}"),
        };
        let decoded = match serde_json::from_str(&encoded) {
            Ok(decoded) => decoded,
            Err(err) => panic!("decode: {err}"),
        };
        match entry_from_line(decoded) {
            Ok(restored) => restored,
            Err(()) => panic!("restore"),
        }
    }

    fn body_strategy() -> impl proptest::strategy::Strategy<Value = Body> {
        use proptest::prelude::*;
        prop_oneof![
            (
                "[a-z ]{0,24}",
                proptest::option::of("[a-z ]{0,16}"),
                "[a-z0-9-]{0,12}"
            )
                .prop_map(|(text, model_text, command_id)| Body::User {
                    text,
                    model_text,
                    images: Vec::new(),
                    command_id,
                }),
            (
                "[a-z ]{0,24}",
                proptest::option::of("[a-z0-9:-]{0,16}"),
                proptest::option::of("[a-z]{0,8}"),
                proptest::option::of("[a-z ]{0,16}"),
                proptest::option::of(any::<u32>()),
                proptest::option::of(any::<u32>()),
                "[a-z0-9-]{0,12}",
            )
                .prop_map(
                    |(
                        text,
                        model,
                        thinking,
                        reasoning,
                        prompt_tokens,
                        cached_tokens,
                        command_id,
                    )| Body::Assistant {
                        text,
                        model,
                        thinking,
                        reasoning,
                        prompt_tokens,
                        cached_tokens,
                        command_id,
                    }
                ),
            (
                "[a-z]{1,8}",
                "[a-z]{1,8}",
                any::<bool>(),
                "[a-z ]{0,12}",
                "\\{[a-z0-9:\"]{0,12}\\}",
                "[a-z0-9-]{0,12}",
                "[a-z0-9-]{0,12}",
                "[a-z ]{0,12}",
            )
                .prop_map(
                    |(name, phase, ok, error, arguments, command_id, call_id, result)| Body::Tool {
                        name,
                        phase,
                        ok,
                        error,
                        arguments,
                        command_id,
                        call_id,
                        result,
                    }
                ),
            "[a-z0-9:-]{1,16}".prop_map(|model| Body::Model { model }),
            "[a-z]{1,8}".prop_map(|level| Body::Thinking { level }),
            ("[a-z ]{0,24}", "[a-z0-9]{1,8}", any::<u32>()).prop_map(
                |(summary, first_kept_id, tokens_before)| Body::Compaction {
                    summary,
                    first_kept_id,
                    tokens_before,
                }
            ),
            ("[a-z0-9]{1,8}", "[a-z ]{0,16}")
                .prop_map(|(from_id, summary)| Body::Branch { from_id, summary }),
            ("[a-z ]{0,24}", "[a-z0-9-]{0,12}")
                .prop_map(|(text, command_id)| Body::Failure { text, command_id }),
        ]
    }

    proptest::proptest! {
        #[test]
        fn every_body_round_trips_through_json(
            id in "[a-z0-9]{1,12}",
            parent_id in proptest::option::of("[a-z0-9]{1,12}"),
            timestamp in "[0-9T:.-]{8,24}",
            body in body_strategy(),
        ) {
            let entry = Entry {
                id,
                parent_id,
                timestamp,
                body,
            };
            proptest::prop_assert_eq!(round_trip_entry(&entry), entry);
        }

        #[test]
        fn header_and_pending_round_trip_through_json(
            id in "[a-z0-9]{1,12}",
            timestamp in "[0-9T:.-]{8,24}",
            cwd in "/[a-z0-9/_-]{1,24}",
            parent_session in proptest::option::of("[a-z0-9]{1,12}"),
            command_id in "[a-z0-9-]{1,12}",
            mode in "[a-z]{1,8}",
            target_command_id in "[a-z0-9-]{0,12}",
            text in "[a-z ]{0,24}",
        ) {
            let header = super::Header {
                version: super::SESSION_VERSION,
                id: id.clone(),
                timestamp: timestamp.clone(),
                cwd,
                parent_session,
                visibility: super::ConversationVisibility::User,
                origin: super::ConversationOrigin::User,
            };
            let encoded = serde_json::to_string(&header.to_line())
                .unwrap_or_else(|err| panic!("encode header: {err}"));
            let decoded = serde_json::from_str(&encoded)
                .unwrap_or_else(|err| panic!("decode header: {err}"));
            let restored = super::header_from_line(decoded)
                .unwrap_or_else(|()| panic!("restore header"));
            proptest::prop_assert_eq!(restored, header);

            let pending = super::StoredPending {
                command_id,
                mode,
                target_command_id,
                text,
                images: Vec::new(),
            };
            let line = super::pending_line(&id, &pending, &timestamp);
            let encoded = serde_json::to_string(&line)
                .unwrap_or_else(|err| panic!("encode pending: {err}"));
            let decoded = serde_json::from_str(&encoded)
                .unwrap_or_else(|err| panic!("decode pending: {err}"));
            let restored = super::pending_from_line(&decoded)
                .unwrap_or_else(|| panic!("restore pending"));
            proptest::prop_assert_eq!(restored.0, id);
            proptest::prop_assert_eq!(restored.1, Some(pending));
        }

        #[test]
        fn encode_cwd_and_valid_store_id_are_one_path_component(
            cwd in "\\PC{0,40}",
            id in "[A-Za-z0-9._-]{1,32}",
        ) {
            let encoded = super::encode_cwd(&cwd);
            let encoded_path = std::path::Path::new(&encoded);
            let encoded_one = encoded_path.components().count() == 1
                && encoded_path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)));
            proptest::prop_assert_eq!(encoded_path.components().count(), 1);
            proptest::prop_assert!(encoded_one);
            if super::valid_store_id(&id) {
                let id_path = std::path::Path::new(&id);
                let id_one = id_path.components().count() == 1
                    && id_path
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)));
                proptest::prop_assert_eq!(id_path.components().count(), 1);
                proptest::prop_assert!(id_one);
            }
        }

        #[test]
        fn stored_image_rejects_invalid_fields(
            filename in proptest::sample::select(&["", "a/b.png", "a\\b.png", "ok\nname.png"]),
            media_type in proptest::sample::select(&["image/bmp", "text/plain", ""]),
            payload in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..16),
        ) {
            let png = image();
            let bad_name = super::JsonImage {
                data: base64::engine::general_purpose::STANDARD.encode(&png.data),
                media_type: png.media_type.clone(),
                filename: filename.to_string(),
            };
            proptest::prop_assert!(super::stored_image(bad_name).is_none());
            let bad_type = super::JsonImage {
                data: base64::engine::general_purpose::STANDARD.encode(&png.data),
                media_type: media_type.to_string(),
                filename: png.filename.clone(),
            };
            proptest::prop_assert!(super::stored_image(bad_type).is_none());
            let bad_payload = super::JsonImage {
                data: base64::engine::general_purpose::STANDARD.encode(&payload),
                media_type: png.media_type,
                filename: png.filename,
            };
            proptest::prop_assert!(super::stored_image(bad_payload).is_none());
        }
    }

    fn json_image(data: &[u8], media_type: &str, filename: &str) -> super::JsonImage {
        super::JsonImage {
            data: base64::engine::general_purpose::STANDARD.encode(data),
            media_type: media_type.to_string(),
            filename: filename.to_string(),
        }
    }

    fn decode_b64(data: &str) -> Vec<u8> {
        match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(bytes) => bytes,
            Err(err) => panic!("b64: {err}"),
        }
    }

    #[test]
    fn format_checks_cover_limits_headers_and_image_types() {
        assert_eq!(super::MAX_SESSION_BYTES, 32 * 1024 * 1024);
        assert_eq!(super::MAX_STORED_IMAGE_BYTES, 900 * 1024);
        assert_eq!(super::MAX_STORE_ID_BYTES, 128);
        assert_eq!(super::ConversationVisibility::User.as_str(), "user");
        assert_eq!(super::ConversationVisibility::Internal.as_str(), "internal");
        assert_eq!(
            super::ConversationVisibility::parse("internal"),
            super::ConversationVisibility::Internal
        );
        assert_eq!(
            super::ConversationVisibility::parse("user"),
            super::ConversationVisibility::User
        );
        assert_eq!(super::ConversationOrigin::User.as_str(), "user");
        assert_eq!(super::ConversationOrigin::Dispatcher.as_str(), "dispatcher");
        assert_eq!(
            super::ConversationOrigin::parse("dispatcher"),
            super::ConversationOrigin::Dispatcher
        );
        assert_eq!(
            super::ConversationOrigin::parse("user"),
            super::ConversationOrigin::User
        );

        let activated = super::JsonLine::PromptActivated {
            id: "p1".to_string(),
            timestamp: "t".to_string(),
            command_id: "c1".to_string(),
        };
        assert_eq!(
            super::pending_from_line(&activated),
            Some(("p1".to_string(), None))
        );
        let cancelled = super::JsonLine::PromptCancelled {
            id: "p2".to_string(),
            timestamp: "t".to_string(),
            command_id: "c2".to_string(),
        };
        assert_eq!(
            super::pending_from_line(&cancelled),
            Some(("p2".to_string(), None))
        );

        let png = image();
        let mut too_many = Vec::new();
        for _ in 0..5 {
            too_many.push(super::json_image(&png));
        }
        let user = super::JsonMessage::User {
            text: "hi".to_string(),
            model_text: None,
            images: too_many,
            command_id: String::new(),
        };
        assert!(super::body_from_message(user).is_err());
        let four = super::JsonMessage::User {
            text: "hi".to_string(),
            model_text: None,
            images: vec![
                super::json_image(&png),
                super::json_image(&png),
                super::json_image(&png),
                super::json_image(&png),
            ],
            command_id: String::new(),
        };
        assert!(super::body_from_message(four).is_ok());

        assert!(super::stored_image(json_image(&png.data, "image/png", "a.png")).is_some());
        let jpeg = decode_b64(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAf//Z",
        );
        let gif = decode_b64("R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==");
        let webp = decode_b64("UklGRhoAAABXRUJQVlA4TA0AAAAvAAAAEAcQERGIiP4HAA==");
        assert!(super::stored_image(json_image(&jpeg, "image/jpeg", "a.jpg")).is_some());
        assert!(super::stored_image(json_image(&gif, "image/gif", "a.gif")).is_some());
        assert!(super::stored_image(json_image(&webp, "image/webp", "a.webp")).is_some());
        assert!(super::stored_image(json_image(&png.data, "image/jpeg", "a.jpg")).is_none());
        assert!(super::stored_image(json_image(b"GIF87a-not-gif", "image/gif", "a.gif")).is_none());
        let gif87 = {
            let mut bytes = gif.clone();
            bytes[4] = b'7';
            bytes
        };
        let _ = gif87;
        assert!(super::matches_media_type("image/gif", b"GIF87a...."));
        assert!(super::matches_media_type("image/gif", b"GIF89a...."));
        assert!(!super::matches_media_type("image/webp", b"RIFF"));
        assert!(!super::allowed_media_type("image/bmp"));
        assert!(super::allowed_media_type("image/png"));

        let mut oversize = png.data.to_vec();
        oversize.resize(super::MAX_STORED_IMAGE_BYTES + 1, 0);
        assert!(super::stored_image(json_image(&oversize, "image/png", "a.png")).is_none());
        let mut exact = png.data.to_vec();
        exact.resize(super::MAX_STORED_IMAGE_BYTES, 0);
        assert!(super::stored_image(json_image(&exact, "image/png", "a.png")).is_some());
        let huge = decode_b64("iVBORw0KGgoAAAANSUhEUgAAD6EAAA+gCAIAAACO3x9rAAAAAElFTkSuQmCC");
        assert!(super::stored_image(json_image(&huge, "image/png", "huge.png")).is_none());
        let max_pixels = decode_b64("iVBORw0KGgoAAAANSUhEUgAAD6AAAA+gCAIAAABhHXRVAAAAAElFTkSuQmCC");
        assert!(super::stored_image(json_image(&max_pixels, "image/png", "max.png")).is_some());

        let proto = super::proto_image(&png);
        assert_eq!(proto.data, png.data.as_ref());
        assert_eq!(proto.media_type, "image/png");
        assert_eq!(proto.filename, "pasted-image.png");

        let good = super::Header {
            version: super::SESSION_VERSION,
            id: "session".to_string(),
            timestamp: "t".to_string(),
            cwd: "/tmp".to_string(),
            parent_session: None,
            visibility: super::ConversationVisibility::User,
            origin: super::ConversationOrigin::User,
        };
        assert!(super::header_from_line(good.to_line()).is_ok());
        let mut bad_version = good.to_line();
        if let super::JsonLine::Session { version, .. } = &mut bad_version {
            *version = 9;
        }
        assert!(super::header_from_line(bad_version).is_err());
        let mut bad_id = good.to_line();
        if let super::JsonLine::Session { id, .. } = &mut bad_id {
            *id = "..".to_string();
        }
        assert!(super::header_from_line(bad_id).is_err());
        let mut bad_cwd = good.to_line();
        if let super::JsonLine::Session { cwd, .. } = &mut bad_cwd {
            cwd.clear();
        }
        assert!(super::header_from_line(bad_cwd).is_err());

        assert_eq!(super::estimate_tokens(""), 0);
        assert_eq!(super::estimate_tokens("abcd"), 1);
        assert_eq!(super::estimate_tokens("abcde"), 1);
        assert_eq!(super::estimate_tokens("abcdefgh"), 2);
        assert_eq!(super::encode_cwd("/tmp/work"), "--tmp-work--");
        assert_eq!(super::encode_cwd("C:\\tmp"), "--C--tmp--");
        assert!(!super::valid_store_id(""));
        assert!(!super::valid_store_id("a/b"));
        assert!(!super::valid_store_id("a\\b"));
        assert!(!super::valid_store_id(
            &"a".repeat(super::MAX_STORE_ID_BYTES + 1)
        ));
        assert!(super::valid_store_id(
            &"a".repeat(super::MAX_STORE_ID_BYTES)
        ));
        assert_eq!(super::non_empty(""), None);
        assert_eq!(super::non_empty("id"), Some("id".to_string()));
    }
}
