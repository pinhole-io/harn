use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use harn_protocol::v1::{self, UiCommand};
use harn_protocol::{
    prompt_cancelled_event, prompt_queued_event, prompt_started_event, session_changed_event,
    user_prompt_event_with_images,
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::hub::{ActiveTurn, Job, PendingJob, TurnHub};
use super::hub::{read_slot, write_slot};
use super::limits::{
    INVALID_IMAGE, INVALID_MODEL, INVALID_SKILL, INVALID_THINKING, NO_TURN, TURN_FAILED,
    TURN_IN_PROGRESS,
};
use super::session::{commit_session, lock_session, prompt_ok};
use crate::plugins::sessions::StoredImage;
use crate::server::log::{
    CommandOutcome, INVALID_COMMAND_ID, INVALID_FIELD, SOURCE_SERVER, valid_command_id, valid_token,
};

mod active_claim;
mod enqueue;
mod prompt_cancel;

fn validate_images(images: &[v1::ImageAttachment]) -> Result<Vec<StoredImage>, &'static str> {
    if images.len() > super::limits::MAX_IMAGE_COUNT {
        return Err(INVALID_IMAGE);
    }
    let mut total = 0usize;
    let mut validated = Vec::with_capacity(images.len());
    for image in images {
        if !allowed_media_type(&image.media_type)
            || !valid_filename(&image.filename)
            || !matches_media_type(&image.media_type, &image.data)
        {
            return Err(INVALID_IMAGE);
        }
        total = total.saturating_add(image.data.len());
        if total > super::limits::MAX_IMAGE_BYTES {
            return Err(INVALID_IMAGE);
        }
        let Ok(size) = imagesize::blob_size(&image.data) else {
            return Err(INVALID_IMAGE);
        };
        if size.width.saturating_mul(size.height) > super::limits::MAX_IMAGE_PIXELS {
            return Err(INVALID_IMAGE);
        }
        validated.push(StoredImage {
            data: Arc::from(image.data.clone()),
            media_type: image.media_type.clone(),
            filename: image.filename.clone(),
        });
    }
    Ok(validated)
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

#[cfg(test)]
mod tests;
