//! Fetch text from an HTTP or HTTPS URL.
//!
//! The default configuration enables this plugin. It can reach private-network services.

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

use crate::turns::TurnPlugin;

/// Plugin id. The default config enables this id.
pub(crate) const ID: &str = "fetch";

const TOOL_NAME: &str = "fetch";
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;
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

/// Plugin that adds the model-callable `fetch` tool.
pub(crate) struct Fetch;

impl Fetch {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl TurnPlugin for Fetch {
    fn id(&self) -> &'static str {
        ID
    }

    fn tools(&self) -> Vec<std::sync::Arc<dyn Tool>> {
        vec![std::sync::Arc::new(FetchTool)]
    }
}

struct FetchTool;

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

fn parse_url(arguments: &serde_json::Value) -> Result<Url, &'static str> {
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

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{StatusCode, header};
    use axum::routing::get;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use superglue::tools::Tool;

    use super::{FetchTool, MAX_BODY_BYTES, parse_url};

    async fn spawn_server(
        body: String,
        status: StatusCode,
    ) -> (std::net::SocketAddr, oneshot::Sender<()>) {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) => panic!("bind test server: {error}"),
        };
        let address = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => panic!("test server address: {error}"),
        };
        let (shutdown, signal) = oneshot::channel();
        let app = Router::new().route(
            "/",
            get(move || {
                let body = body.clone();
                async move { (status, [(header::CONTENT_TYPE, "text/plain")], body) }
            }),
        );
        let _server = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = signal.await;
                })
                .await;
        });
        (address, shutdown)
    }

    async fn call(arguments: serde_json::Value) -> serde_json::Value {
        match FetchTool.call(arguments).await {
            Ok(value) => value,
            Err(error) => panic!("fetch tool: {error}"),
        }
    }

    #[test]
    fn accepts_http_and_https_urls() {
        let http = match parse_url(&serde_json::json!({"url": "http://127.0.0.1:4097"})) {
            Ok(url) => url,
            Err(error) => panic!("http URL: {error}"),
        };
        assert_eq!(http.scheme(), "http");
        let https = match parse_url(&serde_json::json!({"url": "https://example.com/path"})) {
            Ok(url) => url,
            Err(error) => panic!("https URL: {error}"),
        };
        assert_eq!(https.scheme(), "https");
    }

    #[test]
    fn accepts_private_network_urls() {
        let url = match parse_url(&serde_json::json!({"url": "http://10.0.0.1:8080/metadata"})) {
            Ok(url) => url,
            Err(error) => panic!("private URL: {error}"),
        };
        assert_eq!(url.host_str(), Some("10.0.0.1"));
    }

    #[test]
    fn rejects_invalid_url_arguments() {
        for arguments in [
            serde_json::json!({}),
            serde_json::json!({"url": ""}),
            serde_json::json!({"url": "not a URL"}),
            serde_json::json!({"url": "file:///etc/passwd"}),
            serde_json::json!({"url": "https://user:password@example.com"}),
        ] {
            assert!(parse_url(&arguments).is_err(), "{arguments}");
        }
    }

    #[test]
    fn rejects_an_oversized_url() {
        let url = format!("https://example.com/{}", "x".repeat(8 * 1024));
        assert!(parse_url(&serde_json::json!({"url": url})).is_err());
    }

    #[tokio::test]
    async fn fetches_status_content_type_and_text() {
        let (address, shutdown) = spawn_server("hello".to_string(), StatusCode::CREATED).await;
        let value = call(serde_json::json!({"url": format!("http://{address}/")})).await;
        assert_eq!(
            value.get("ok").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            value.get("status").and_then(serde_json::Value::as_u64),
            Some(201)
        );
        assert_eq!(
            value
                .get("content_type")
                .and_then(serde_json::Value::as_str),
            Some("text/plain")
        );
        assert_eq!(
            value.get("text").and_then(serde_json::Value::as_str),
            Some("hello")
        );
        if shutdown.send(()).is_err() {
            panic!("test server stopped early");
        }
    }

    #[tokio::test]
    async fn rejects_an_oversized_response() {
        let body = "x".repeat(MAX_BODY_BYTES + 1);
        let (address, shutdown) = spawn_server(body, StatusCode::OK).await;
        let value = call(serde_json::json!({"url": format!("http://{address}/")})).await;
        assert_eq!(
            value,
            serde_json::json!({"ok": false, "error": "response too large"})
        );
        if shutdown.send(()).is_err() {
            panic!("test server stopped early");
        }
    }

    #[tokio::test]
    async fn reports_transport_failures_without_the_target_url() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) => panic!("bind unused port: {error}"),
        };
        let address = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => panic!("unused port address: {error}"),
        };
        drop(listener);
        let value = call(serde_json::json!({"url": format!("http://{address}/")})).await;
        assert_eq!(
            value,
            serde_json::json!({"ok": false, "error": "request failed"})
        );
        assert!(!value.to_string().contains(&address.to_string()), "{value}");
    }

    #[test]
    fn tool_uses_inline_context() {
        let tool = FetchTool;
        assert_eq!(
            tool.context_policy(),
            superglue::tools::ToolContextPolicy::Inline
        );
        assert_eq!(MAX_BODY_BYTES, 256 * 1024);
    }
}
