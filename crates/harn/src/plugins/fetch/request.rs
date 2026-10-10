use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

const TOOL_NAME: &str = "fetch";
const MAX_URL_BYTES: usize = 8 * 1024;
pub(crate) const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const MAX_CONTENT_TYPE_BYTES: usize = 256;
const MAX_REDIRECTS: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

const INVALID_ARGUMENTS: &str = "invalid arguments";
const INVALID_URL: &str = "invalid URL";
const UNSUPPORTED_SCHEME: &str = "URL must use http or https";
const URL_TOO_LARGE: &str = "URL too large";
const URL_CREDENTIALS: &str = "URL credentials are not allowed";
const REQUEST_FAILED: &str = "request failed";
const RESPONSE_TOO_LARGE: &str = "response too large";
const RESPONSE_READ_FAILED: &str = "response read failed";
const RESPONSE_URL_TOO_LARGE: &str = "response URL too large";

pub(crate) struct FetchTool;

#[async_trait::async_trait]
impl Tool for FetchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            TOOL_NAME,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string"}
                },
                "required": ["url"],
                "additionalProperties": false
            }),
        )
        .with_description(
            "Fetch an HTTP or HTTPS URL and return its status, content type, and bounded text body.",
        )
    }

    fn context_policy(&self) -> ToolContextPolicy {
        ToolContextPolicy::Inline
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let url = match parse_url(&arguments) {
            Ok(url) => url,
            Err(error) => return Ok(failure(error)),
        };
        let client = match reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
            .build()
        {
            Ok(client) => client,
            Err(_) => return Ok(failure(REQUEST_FAILED)),
        };
        let response = match client.get(url).timeout(REQUEST_TIMEOUT).send().await {
            Ok(response) => response,
            Err(_) => return Ok(failure(REQUEST_FAILED)),
        };
        let status = response.status().as_u16();
        let final_url = response.url().to_string();
        if final_url.len() > MAX_URL_BYTES {
            return Ok(failure(RESPONSE_URL_TOO_LARGE));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .chars()
                    .take(MAX_CONTENT_TYPE_BYTES)
                    .collect::<String>()
            });
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY_BYTES as u64)
        {
            return Ok(failure(RESPONSE_TOO_LARGE));
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(_) => return Ok(failure(RESPONSE_READ_FAILED)),
            };
            if body.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
                return Ok(failure(RESPONSE_TOO_LARGE));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(serde_json::json!({
            "ok": true,
            "status": status,
            "url": final_url,
            "content_type": content_type,
            "text": String::from_utf8_lossy(&body)
        }))
    }
}

pub(crate) fn parse_url(arguments: &serde_json::Value) -> Result<Url, &'static str> {
    let Some(object) = arguments.as_object() else {
        return Err(INVALID_ARGUMENTS);
    };
    let Some(raw) = object.get("url").and_then(serde_json::Value::as_str) else {
        return Err(INVALID_ARGUMENTS);
    };
    if raw.is_empty() {
        return Err(INVALID_URL);
    }
    if raw.len() > MAX_URL_BYTES {
        return Err(URL_TOO_LARGE);
    }
    if raw.chars().any(char::is_control) {
        return Err(INVALID_URL);
    }
    let url = Url::parse(raw).map_err(|_| INVALID_URL)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UNSUPPORTED_SCHEME);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(URL_CREDENTIALS);
    }
    Ok(url)
}

fn failure(error: &'static str) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "error": error
    })
}
