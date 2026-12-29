use super::types::AuthedClient;
use super::*;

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

pub(super) async fn post_slow(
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

pub(super) async fn post_command(
    base_url: &str,
    command: &harn_protocol::v1::UiCommand,
) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/command", "client request");
    post_ack(base_url, command)
        .await
        .map(|ack| format_ack(&ack))
        .inspect_err(|err| log_client_failure("/v1/command", err))
}

pub(super) async fn post_ack(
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

pub(super) fn conversation_endpoint(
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

pub(super) fn short_client() -> Result<AuthedClient, ClientError> {
    pooled(Duration::from_secs(5))
}

pub(super) fn timed_client(timeout: Duration) -> Result<AuthedClient, ClientError> {
    pooled(timeout)
}

pub(super) fn stream_client() -> Result<AuthedClient, ClientError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    Ok(AuthedClient {
        inner: shared_client(&CLIENT, None)?.clone(),
    })
}

pub(super) fn pooled(timeout: Duration) -> Result<AuthedClient, ClientError> {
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

pub(super) fn shared_client(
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

pub(super) fn base_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
}

pub(super) async fn read_limited(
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

pub(super) fn endpoint(base_url: &str, path: &str) -> Result<String, ClientError> {
    let base = base_url.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(ClientError::Url);
    }
    if base.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ClientError::Url);
    }
    Ok(format!("{base}{path}"))
}

pub(super) fn request_error(err: reqwest::Error) -> ClientError {
    let detail = crate::fault::safe_error(&err);
    if err.is_timeout() {
        ClientError::Timeout(detail)
    } else {
        ClientError::Connection(detail)
    }
}

pub(super) fn status_error(status: u16, body: &[u8]) -> ClientError {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    let detail = if trimmed.is_empty() {
        String::new()
    } else {
        format!(": {}", crate::fault::sanitize(trimmed))
    };
    ClientError::Status { status, detail }
}

pub(super) fn log_client_failure(path: &'static str, err: &ClientError) {
    tracing::warn!(error = %err, path, "client request failed");
}

pub(super) fn new_command_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("cli-{}-{n}", std::process::id())
}
