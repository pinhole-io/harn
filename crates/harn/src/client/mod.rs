use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use harn_protocol::v1::{self, AgentEventEnvelope, CommandAck, ServerInfo};
use harn_protocol::{
    EVENT_STREAM_CONTENT_TYPE, FrameDecoder, PROTOBUF_CONTENT_TYPE, ProtocolError,
    answer_text_command, branch_command, cancel_command, compact_command, decode_message,
    fork_command, hello_command, invoke_skill_command, new_session_command, ping_command,
    send_command, set_model_command, set_thinking_command, submit_command,
    unattended_submit_command,
};
use prost::Message;

mod event_format;
mod post;
mod skill;
mod types;

pub use event_format::{consume_conversation_event, consume_event, follow_events};
use event_format::{format_ack, format_info};
#[cfg(test)]
use event_format::{format_envelope, one_line};
pub(crate) use post::post_conversation_command;
use post::{
    conversation_endpoint, endpoint, log_client_failure, new_command_id, post_ack, read_limited,
    request_error, short_client, status_error,
};
pub use post::{
    parse_meta, post_branch, post_cancel, post_compact, post_fork, post_hello, post_new_session,
    post_ping, post_send, post_skill, post_submit,
};
pub use skill::{delete_skill, fetch_session, fetch_skill, fetch_skills, put_skill};
pub use types::SkillTierArg;
pub(crate) use types::unattended_submit_conversation_ack;

const CLIENT_NAME: &str = "harn";

/// Idle wait on a live event stream.
///
/// A parent can sit silent while a child runs. The wait matches the default
/// run wall time so the UI does not drop the stream first.
const IDLE_EVENT_STREAM_TIMEOUT: Duration =
    Duration::from_secs(crate::config::DEFAULT_RUN_TIMEOUT_SECS);

/// Origin the CLI writes when the caller does not pass `--source`.
pub const DEFAULT_SOURCE: &str = "cli";

/// Failure while talking to a Harn server.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The base URL is not an HTTP URL.
    #[error("invalid url")]
    Url,
    /// The HTTP client could not be built.
    #[error("client setup failed: {0}")]
    Setup(String),
    /// The TCP connection failed.
    #[error("connection failed: {0}")]
    Connection(String),
    /// The server did not answer in time.
    #[error("request timed out: {0}")]
    Timeout(String),
    /// The server returned an error status.
    #[error("server returned {status}{detail}")]
    Status {
        /// HTTP status code.
        status: u16,
        /// Optional short server message, including the leading colon.
        detail: String,
    },
    /// A protobuf body could not be decoded.
    #[error("invalid protobuf: {0}")]
    Decode(String),
    /// A frame was larger than the protocol limit or was truncated.
    #[error("invalid frame")]
    Frame,
    /// Stdout could not accept a line.
    #[error("write failed: {0}")]
    Write(String),
    /// A `--meta` value is not one `key=value` pair.
    #[error("invalid meta")]
    Meta,
}

impl From<ProtocolError> for ClientError {
    fn from(err: ProtocolError) -> Self {
        match err {
            ProtocolError::FrameTooLarge | ProtocolError::InvalidFrame => Self::Frame,
            ProtocolError::Decode(source) => Self::Decode(crate::fault::safe_error(&source)),
            _ => Self::Frame,
        }
    }
}

/// Read server info and return one display line.
pub async fn fetch_info(base_url: &str) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/info", "client request");
    fetch_info_inner(base_url)
        .await
        .inspect_err(|err| log_client_failure("/v1/info", err))
}

async fn fetch_info_inner(base_url: &str) -> Result<String, ClientError> {
    let info = fetch_server_info(base_url).await?;
    Ok(format_info(&info))
}

pub(crate) async fn fetch_server_info(base_url: &str) -> Result<ServerInfo, ClientError> {
    let url = endpoint(base_url, "/v1/info")?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<ServerInfo>(&bytes)?)
}

/// Create a durable conversation and return its id.
pub async fn create_conversation(base_url: &str, internal: bool) -> Result<String, ClientError> {
    let visibility = if internal {
        v1::ConversationVisibility::Internal as i32
    } else {
        v1::ConversationVisibility::User as i32
    };
    let url = endpoint(base_url, "/v1/conversations")?;
    let response = short_client()?
        .post(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .body(
            v1::CreateConversation {
                visibility,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<v1::ConversationRef>(&bytes)?.id)
}

/// Create a conversation from a full create request.
pub(crate) async fn create_conversation_body(
    base_url: &str,
    request: &v1::CreateConversation,
) -> Result<String, ClientError> {
    let url = endpoint(base_url, "/v1/conversations")?;
    let response = short_client()?
        .post(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .body(request.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<v1::ConversationRef>(&bytes)?.id)
}

/// Attach editor capabilities to an existing conversation.
pub(crate) async fn attach_conversation_client(
    base_url: &str,
    conversation_id: &str,
    request: &v1::CreateConversation,
) -> Result<(), ClientError> {
    let url = conversation_endpoint(base_url, conversation_id, "/client")?;
    let response = short_client()?
        .post(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .body(request.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(())
}

/// Fetch the model catalog.
pub(crate) async fn fetch_model_list(base_url: &str) -> Result<v1::ModelList, ClientError> {
    let url = endpoint(base_url, "/v1/models")?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message(&bytes)?)
}

/// Fetch the skill catalog.
pub(crate) async fn fetch_skill_list(base_url: &str) -> Result<v1::SkillList, ClientError> {
    let url = endpoint(base_url, "/v1/skills")?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message(&bytes)?)
}

/// List conversations visible to the caller.
pub async fn list_conversations(
    base_url: &str,
    include_internal: bool,
) -> Result<v1::ConversationList, ClientError> {
    let suffix = if include_internal {
        "/v1/conversations?include_internal=true"
    } else {
        "/v1/conversations"
    };
    let url = endpoint(base_url, suffix)?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<v1::ConversationList>(&bytes)?)
}

/// Remove one conversation from the server.
pub async fn delete_conversation(base_url: &str, conversation_id: &str) -> Result<(), ClientError> {
    let url = conversation_endpoint(base_url, conversation_id, "")?;
    let response = short_client()?
        .delete(url)?
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(())
}

/// Fetch one conversation transcript.
pub async fn fetch_conversation(
    base_url: &str,
    conversation_id: &str,
) -> Result<v1::ConversationSnapshot, ClientError> {
    let url = conversation_endpoint(base_url, conversation_id, "")?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(
        response,
        usize::try_from(crate::plugins::sessions::MAX_SESSION_BYTES).unwrap_or(usize::MAX),
    )
    .await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<v1::ConversationSnapshot>(&bytes)?)
}

/// Submit a prompt to one explicit conversation.
pub async fn post_conversation_submit(
    base_url: &str,
    conversation_id: &str,
    text: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = submit_command(new_command_id().as_str(), text, source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .map(|ack| format_ack(&ack))
}

/// Cancel a turn in one explicit conversation.
pub async fn post_conversation_cancel(
    base_url: &str,
    conversation_id: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = cancel_command(new_command_id().as_str(), source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .map(|ack| format_ack(&ack))
}

/// Set the model for one explicit conversation.
pub async fn post_conversation_set_model(
    base_url: &str,
    conversation_id: &str,
    model: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = set_model_command(new_command_id().as_str(), model, source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .map(|ack| format_ack(&ack))
}

/// Set the thinking level for one explicit conversation.
pub async fn post_conversation_set_thinking(
    base_url: &str,
    conversation_id: &str,
    thinking: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = set_thinking_command(new_command_id().as_str(), thinking, source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .map(|ack| format_ack(&ack))
}

/// Answer a user-input request in one explicit conversation.
pub async fn post_conversation_answer_text(
    base_url: &str,
    conversation_id: &str,
    request_id: &str,
    value: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = answer_text_command(new_command_id().as_str(), request_id, value, source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .map(|ack| format_ack(&ack))
}

pub(crate) async fn submit_ack(
    base_url: &str,
    text: &str,
    source: &str,
) -> Result<CommandAck, ClientError> {
    tracing::debug!(path = "/v1/command", "client request");
    let command = submit_command(new_command_id().as_str(), text, source);
    post_ack(base_url, &command)
        .await
        .inspect_err(|err| log_client_failure("/v1/command", err))
}

/// One open `GET /v1/events` body.
pub(crate) struct EventStream {
    stream: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<prost::bytes::Bytes, reqwest::Error>> + Send>,
    >,
    decoder: FrameDecoder,
    idle_timeout: Duration,
}

#[cfg(test)]
mod tests;
