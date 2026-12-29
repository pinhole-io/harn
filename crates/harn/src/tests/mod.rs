use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use harn_protocol::v1::{
    self, CommandAck, ConfigUpdateResult, ConfigView, CoreConfigUpdate, PluginEnableUpdate,
    PluginSettingUpdate, PluginSettingValue, ServerInfo, SessionSnapshot, UiCommand,
};
use harn_protocol::{
    FrameDecoder, fork_command, hello_command, new_session_command, set_model_command,
    submit_command,
};
use http_body_util::BodyExt;
use prost::Message;
use tokio::net::TcpListener;
use tower::ServiceExt;

use crate::client::{consume_event, fetch_info, post_hello, post_ping, post_send};
use crate::plugins::sessions::Sessions;
use crate::server::ServeError;
use crate::server::log::CommandOutcome;
use crate::server::routes::router;
use crate::server::state::{boot_state, boot_with};
use crate::turns::{
    Completer, CompleterError, ModelReply, PluginSettingDefault, PluginSettingKind,
    PluginSettingSpec, PluginSpec, StreamPiece, TurnPlugin,
};

mod body_session_tests;
mod internal_tests;
mod route_tests;
mod swarm_tests;

fn must<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("{what}: {err}"),
    }
}

async fn app() -> axum::Router {
    let state = match boot_state().await {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    router(state)
}

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = match app.clone().oneshot(request).await {
        Ok(response) => response,
        Err(err) => match err {},
    };
    let status = response.status();
    let collected = match BodyExt::collect(response.into_body()).await {
        Ok(collected) => collected,
        Err(err) => panic!("body: {err}"),
    };
    (status, collected.to_bytes().to_vec())
}

fn authorize(builder: axum::http::request::Builder) -> axum::http::request::Builder {
    builder.header(
        "authorization",
        format!("Bearer {}", crate::server::auth::TEST_BEARER),
    )
}

fn get(path: &str) -> Request<Body> {
    match authorize(Request::builder()).uri(path).body(Body::empty()) {
        Ok(request) => request,
        Err(err) => panic!("request: {err}"),
    }
}

fn delete(path: &str) -> Request<Body> {
    match authorize(Request::builder())
        .method("DELETE")
        .uri(path)
        .body(Body::empty())
    {
        Ok(request) => request,
        Err(err) => panic!("request: {err}"),
    }
}

fn post(path: &str, content_type: &str, body: Vec<u8>) -> Request<Body> {
    match authorize(Request::builder())
        .method("POST")
        .uri(path)
        .header("content-type", content_type)
        .body(Body::from(body))
    {
        Ok(request) => request,
        Err(err) => panic!("request: {err}"),
    }
}

fn put(path: &str, content_type: &str, body: Vec<u8>) -> Request<Body> {
    match authorize(Request::builder())
        .method("PUT")
        .uri(path)
        .header("content-type", content_type)
        .body(Body::from(body))
    {
        Ok(request) => request,
        Err(err) => panic!("request: {err}"),
    }
}

fn events(path: &str) -> Request<Body> {
    match authorize(Request::builder())
        .uri(path)
        .header("accept", harn_protocol::EVENT_STREAM_CONTENT_TYPE)
        .body(Body::empty())
    {
        Ok(request) => request,
        Err(err) => panic!("request: {err}"),
    }
}

struct TestServer {
    base: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<Result<(), ServeError>>,
}

impl TestServer {
    async fn start() -> Self {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err) => panic!("bind: {err}"),
        };
        let addr: SocketAddr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("local addr: {err}"),
        };
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let app = app().await;
        let join = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                })
                .await
                .map_err(|source| ServeError::Serve { source })
        });
        let server = Self {
            base: format!("http://{addr}"),
            stop: Some(stop_tx),
            join,
        };
        server.wait_ready().await;
        server
    }

    async fn wait_ready(&self) {
        for _ in 0..50 {
            if fetch_info(&self.base).await.is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("server did not accept connections");
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.join.abort();
    }
}

#[tokio::test]
async fn client_reads_info_hello_and_ping() {
    let server = TestServer::start().await;
    let info = must(fetch_info(&server.base).await, "info");
    assert!(info.contains("version=0.1.0"), "{info}");
    assert!(info.contains("last_event_seq=1"), "{info}");

    let hello = must(post_hello(&server.base, "cli").await, "hello");
    assert!(hello.contains("accepted=true"), "{hello}");
    assert!(hello.contains("event_seq=2"), "{hello}");

    let ping = must(post_ping(&server.base, "cli").await, "ping");
    assert!(ping.contains("accepted=true"), "{ping}");
    assert!(ping.contains("event_seq=3"), "{ping}");

    let info = must(fetch_info(&server.base).await, "info after");
    assert!(info.contains("last_event_seq=3"), "{info}");
}

#[tokio::test]
async fn client_sends_and_consumes_one_event() {
    let server = TestServer::start().await;
    let ack = must(
        post_send(&server.base, "note", "desk", &[("topic", "build")]).await,
        "send",
    );
    assert!(ack.contains("accepted=true"), "{ack}");
    assert!(ack.contains("event_seq=2"), "{ack}");

    let line = match consume_event(&server.base, 1).await {
        Ok(Some(line)) => line,
        Ok(None) => panic!("consume returned no event"),
        Err(err) => panic!("consume: {err}"),
    };
    assert!(
        line.starts_with("seq=2 source=desk event name=note "),
        "{line}"
    );
    assert!(line.contains("command_id="), "{line}");
    assert!(line.contains("meta.topic=build"), "{line}");
}

async fn read_payload(body: &mut Body) -> Vec<u8> {
    let mut decoder = FrameDecoder::new();
    loop {
        let next = match BodyExt::frame(&mut *body).await {
            Some(next) => next,
            None => panic!("event stream ended"),
        };
        let frame = match next {
            Ok(frame) => frame,
            Err(err) => panic!("frame: {err}"),
        };
        let data = match frame.into_data() {
            Ok(data) => data,
            Err(_) => panic!("expected a data frame"),
        };
        let payloads = match decoder.push(&data) {
            Ok(payloads) => payloads,
            Err(err) => panic!("decoder: {err}"),
        };
        if let Some(payload) = payloads.into_iter().next() {
            return payload;
        }
    }
}

struct Echo;

impl Completer for Echo {
    fn complete<'a>(
        &'a self,
        request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>,
    > {
        let lane = request.lane;
        Box::pin(async move {
            lane.push(StreamPiece::Text("hello".to_string()));
            Ok(ModelReply {
                text: "hello".to_string(),
                usage: None,
            })
        })
    }
}

const CONFIGURABLE_SETTINGS: &[PluginSettingSpec] = &[PluginSettingSpec {
    key: "enabled",
    label: "Enabled",
    description: "Enable test behavior.",
    kind: PluginSettingKind::Boolean,
    default: PluginSettingDefault::Boolean(false),
    environment: &[],
}];

struct Configurable;

impl TurnPlugin for Configurable {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("configurable").with_settings(CONFIGURABLE_SETTINGS)
    }
}

struct FocusCounter(Arc<AtomicUsize>);

impl TurnPlugin for FocusCounter {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("focus-counter")
    }

    fn focus_lost(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
        })
    }
}

struct ListedPlugin;

impl TurnPlugin for ListedPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("skills")
    }
}

fn unique_test_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
