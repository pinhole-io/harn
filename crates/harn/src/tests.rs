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

#[tokio::test]
async fn http_health_bad_body_idempotent_ack_and_replay() {
    let app = app().await;

    let (status, body) = call(&app, get("/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, br#"{"ok":true}"#);

    let (status, info_body) = call(&app, get("/v1/info")).await;
    assert_eq!(status, StatusCode::OK);
    let info = must(ServerInfo::decode(info_body.as_slice()), "info");
    assert_eq!(info.last_event_seq, 1);

    let (status, _) = call(&app, post("/v1/command", "text/plain", vec![1, 2, 3])).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let (status, text) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            vec![0xff, 0xff, 0xff],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text, b"invalid protobuf");

    let unknown = UiCommand {
        command_id: "u1".to_string(),
        source: String::new(),
        conversation_id: String::new(),
        command: None,
    };
    let (status, ack_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            unknown.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(ack_body.as_slice()), "ack");
    assert!(!ack.accepted);
    assert_eq!(ack.error, "unknown command");
    assert_eq!(ack.event_seq, 1);

    let hello = hello_command("same", "harn", "0.1.0", "cli");
    let (status, first_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            hello.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let first = must(CommandAck::decode(first_body.as_slice()), "first");
    let (status, second_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            hello.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let second = must(CommandAck::decode(second_body.as_slice()), "second");
    assert_eq!(first, second);
    assert!(first.accepted);
    assert_eq!(first.event_seq, 2);

    let (status, info_body) = call(&app, get("/v1/info")).await;
    assert_eq!(status, StatusCode::OK);
    let info = must(ServerInfo::decode(info_body.as_slice()), "info after");
    assert_eq!(info.last_event_seq, 2);

    let response = match app.clone().oneshot(events("/v1/events?after=1")).await {
        Ok(response) => response,
        Err(err) => match err {},
    };
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let payload = read_payload(&mut body).await;
    let envelope = must(
        harn_protocol::v1::AgentEventEnvelope::decode(payload.as_slice()),
        "replay",
    );
    assert_eq!(envelope.event_seq, 2);
    assert_eq!(envelope.source, "cli");

    let _ = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            harn_protocol::ping_command("live", "1", "cli").encode_to_vec(),
        ),
    )
    .await;
    let payload = read_payload(&mut body).await;
    let envelope = must(
        harn_protocol::v1::AgentEventEnvelope::decode(payload.as_slice()),
        "live",
    );
    assert_eq!(envelope.event_seq, 3);
    assert_eq!(envelope.source, "cli");
}

#[tokio::test]
async fn events_require_accept_and_oversize_body_is_rejected() {
    let app = app().await;
    let (status, _) = call(&app, get("/v1/events")).await;
    assert_eq!(status, StatusCode::NOT_ACCEPTABLE);

    let huge = vec![0u8; harn_protocol::MAX_FRAME_LEN + 1];
    let (status, _) = call(
        &app,
        post("/v1/command", harn_protocol::PROTOBUF_CONTENT_TYPE, huge),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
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

#[tokio::test]
async fn config_route_lists_and_persists_registered_plugin_settings() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let plugin: Arc<dyn TurnPlugin> = Arc::new(Configurable);
    let mut state =
        match boot_with(Arc::new(Echo), vec![plugin], Arc::clone(&model), thinking).await {
            Ok(state) => state,
            Err(error) => panic!("boot configurable plugin: {error}"),
        };
    let directory = std::env::temp_dir().join(format!(
        "harn-config-route-{}-{}",
        std::process::id(),
        unique_test_suffix()
    ));
    let path = directory.join("config.toml");
    let store = match crate::config::ConfigFileStore::load(path.clone()) {
        Ok(store) => store,
        Err(error) => panic!("config store: {error}"),
    };
    state.config_store = Some(Arc::new(store));
    let app = router(state);

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    let view = match ConfigView::decode(body.as_slice()) {
        Ok(view) => view,
        Err(error) => panic!("decode config view: {error}"),
    };
    assert_eq!(view.plugins.len(), 1);
    assert_eq!(view.plugins[0].id, "configurable");
    assert_eq!(view.plugins[0].settings.len(), 1);

    let update = PluginSettingUpdate {
        plugin_id: "configurable".to_string(),
        key: "enabled".to_string(),
        value: Some(PluginSettingValue {
            value: Some(v1::plugin_setting_value::Value::Boolean(true)),
        }),
    };
    let (status, body) = call(
        &app,
        put(
            "/v1/config",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = match ConfigUpdateResult::decode(body.as_slice()) {
        Ok(result) => result,
        Err(error) => panic!("decode config result: {error}"),
    };
    assert!(result.saved);
    assert!(result.restart_required);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("[plugin_settings.configurable]"));
    assert!(text.contains("enabled = true"));

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    let view = match ConfigView::decode(body.as_slice()) {
        Ok(view) => view,
        Err(error) => panic!("decode updated config view: {error}"),
    };
    assert_eq!(
        view.plugins[0].settings[0].source,
        v1::PluginSettingSource::File as i32
    );

    let invalid = PluginSettingUpdate {
        plugin_id: "configurable".to_string(),
        key: "unknown".to_string(),
        value: Some(PluginSettingValue {
            value: Some(v1::plugin_setting_value::Value::Boolean(true)),
        }),
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            invalid.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove config route directory: {error}");
    }
}

struct ListedPlugin;

impl TurnPlugin for ListedPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("skills")
    }
}

#[tokio::test]
async fn plugin_enable_route_rejects_an_unknown_id() {
    let mut state = match boot_state().await {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let mut registry = crate::turns::PluginRegistry::new();
    if let Err(error) = registry.register(Arc::new(ListedPlugin)) {
        panic!("register skills: {}", error.message);
    }
    state.plugin_registry = Arc::new(registry);
    let directory = std::env::temp_dir().join(format!(
        "harn-plugin-enable-route-{}-{}",
        std::process::id(),
        unique_test_suffix()
    ));
    if let Err(error) = std::fs::create_dir_all(&directory) {
        panic!("create plugin enable directory: {error}");
    }
    let path = directory.join("config.toml");
    let store = match crate::config::ConfigFileStore::load(path.clone()) {
        Ok(store) => store,
        Err(error) => panic!("config store: {error}"),
    };
    state.config_store = Some(Arc::new(store));
    let app = router(state);

    let unknown = PluginEnableUpdate {
        plugin_id: "missing".to_string(),
        enabled: true,
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/plugins",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            unknown.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let update = PluginEnableUpdate {
        plugin_id: "skills".to_string(),
        enabled: true,
    };
    let (status, body) = call(
        &app,
        put(
            "/v1/config/plugins",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    if std::env::var("HARN_PLUGINS")
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
    {
        assert_eq!(status, StatusCode::CONFLICT);
    } else {
        assert_eq!(status, StatusCode::OK);
        let result = match ConfigUpdateResult::decode(body.as_slice()) {
            Ok(result) => result,
            Err(error) => panic!("decode config result: {error}"),
        };
        assert!(result.saved);
        assert!(result.restart_required);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read persisted config: {error}"),
        };
        assert!(text.contains("skills"));
        let (status, body) = call(&app, get("/v1/config")).await;
        assert_eq!(status, StatusCode::OK);
        let view = match ConfigView::decode(body.as_slice()) {
            Ok(view) => view,
            Err(error) => panic!("decode config view: {error}"),
        };
        assert_eq!(view.plugins.len(), 1);
        assert!(view.plugins[0].enabled);
    }

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove plugin enable directory: {error}");
    }
}

#[tokio::test]
async fn core_config_route_persists_skip_approvals() {
    let mut state = match boot_state().await {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let directory = std::env::temp_dir().join(format!(
        "harn-core-config-route-{}-{}",
        std::process::id(),
        unique_test_suffix()
    ));
    let path = directory.join("config.toml");
    let store = match crate::config::ConfigFileStore::load(path.clone()) {
        Ok(store) => store,
        Err(error) => panic!("config store: {error}"),
    };
    state.config_store = Some(Arc::new(store));
    let app = router(state);

    let core = |body: Vec<u8>| match ConfigView::decode(body.as_slice()) {
        Ok(view) => view.core.map(|core| (core.skip_approvals, core.shell_host)),
        Err(error) => panic!("decode config view: {error}"),
    };
    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(core(body), Some((false, false)));

    let update = CoreConfigUpdate {
        skip_approvals: Some(true),
        shell_host: None,
        ..Default::default()
    };
    let (status, body) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = match ConfigUpdateResult::decode(body.as_slice()) {
        Ok(result) => result,
        Err(error) => panic!("decode config result: {error}"),
    };
    assert!(result.saved);
    assert!(result.restart_required);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("skip_approvals = true"));
    assert!(!text.contains("shell_host"));

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(core(body), Some((true, false)));

    let update = CoreConfigUpdate {
        skip_approvals: None,
        shell_host: Some(true),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("skip_approvals = true"));
    assert!(text.contains("shell_host = true"));

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(core(body), Some((true, true)));

    let (status, _) = call(
        &app,
        put("/v1/config/core", "application/json", b"{}".to_vec()),
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove core config route directory: {error}");
    }
}

#[tokio::test]
async fn core_config_route_persists_swarm_settings() {
    let mut state = match boot_state().await {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let directory = std::env::temp_dir().join(format!(
        "harn-core-swarm-route-{}-{}",
        std::process::id(),
        unique_test_suffix()
    ));
    let path = directory.join("config.toml");
    let store = match crate::config::ConfigFileStore::load(path.clone()) {
        Ok(store) => store,
        Err(error) => panic!("config store: {error}"),
    };
    state.config_store = Some(Arc::new(store));
    let app = router(state);

    let (status, body) = call(&app, get("/v1/config")).await;
    assert_eq!(status, StatusCode::OK);
    let view = match ConfigView::decode(body.as_slice()) {
        Ok(view) => view,
        Err(error) => panic!("decode config view: {error}"),
    };
    let core = view.core.unwrap_or_else(|| panic!("core settings"));
    assert_eq!(core.coordination.as_deref(), Some("single"));
    assert_eq!(core.max_parallel_agents, Some(3));
    assert_eq!(core.task_retries, Some(crate::config::DEFAULT_TASK_RETRIES));
    assert_eq!(core.max_tool_rounds, Some(50));
    assert_eq!(core.tool_loop_rounds, Some(250));
    assert_eq!(core.delegate_client_capabilities, Some(true));

    let update = CoreConfigUpdate {
        coordination: Some("orchestrate".to_string()),
        max_parallel_agents: Some(4),
        task_retries: Some(1),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            update.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read persisted config: {error}"),
    };
    assert!(text.contains("coordination = \"orchestrate\""));
    assert!(text.contains("max_parallel_agents = 4"));
    assert!(text.contains("task_retries = 1"));

    let accepted = CoreConfigUpdate {
        max_parallel_agents: Some(16),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            accepted.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read widened config: {error}"),
    };
    assert!(text.contains("max_parallel_agents = 16"));

    let rounds = CoreConfigUpdate {
        max_tool_rounds: Some(32),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rounds.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read tool-round config: {error}"),
    };
    assert!(text.contains("max_tool_rounds = 32"));

    let loop_rounds = CoreConfigUpdate {
        tool_loop_rounds: Some(16),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            loop_rounds.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read tool-loop config: {error}"),
    };
    assert!(text.contains("tool_loop_rounds = 16"));

    let delegation_off = CoreConfigUpdate {
        delegate_client_capabilities: Some(false),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            delegation_off.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read delegation config: {error}"),
    };
    assert!(text.contains("delegate_client_capabilities = false"));

    let delegation_on = CoreConfigUpdate {
        delegate_client_capabilities: Some(true),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            delegation_on.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => panic!("read delegation config: {error}"),
    };
    assert!(!text.contains("delegate_client_capabilities"));

    let rejected = CoreConfigUpdate {
        max_parallel_agents: Some(0),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rejected.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let rejected_rounds = CoreConfigUpdate {
        max_tool_rounds: Some(0),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rejected_rounds.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let rejected_loop = CoreConfigUpdate {
        tool_loop_rounds: Some(0),
        ..Default::default()
    };
    let (status, _) = call(
        &app,
        put(
            "/v1/config/core",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            rejected_loop.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    if let Err(error) = std::fs::remove_dir_all(directory) {
        panic!("remove core swarm route directory: {error}");
    }
}

fn unique_test_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

#[tokio::test]
async fn submit_lands_in_the_session_snapshot() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        Arc::clone(&model),
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    let app = router(state);
    let mut command = submit_command("c1", "note", "cli");
    let Some(harn_protocol::v1::ui_command::Command::Submit(submit)) = command.command.as_mut()
    else {
        panic!("submit command missing");
    };
    submit.images.push(harn_protocol::v1::ImageAttachment {
        data: match base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
        ) {
            Ok(data) => data,
            Err(err) => panic!("test image: {err}"),
        },
        media_type: "image/png".to_string(),
        filename: "test.png".to_string(),
    });
    let (status, ack_body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            command.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(ack_body.as_slice()), "ack");
    assert!(ack.accepted, "{}", ack.error);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let (status, body) = call(&app, get("/v1/session")).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = must(SessionSnapshot::decode(body.as_slice()), "session");
        let texts: Vec<&str> = snapshot
            .entries
            .iter()
            .filter_map(|entry| match entry.body.as_ref() {
                Some(harn_protocol::v1::session_entry::Body::User(user)) => {
                    Some(user.text.as_str())
                }
                Some(harn_protocol::v1::session_entry::Body::Assistant(reply)) => {
                    Some(reply.text.as_str())
                }
                _ => None,
            })
            .collect();
        let has_image = snapshot.entries.iter().any(|entry| {
            matches!(
                entry.body.as_ref(),
                Some(harn_protocol::v1::session_entry::Body::User(user))
                    if user.images.len() == 1
                        && user.images[0].filename == "test.png"
            )
        });
        if texts == ["note", "hello"] && has_image {
            return;
        }
        if tokio::time::Instant::now() > deadline {
            panic!("session entries: {texts:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn conversation_focus_notifies_the_previous_runtime() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let focus_losses = Arc::new(AtomicUsize::new(0));
    let state = match boot_with(
        Arc::new(Echo),
        vec![
            Arc::new(Sessions::memory("test")),
            Arc::new(FocusCounter(Arc::clone(&focus_losses))),
        ],
        model,
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    let app = router(state);

    let mut ids = Vec::new();
    for _ in 0..2 {
        let (status, body) = call(
            &app,
            post(
                "/v1/conversations",
                harn_protocol::PROTOBUF_CONTENT_TYPE,
                harn_protocol::v1::CreateConversation {
                    visibility: harn_protocol::v1::ConversationVisibility::User as i32,
                    ..Default::default()
                }
                .encode_to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        ids.push(
            must(
                harn_protocol::v1::ConversationRef::decode(body.as_slice()),
                "user conversation",
            )
            .id,
        );
    }

    let first = format!("/v1/conversations/{}/focus", ids[0]);
    let second = format!("/v1/conversations/{}/focus", ids[1]);
    let (status, _) = call(&app, put(&first, "application/octet-stream", Vec::new())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(focus_losses.load(Ordering::SeqCst), 0);

    let (status, _) = call(&app, put(&second, "application/octet-stream", Vec::new())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(focus_losses.load(Ordering::SeqCst), 1);

    let (status, _) = call(&app, put(&second, "application/octet-stream", Vec::new())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(focus_losses.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn conversation_routes_isolate_internal_work_and_events() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        Arc::clone(&model),
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(err) => panic!("boot: {err}"),
    };
    let app = router(state);

    let (status, _) = call(&app, get("/v1/conversations/not-valid")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &app,
        post(
            "/v1/conversations",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            harn_protocol::v1::CreateConversation {
                visibility: harn_protocol::v1::ConversationVisibility::User as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let user = must(
        harn_protocol::v1::ConversationRef::decode(body.as_slice()),
        "user conversation",
    );

    let (status, body) = call(
        &app,
        post(
            "/v1/conversations",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            harn_protocol::v1::CreateConversation {
                visibility: harn_protocol::v1::ConversationVisibility::Internal as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let internal = must(
        harn_protocol::v1::ConversationRef::decode(body.as_slice()),
        "internal conversation",
    );
    assert_ne!(user.id, internal.id);

    let (status, body) = call(&app, get("/v1/conversations")).await;
    assert_eq!(status, StatusCode::OK);
    let visible = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "conversation list",
    );
    assert!(visible.conversations.iter().any(|item| item.id == user.id));
    assert!(
        !visible
            .conversations
            .iter()
            .any(|item| item.id == internal.id)
    );

    let (status, body) = call(&app, get("/v1/conversations?include_internal=true")).await;
    assert_eq!(status, StatusCode::OK);
    let all = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "all conversations",
    );
    assert!(all.conversations.iter().any(|item| item.id == internal.id));

    let event_path = format!("/v1/conversations/{}/events?after=0", user.id);
    let response = match app.clone().oneshot(events(&event_path)).await {
        Ok(response) => response,
        Err(err) => match err {},
    };
    assert_eq!(response.status(), StatusCode::OK);
    let mut event_body = response.into_body();
    let command_path = format!("/v1/conversations/{}/command", user.id);
    let (status, ack_body) = call(
        &app,
        post(
            &command_path,
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            submit_command("conversation-submit", "internal route", "tui").encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(ack_body.as_slice()), "conversation ack");
    assert!(ack.accepted, "{}", ack.error);
    assert_eq!(ack.conversation_id, user.id);

    let payload = read_payload(&mut event_body).await;
    let envelope = must(
        harn_protocol::v1::AgentEventEnvelope::decode(payload.as_slice()),
        "conversation event",
    );
    assert_eq!(envelope.conversation_id, user.id);

    let snapshot_path = format!("/v1/conversations/{}", user.id);
    let mut source_entry = None;
    for _ in 0..100 {
        let (status, body) = call(&app, get(&snapshot_path)).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = must(
            harn_protocol::v1::ConversationSnapshot::decode(body.as_slice()),
            "conversation snapshot",
        );
        assert!(snapshot.last_event_seq > 0);
        assert_eq!(
            snapshot
                .summary
                .as_ref()
                .map(|summary| summary.preview.as_str()),
            Some("internal route")
        );
        if let Some(entry) = snapshot
            .transcript
            .as_ref()
            .and_then(|transcript| transcript.entries.first())
        {
            source_entry = Some(entry.id.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let source_entry = match source_entry {
        Some(entry) => entry,
        None => panic!("conversation did not commit"),
    };
    let fork_command_path = format!("/v1/conversations/{}/command", user.id);
    let (status, body) = call(
        &app,
        post(
            &fork_command_path,
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            fork_command("fork-1", &source_entry, "tui").encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fork_ack = must(CommandAck::decode(body.as_slice()), "fork ack");
    assert!(fork_ack.accepted, "{}", fork_ack.error);
    assert_ne!(fork_ack.conversation_id, user.id);
    let fork_snapshot_path = format!("/v1/conversations/{}", fork_ack.conversation_id);
    let (status, body) = call(&app, get(&fork_snapshot_path)).await;
    assert_eq!(status, StatusCode::OK);
    let forked = must(
        harn_protocol::v1::ConversationSnapshot::decode(body.as_slice()),
        "forked snapshot",
    );
    assert_eq!(
        forked
            .transcript
            .as_ref()
            .map(|transcript| transcript.entries.len()),
        Some(1)
    );

    for _ in 0..100 {
        let (status, body) = call(&app, get(&snapshot_path)).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = must(
            harn_protocol::v1::ConversationSnapshot::decode(body.as_slice()),
            "conversation state",
        );
        if snapshot.turn_state == harn_protocol::v1::ConversationTurnState::Idle as i32 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let (status, _) = call(&app, delete("/v1/conversations")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(&app, get("/v1/conversations")).await;
    assert_eq!(status, StatusCode::OK);
    let visible = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "cleared conversation list",
    );
    assert!(visible.conversations.is_empty());
    let (status, body) = call(&app, get("/v1/conversations?include_internal=true")).await;
    assert_eq!(status, StatusCode::OK);
    let all = must(
        harn_protocol::v1::ConversationList::decode(body.as_slice()),
        "internal conversation list",
    );
    assert!(all.conversations.iter().any(|item| item.id == internal.id));
}

#[tokio::test]
async fn selected_model_becomes_the_default_for_new_conversations() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        model,
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let first = match state
        .conversations
        .create(crate::plugins::sessions::ConversationVisibility::User)
        .await
    {
        Ok(runtime) => runtime,
        Err(error) => panic!("create first conversation: {error:?}"),
    };
    let (first_id, _) = first.session_ids().await;
    let outcome = match state
        .conversations
        .handle(
            &first_id,
            set_model_command("model-1", "openrouter:deepseek/test", "tui"),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => panic!("set model: {error:?}"),
    };
    match outcome {
        CommandOutcome::Ack(ack) => assert!(ack.accepted, "{}", ack.error),
        CommandOutcome::BadRequest(error) => panic!("set model: {error}"),
    }
    assert_eq!(
        state.conversations.default_model(),
        "openrouter:deepseek/test"
    );

    let second = match state
        .conversations
        .create(crate::plugins::sessions::ConversationVisibility::User)
        .await
    {
        Ok(runtime) => runtime,
        Err(error) => panic!("create second conversation: {error:?}"),
    };
    assert_eq!(second.current_model(), "openrouter:deepseek/test");
}

#[tokio::test]
async fn disabled_sessions_have_no_route_and_reject_commands() {
    let app = app().await;
    let (status, _) = call(&app, get("/v1/session")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, get("/v1/conversations")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let command = new_session_command("new-1", "cli");
    let (status, body) = call(
        &app,
        post(
            "/v1/command",
            harn_protocol::PROTOBUF_CONTENT_TYPE,
            command.encode_to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack = must(CommandAck::decode(body.as_slice()), "ack");
    assert!(!ack.accepted);
    assert_eq!(ack.error, "sessions plugin is disabled");
}

#[tokio::test]
async fn info_reports_sessions_enabled_when_sessions_plugin_is_active() {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let state = match boot_with(
        Arc::new(Echo),
        vec![Arc::new(Sessions::memory("test"))],
        model,
        thinking,
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    let app = router(state);
    let (status, info_body) = call(&app, get("/v1/info")).await;
    assert_eq!(status, StatusCode::OK);
    let info = must(ServerInfo::decode(info_body.as_slice()), "info");
    assert!(info.sessions_enabled);
    assert!(!info.session_id.is_empty());
}
