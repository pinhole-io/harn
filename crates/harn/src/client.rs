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

pub(crate) async fn unattended_submit_conversation_ack(
    base_url: &str,
    conversation_id: &str,
    text: &str,
    source: &str,
) -> Result<CommandAck, ClientError> {
    tracing::debug!(%conversation_id, "client conversation command");
    let command = unattended_submit_command(new_command_id().as_str(), text, source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .inspect_err(|err| log_client_failure("/v1/conversations/{id}/command", err))
}

/// Send hello and return one display line.
pub async fn post_hello(base_url: &str, source: &str) -> Result<String, ClientError> {
    let command = hello_command(
        new_command_id().as_str(),
        CLIENT_NAME,
        env!("CARGO_PKG_VERSION"),
        source,
    );
    post_command(base_url, &command).await
}

/// Send ping and return one display line.
pub async fn post_ping(base_url: &str, source: &str) -> Result<String, ClientError> {
    let command = ping_command(new_command_id().as_str(), "1", source);
    post_command(base_url, &command).await
}

/// Start one model turn and return the ack line.
pub async fn post_submit(base_url: &str, text: &str, source: &str) -> Result<String, ClientError> {
    let command = submit_command(new_command_id().as_str(), text, source);
    post_command(base_url, &command).await
}

/// List skill ids and descriptions.
pub async fn fetch_skills(base_url: &str) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/skills", "client request");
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
    let list = decode_message::<v1::SkillList>(&bytes)?;
    if list.skills.is_empty() {
        return Ok("No skills".to_string());
    }
    Ok(list
        .skills
        .into_iter()
        .map(|skill| {
            let tier = skill_tier_label(skill.tier);
            if skill.description.is_empty() {
                format!("/{}  [{tier}]", one_line(&skill.id))
            } else {
                format!(
                    "/{}  {}  [{tier}]",
                    one_line(&skill.id),
                    one_line(&skill.description)
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Print one skill body and tier.
pub async fn fetch_skill(base_url: &str, id: &str) -> Result<String, ClientError> {
    let path = format!("/v1/skills/{}", encode_path_segment(id));
    tracing::debug!(path = %path, "client request");
    let url = endpoint(base_url, &path)?;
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
    let detail = decode_message::<v1::SkillDetail>(&bytes)?;
    Ok(format!(
        "id={} tier={}\ndescription={}\n\n{}",
        one_line(&detail.id),
        skill_tier_label(detail.tier),
        one_line(&detail.description),
        detail.body.trim_end()
    ))
}

/// Create or replace a skill at one tier.
pub async fn put_skill(
    base_url: &str,
    id: &str,
    tier: SkillTierArg,
    description: &str,
    body: &str,
) -> Result<String, ClientError> {
    let path = format!("/v1/skills/{}", encode_path_segment(id));
    tracing::debug!(path = %path, "client request");
    let url = endpoint(base_url, &path)?;
    let request = v1::SkillUpsert {
        description: description.to_string(),
        body: body.to_string(),
        tier: tier.to_proto() as i32,
    };
    let response = short_client()?
        .put(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .body(request.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    let result = decode_message::<v1::SkillWriteResult>(&bytes)?;
    Ok(format!(
        "saved={} tier={}",
        result.saved,
        skill_tier_label(result.tier)
    ))
}

/// Delete a skill at one tier.
pub async fn delete_skill(
    base_url: &str,
    id: &str,
    tier: SkillTierArg,
) -> Result<String, ClientError> {
    let path = format!(
        "/v1/skills/{}?tier={}",
        encode_path_segment(id),
        tier.as_str()
    );
    tracing::debug!(path = %path, "client request");
    let url = endpoint(base_url, &path)?;
    let response = short_client()?
        .delete(url)?
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if status.as_u16() == 204 {
        return Ok(format!(
            "deleted id={} tier={}",
            one_line(id),
            tier.as_str()
        ));
    }
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(format!(
        "deleted id={} tier={}",
        one_line(id),
        tier.as_str()
    ))
}

/// Expand a skill and start one model turn.
pub async fn post_skill(
    base_url: &str,
    id: &str,
    args: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = invoke_skill_command(new_command_id().as_str(), id, args, source);
    post_command(base_url, &command).await
}

/// Skill write target for CLI and HTTP clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum SkillTierArg {
    /// `$HARN_HOME/skills`
    User,
    /// `<workspace>/.harn/skills`
    Project,
}

impl SkillTierArg {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }

    pub(crate) const fn to_proto(self) -> v1::SkillTier {
        match self {
            Self::User => v1::SkillTier::User,
            Self::Project => v1::SkillTier::Project,
        }
    }
}

impl std::str::FromStr for SkillTierArg {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "user" => Ok(Self::User),
            "project" => Ok(Self::Project),
            _ => Err(()),
        }
    }
}

fn skill_tier_label(tier: i32) -> &'static str {
    if tier == v1::SkillTier::User as i32 {
        "user"
    } else if tier == v1::SkillTier::Project as i32 {
        "project"
    } else {
        "builtin"
    }
}

fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Print the active session id, leaf, and entry count.
pub async fn fetch_session(base_url: &str) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/session", "client request");
    let url = endpoint(base_url, "/v1/session")?;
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
    let snapshot = decode_message::<v1::SessionSnapshot>(&bytes)?;
    Ok(format!(
        "session_id={} leaf_id={} entries={}",
        one_line(&snapshot.id),
        one_line(&snapshot.leaf_id),
        snapshot.entries.len()
    ))
}

/// Start an empty session and return the ack line.
pub async fn post_new_session(base_url: &str, source: &str) -> Result<String, ClientError> {
    let command = new_session_command(new_command_id().as_str(), source);
    post_command(base_url, &command).await
}

/// Move the leaf to `entry_id` and return the ack line.
pub async fn post_branch(
    base_url: &str,
    entry_id: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = branch_command(new_command_id().as_str(), entry_id, source);
    post_slow(base_url, &command).await
}

/// Copy the path to `entry_id` into a new session. Empty uses the current leaf.
pub async fn post_fork(
    base_url: &str,
    entry_id: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = fork_command(new_command_id().as_str(), entry_id, source);
    post_command(base_url, &command).await
}

/// Summarize older messages and return the ack line.
pub async fn post_compact(
    base_url: &str,
    instructions: &str,
    source: &str,
) -> Result<String, ClientError> {
    let command = compact_command(new_command_id().as_str(), instructions, source);
    post_slow(base_url, &command).await
}

/// Cancel the active turn and return the ack line.
pub async fn post_cancel(base_url: &str, source: &str) -> Result<String, ClientError> {
    let command = cancel_command(new_command_id().as_str(), source);
    post_command(base_url, &command).await
}

/// Send one named event and return the ack line.
///
/// `source` is stored on the event. Use [`DEFAULT_SOURCE`] for the CLI.
pub async fn post_send(
    base_url: &str,
    name: &str,
    source: &str,
    meta: &[(&str, &str)],
) -> Result<String, ClientError> {
    let command = send_command(new_command_id().as_str(), name, source, meta);
    post_command(base_url, &command).await
}

/// Parse repeated `key=value` metadata.
///
/// A missing `=` or a repeated key is [`ClientError::Meta`]. The server still
/// checks length and characters.
pub fn parse_meta(pairs: &[String]) -> Result<Vec<(String, String)>, ClientError> {
    let mut seen = HashSet::with_capacity(pairs.len());
    let mut meta = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(ClientError::Meta);
        };
        if key.is_empty() || !seen.insert(key.to_string()) {
            return Err(ClientError::Meta);
        }
        meta.push((key.to_string(), value.to_string()));
    }
    Ok(meta)
}

/// Read one event with a sequence greater than `after`.
///
/// Returns `None` when Ctrl-C arrives before an event.
pub async fn consume_event(base_url: &str, after: u64) -> Result<Option<String>, ClientError> {
    tracing::debug!(path = "/v1/events", after, "client request");
    read_events(base_url, after, ReadStop::One)
        .await
        .inspect_err(|err| log_client_failure("/v1/events", err))
}

/// Read one event from an explicit conversation stream.
pub async fn consume_conversation_event(
    base_url: &str,
    conversation_id: &str,
    after: u64,
) -> Result<Option<String>, ClientError> {
    let mut live = EventStream::open_conversation(base_url, conversation_id, after).await?;
    loop {
        let Some(events) = live.next_batch().await? else {
            return Ok(None);
        };
        if let Some(event) = events.first() {
            return Ok(Some(format_envelope(event)));
        }
    }
}

/// Print events after `after`, then follow the live stream until Ctrl-C.
pub async fn follow_events(base_url: &str, after: u64) -> Result<(), ClientError> {
    tracing::debug!(path = "/v1/events", after, "client request");
    read_events(base_url, after, ReadStop::Follow)
        .await
        .inspect_err(|err| log_client_failure("/v1/events", err))?;
    Ok(())
}

enum ReadStop {
    One,
    Follow,
}

async fn read_events(
    base_url: &str,
    after: u64,
    stop: ReadStop,
) -> Result<Option<String>, ClientError> {
    let mut live = EventStream::open(base_url, after).await?;
    let mut ctrl_c = std::pin::pin!(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    loop {
        let batch = tokio::select! {
            _ = &mut ctrl_c => return Ok(None),
            batch = live.next_batch() => batch?,
        };
        let Some(events) = batch else {
            return Ok(None);
        };
        for event in events {
            let line = format_envelope(&event);
            match stop {
                ReadStop::One => return Ok(Some(line)),
                ReadStop::Follow => write_line(&line)?,
            }
        }
    }
}

/// One open `GET /v1/events` body.
pub(crate) struct EventStream {
    stream: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<prost::bytes::Bytes, reqwest::Error>> + Send>,
    >,
    decoder: FrameDecoder,
    idle_timeout: Duration,
}

impl EventStream {
    /// Subscribe to events with a sequence greater than `after`.
    pub(crate) async fn open(base_url: &str, after: u64) -> Result<Self, ClientError> {
        let url = endpoint(base_url, &format!("/v1/events?after={after}"))?;
        Self::open_url(url).await
    }

    /// Subscribe to one conversation's event stream.
    pub(crate) async fn open_conversation(
        base_url: &str,
        conversation_id: &str,
        after: u64,
    ) -> Result<Self, ClientError> {
        let url =
            conversation_endpoint(base_url, conversation_id, &format!("/events?after={after}"))?;
        Self::open_url(url).await
    }

    async fn open_url(url: String) -> Result<Self, ClientError> {
        let response = stream_client()?
            .get(url)?
            .header("accept", EVENT_STREAM_CONTENT_TYPE)
            .send()
            .await
            .map_err(request_error)?;
        let status = response.status();
        if !status.is_success() {
            let (_status, bytes) = read_limited(response, 4096).await?;
            return Err(status_error(status.as_u16(), &bytes));
        }
        Ok(Self {
            stream: Box::pin(response.bytes_stream()),
            decoder: FrameDecoder::new(),
            idle_timeout: IDLE_EVENT_STREAM_TIMEOUT,
        })
    }

    /// Frames from the next HTTP chunk. `None` means the body ended.
    pub(crate) async fn next_batch(
        &mut self,
    ) -> Result<Option<Vec<AgentEventEnvelope>>, ClientError> {
        loop {
            let next = tokio::time::timeout(self.idle_timeout, self.stream.as_mut().next())
                .await
                .map_err(|_| ClientError::Timeout("idle event stream".to_string()))?;
            let Some(chunk) = next else {
                self.decoder.finish()?;
                return Ok(None);
            };
            let chunk = chunk.map_err(request_error)?;
            let mut events = Vec::new();
            for payload in self.decoder.push(&chunk)? {
                events.push(decode_message(&payload)?);
            }
            if !events.is_empty() {
                return Ok(Some(events));
            }
        }
    }
}

async fn post_slow(
    base_url: &str,
    command: &harn_protocol::v1::UiCommand,
) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/command", "client request");
    let url = endpoint(base_url, "/v1/command")?;
    let response = timed_client(Duration::from_secs(120))?
        .post(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .body(command.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    let ack = decode_message::<CommandAck>(&bytes)?;
    Ok(format_ack(&ack))
}

async fn post_command(
    base_url: &str,
    command: &harn_protocol::v1::UiCommand,
) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/command", "client request");
    post_ack(base_url, command)
        .await
        .map(|ack| format_ack(&ack))
        .inspect_err(|err| log_client_failure("/v1/command", err))
}

async fn post_ack(
    base_url: &str,
    command: &harn_protocol::v1::UiCommand,
) -> Result<CommandAck, ClientError> {
    let url = endpoint(base_url, "/v1/command")?;
    let response = short_client()?
        .post(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .body(command.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<CommandAck>(&bytes)?)
}

pub(crate) async fn post_conversation_command(
    base_url: &str,
    conversation_id: &str,
    command: &harn_protocol::v1::UiCommand,
) -> Result<CommandAck, ClientError> {
    let url = conversation_endpoint(base_url, conversation_id, "/command")?;
    let response = short_client()?
        .post(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .body(command.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(decode_message::<CommandAck>(&bytes)?)
}

fn conversation_endpoint(
    base_url: &str,
    conversation_id: &str,
    suffix: &str,
) -> Result<String, ClientError> {
    if conversation_id.is_empty()
        || conversation_id.len() > 128
        || conversation_id.chars().any(|ch| !ch.is_ascii_hexdigit())
    {
        return Err(ClientError::Url);
    }
    endpoint(
        base_url,
        &format!("/v1/conversations/{conversation_id}{suffix}"),
    )
}

struct AuthedClient {
    inner: reqwest::Client,
}

impl AuthedClient {
    fn get(&self, url: impl reqwest::IntoUrl) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.get(url))
    }

    fn post(&self, url: impl reqwest::IntoUrl) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.post(url))
    }

    fn put(&self, url: impl reqwest::IntoUrl) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.put(url))
    }

    fn delete(&self, url: impl reqwest::IntoUrl) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.delete(url))
    }

    fn authed(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, ClientError> {
        let token = crate::server::auth::read_bearer()
            .map_err(|err| ClientError::Setup(err.to_string()))?;
        Ok(builder.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}")))
    }
}

fn short_client() -> Result<AuthedClient, ClientError> {
    pooled(Duration::from_secs(5))
}

fn timed_client(timeout: Duration) -> Result<AuthedClient, ClientError> {
    pooled(timeout)
}

fn stream_client() -> Result<AuthedClient, ClientError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    Ok(AuthedClient {
        inner: shared_client(&CLIENT, None)?.clone(),
    })
}

fn pooled(timeout: Duration) -> Result<AuthedClient, ClientError> {
    static SHORT: OnceLock<reqwest::Client> = OnceLock::new();
    static SLOW: OnceLock<reqwest::Client> = OnceLock::new();
    let slot = if timeout == Duration::from_secs(5) {
        &SHORT
    } else {
        &SLOW
    };
    Ok(AuthedClient {
        inner: shared_client(slot, Some(timeout))?.clone(),
    })
}

fn shared_client(
    slot: &'static OnceLock<reqwest::Client>,
    timeout: Option<Duration>,
) -> Result<&'static reqwest::Client, ClientError> {
    if let Some(client) = slot.get() {
        return Ok(client);
    }
    let mut builder = base_builder();
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    let client = builder
        .build()
        .map_err(|err| ClientError::Setup(crate::fault::safe_error(&err)))?;
    Ok(slot.get_or_init(|| client))
}

fn base_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
}

async fn read_limited(
    response: reqwest::Response,
    limit: usize,
) -> Result<(reqwest::StatusCode, Vec<u8>), ClientError> {
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(ClientError::Frame);
    }
    let mut stream = response.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(request_error)?;
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(ClientError::Frame);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((status, buf))
}

fn endpoint(base_url: &str, path: &str) -> Result<String, ClientError> {
    let base = base_url.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(ClientError::Url);
    }
    if base.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ClientError::Url);
    }
    Ok(format!("{base}{path}"))
}

fn request_error(err: reqwest::Error) -> ClientError {
    let detail = crate::fault::safe_error(&err);
    if err.is_timeout() {
        ClientError::Timeout(detail)
    } else {
        ClientError::Connection(detail)
    }
}

fn status_error(status: u16, body: &[u8]) -> ClientError {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    let detail = if trimmed.is_empty() {
        String::new()
    } else {
        format!(": {}", crate::fault::sanitize(trimmed))
    };
    ClientError::Status { status, detail }
}

fn log_client_failure(path: &'static str, err: &ClientError) {
    tracing::warn!(error = %err, path, "client request failed");
}

fn new_command_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("cli-{}-{n}", std::process::id())
}

fn format_info(info: &ServerInfo) -> String {
    format!(
        "server_id={} version={} last_event_seq={} sessions_enabled={} session_id={} leaf_id={}",
        one_line(&info.server_id),
        one_line(&info.version),
        info.last_event_seq,
        info.sessions_enabled,
        one_line(&info.session_id),
        one_line(&info.leaf_id)
    )
}

fn format_ack(ack: &CommandAck) -> String {
    let mut line = format!(
        "command_id={} accepted={} event_seq={}",
        one_line(&ack.command_id),
        ack.accepted,
        ack.event_seq
    );
    if !ack.error.is_empty() {
        line.push_str(" error=");
        line.push_str(&one_line(&ack.error));
    }
    line
}

fn format_envelope(envelope: &AgentEventEnvelope) -> String {
    let body = match envelope
        .event
        .as_ref()
        .and_then(|event| event.event.as_ref())
    {
        Some(v1::agent_event::Event::Ready(ready)) => format!(
            "ready server_id={} version={}",
            one_line(&ready.server_id),
            one_line(&ready.version)
        ),
        Some(v1::agent_event::Event::Hello(hello)) => format!(
            "hello client={} version={} command_id={}",
            one_line(&hello.client_name),
            one_line(&hello.client_version),
            one_line(&hello.command_id)
        ),
        Some(v1::agent_event::Event::Pong(pong)) => format!(
            "pong nonce={} command_id={}",
            one_line(&pong.nonce),
            one_line(&pong.command_id)
        ),
        Some(v1::agent_event::Event::Error(error)) => {
            format!("error message={}", one_line(&error.message))
        }
        Some(v1::agent_event::Event::UserPrompt(event)) => format!(
            "user text={} command_id={}",
            one_line(&event.text),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Delta(event)) => format!(
            "delta text={} command_id={}",
            one_line(&event.text),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Reasoning(event)) => format!(
            "reasoning bytes={} command_id={}",
            event.text.len(),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Assistant(event)) => format!(
            "assistant text={} command_id={}",
            one_line(&event.text),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::Tool(event)) => format!(
            "tool phase={} name={} ok={} command_id={} error={} arguments={}",
            tool_phase(event.phase),
            one_line(&event.name),
            event.ok,
            one_line(&event.command_id),
            one_line(&event.error),
            one_line(&event.arguments)
        ),
        Some(v1::agent_event::Event::InputRequest(event)) => format!(
            "input request_id={} command_id={} prompt={}",
            one_line(&event.request_id),
            one_line(&event.command_id),
            one_line(&event.prompt)
        ),
        Some(v1::agent_event::Event::SessionChanged(event)) => format!(
            "session id={} reason={}",
            one_line(&event.session_id),
            event.reason
        ),
        Some(v1::agent_event::Event::PromptQueued(event)) => format!(
            "prompt queued command_id={} mode={}",
            one_line(&event.command_id),
            event.mode
        ),
        Some(v1::agent_event::Event::PromptStarted(event)) => format!(
            "prompt started command_id={} mode={}",
            one_line(&event.command_id),
            event.mode
        ),
        Some(v1::agent_event::Event::PromptCancelled(event)) => format!(
            "prompt cancelled command_id={}",
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::SubAgentUpdate(event)) => {
            let summary = event.summary.as_ref();
            format!(
                "sub-agent id={} state={} step={}",
                summary.map(|value| one_line(&value.id)).unwrap_or_default(),
                summary.map(|value| value.state).unwrap_or_default(),
                summary
                    .map(|value| one_line(&value.current_step))
                    .unwrap_or_default()
            )
        }
        Some(v1::agent_event::Event::ClientRequest(event)) => format!(
            "client request_id={} command_id={}",
            one_line(&event.request_id),
            one_line(&event.command_id)
        ),
        Some(v1::agent_event::Event::User(event)) => {
            let mut line = format!(
                "event name={} command_id={}",
                one_line(&event.name),
                one_line(&event.command_id)
            );
            line.push_str(&format_meta(&event.meta));
            line
        }
        None => "error message=empty event".to_string(),
    };
    format!(
        "seq={} source={} {body}",
        envelope.event_seq,
        one_line(&envelope.source)
    )
}

fn tool_phase(phase: i32) -> &'static str {
    match v1::ToolPhase::try_from(phase) {
        Ok(v1::ToolPhase::Call) => "call",
        Ok(v1::ToolPhase::Result) => "result",
        Ok(v1::ToolPhase::Blocked) => "blocked",
        _ => "unspecified",
    }
}

fn format_meta(meta: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = meta.keys().collect();
    keys.sort();
    let mut line = String::new();
    for key in keys {
        let Some(value) = meta.get(key) else {
            continue;
        };
        line.push_str(" meta.");
        line.push_str(&one_line(key));
        line.push('=');
        line.push_str(&one_line(value));
    }
    line
}

fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn write_line(line: &str) -> Result<(), ClientError> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}").map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    out.flush()
        .map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        EventStream, IDLE_EVENT_STREAM_TIMEOUT, format_ack, format_envelope, format_info, one_line,
        parse_meta,
    };
    use std::time::Duration;

    use harn_protocol::v1::{CommandAck, ServerInfo};
    use harn_protocol::{FrameDecoder, encode_frame, envelope, error_event};

    #[test]
    fn idle_event_stream_timeout_covers_a_full_run() {
        assert_eq!(
            IDLE_EVENT_STREAM_TIMEOUT,
            Duration::from_secs(crate::config::DEFAULT_RUN_TIMEOUT_SECS)
        );
        assert!(IDLE_EVENT_STREAM_TIMEOUT > Duration::from_secs(60));
    }

    fn event_frame() -> prost::bytes::Bytes {
        let event = envelope(1, "server", error_event("ready"));
        let frame = match encode_frame(&event) {
            Ok(frame) => frame,
            Err(err) => panic!("frame: {err}"),
        };
        prost::bytes::Bytes::from(frame)
    }

    fn stream_from(
        stream: impl futures_util::Stream<Item = Result<prost::bytes::Bytes, reqwest::Error>>
        + Send
        + 'static,
        idle_timeout: Duration,
    ) -> EventStream {
        EventStream {
            stream: Box::pin(stream),
            decoder: FrameDecoder::new(),
            idle_timeout,
        }
    }

    #[tokio::test]
    async fn next_batch_returns_an_event_after_silence() {
        let frame = event_frame();
        let stream = futures_util::stream::once(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(frame)
        });
        let mut live = stream_from(stream, Duration::from_secs(1));
        let batch = match live.next_batch().await {
            Ok(batch) => batch,
            Err(err) => panic!("batch: {err}"),
        };
        let events = match batch {
            Some(events) => events,
            None => panic!("events"),
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_seq, 1);
    }

    #[tokio::test]
    async fn next_batch_times_out_when_the_stream_stays_silent() {
        let stream = futures_util::stream::pending();
        let mut live = stream_from(stream, Duration::from_millis(40));
        let err = match live.next_batch().await {
            Ok(_) => panic!("timeout"),
            Err(err) => err,
        };
        assert!(
            matches!(err, super::ClientError::Timeout(message) if message == "idle event stream")
        );
    }

    #[test]
    fn display_lines_have_no_newline() {
        let info = format_info(&ServerInfo {
            server_id: "srv".to_string(),
            version: "0.1.0".to_string(),
            last_event_seq: 1,
            model: String::new(),
            thinking: String::new(),
            workspace: String::new(),
            session_id: "s1".to_string(),
            leaf_id: String::new(),
            sessions_enabled: true,
            context_tokens: 0,
            reasoning_levels: Vec::new(),
        });
        assert_eq!(
            info,
            "server_id=srv version=0.1.0 last_event_seq=1 sessions_enabled=true session_id=s1 leaf_id="
        );

        let ack = format_ack(&CommandAck {
            command_id: "c1".to_string(),
            accepted: false,
            event_seq: 1,
            error: "unknown command".to_string(),
            conversation_id: String::new(),
            code: 0,
        });
        assert_eq!(
            ack,
            "command_id=c1 accepted=false event_seq=1 error=unknown command"
        );

        let event = format_envelope(&envelope(4, "server", error_event("bad\nline")));
        assert_eq!(event, "seq=4 source=server error message=bad line");
        assert!(!event.contains('\n'));
        assert_eq!(one_line("a\r\nb"), "a  b");
    }

    #[test]
    fn parse_meta_keeps_pairs_and_rejects_a_bad_item() {
        let pairs = vec!["topic=build".to_string(), "empty=".to_string()];
        let meta = match parse_meta(&pairs) {
            Ok(meta) => meta,
            Err(err) => panic!("meta: {err}"),
        };
        assert_eq!(
            meta,
            vec![
                ("topic".to_string(), "build".to_string()),
                ("empty".to_string(), String::new())
            ]
        );
        let broken = vec!["topic".to_string()];
        assert!(parse_meta(&broken).is_err());
        let duplicate = vec!["topic=a".to_string(), "topic=b".to_string()];
        assert!(parse_meta(&duplicate).is_err());
    }
}
