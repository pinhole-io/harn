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
    assert!(super::host_is_blocked(&url));
    let metadata = match parse_url(&serde_json::json!({"url": "http://169.254.169.254/"})) {
        Ok(url) => url,
        Err(error) => panic!("metadata URL: {error}"),
    };
    assert!(super::host_is_blocked(&metadata));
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
    assert_eq!(MAX_BODY_BYTES, 10 * 1024 * 1024);
}
