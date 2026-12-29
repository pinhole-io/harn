use super::body::body_from_message;
use super::*;

pub(in super::super) fn activated_line(id: &str, command_id: &str, timestamp: &str) -> JsonLine {
    JsonLine::PromptActivated {
        id: id.to_string(),
        timestamp: timestamp.to_string(),
        command_id: command_id.to_string(),
    }
}

pub(in super::super) fn cancelled_line(id: &str, command_id: &str, timestamp: &str) -> JsonLine {
    JsonLine::PromptCancelled {
        id: id.to_string(),
        timestamp: timestamp.to_string(),
        command_id: command_id.to_string(),
    }
}

pub(in super::super) fn entry_from_line(line: JsonLine) -> Result<Entry, ()> {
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

pub(in super::super) fn pending_from_line(
    line: &JsonLine,
) -> Option<(String, Option<StoredPending>)> {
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

pub(super) fn json_image(image: &StoredImage) -> JsonImage {
    JsonImage {
        data: base64::engine::general_purpose::STANDARD.encode(&image.data),
        media_type: image.media_type.clone(),
        filename: image.filename.clone(),
    }
}

pub(super) fn stored_image(image: JsonImage) -> Option<StoredImage> {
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

pub(super) fn allowed_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

pub(super) fn matches_media_type(media_type: &str, data: &[u8]) -> bool {
    match media_type {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        "image/webp" => data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP",
        _ => false,
    }
}

pub(super) fn valid_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 96
        && filename
            .chars()
            .all(|ch| !ch.is_control() && ch != '/' && ch != '\\')
}

pub(in super::super) fn proto_image(image: &StoredImage) -> v1::ImageAttachment {
    v1::ImageAttachment {
        data: image.data.as_ref().to_vec(),
        media_type: image.media_type.clone(),
        filename: image.filename.clone(),
    }
}

pub(in super::super) fn header_from_line(line: JsonLine) -> Result<Header, ()> {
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
pub(in super::super) fn valid_store_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= MAX_STORE_ID_BYTES
        && !id
            .bytes()
            .any(|byte| byte == 0 || byte == b'/' || byte == b'\\')
}

pub(in super::super) fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
