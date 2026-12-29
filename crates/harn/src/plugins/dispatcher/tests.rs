use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::job::{DispatchError, DispatchRequest, JobStatus, MAX_PROMPT_BYTES, Recurrence};
use super::store::JobStore;
use super::{Dispatcher, DispatcherCoordinator};
use crate::plugins::sessions::Sessions;
use crate::turns::{
    Completer, CompleterError, CompletionRequest, ModelReply, StreamPiece, ToolPiece, ToolPoint,
    TurnPlugin,
};

const JANUARY_1_2025_MS: u64 = 1_735_689_600_000;
const JANUARY_2_2025_MS: u64 = JANUARY_1_2025_MS + 24 * 60 * 60 * 1_000;

struct Reply {
    calls: Arc<AtomicUsize>,
}

impl Completer for Reply {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if request
            .messages
            .iter()
            .any(|message| crate::turns::is_chooser_prompt(&message.text))
        {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"answer"}"#.to_string(),
                    usage: None,
                })
            });
        }
        let calls = Arc::clone(&self.calls);
        let lane = request.lane;
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            lane.push(StreamPiece::Text("done".to_string()));
            Ok(ModelReply {
                text: "done".to_string(),
                usage: None,
            })
        })
    }
}

fn request(id: &str) -> DispatchRequest {
    DispatchRequest {
        id: id.to_string(),
        name: Some("Morning review".to_string()),
        prompt: "Review the workspace.".to_string(),
        wake_at_ms: Some(JANUARY_1_2025_MS),
        delay_ms: None,
        interval_ms: None,
        rrule: None,
        timezone: None,
        max_runs: None,
        until_ms: None,
    }
}

fn temp_root(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "harn-dispatcher-{label}-{}-{}",
        std::process::id(),
        super::job::now_ms()
    ));
    if let Err(error) = fs::create_dir_all(&path) {
        panic!("temp directory: {error}");
    }
    path
}

#[test]
fn validates_one_shot_and_interval_schedules() {
    let one_shot = match request("one").validate(JANUARY_1_2025_MS) {
        Ok(job) => job,
        Err(error) => panic!("one shot: {}", error.message()),
    };
    assert_eq!(one_shot.next_run_at_ms, Some(JANUARY_1_2025_MS));
    assert!(matches!(one_shot.recurrence, Recurrence::OneShot { .. }));

    let mut recurring = request("interval");
    recurring.interval_ms = Some(60_000);
    recurring.max_runs = Some(3);
    let recurring = match recurring.validate(JANUARY_1_2025_MS) {
        Ok(job) => job,
        Err(error) => panic!("interval: {}", error.message()),
    };
    assert_eq!(
        recurring.next_after(JANUARY_1_2025_MS),
        Ok(Some(JANUARY_1_2025_MS + 60_000))
    );
}

#[test]
fn rejects_invalid_or_unbounded_input() {
    let mut invalid_id = request("bad id");
    assert_eq!(
        invalid_id.clone().validate(JANUARY_1_2025_MS),
        Err(DispatchError::InvalidId)
    );
    invalid_id.id = "valid".to_string();
    invalid_id.prompt = "x".repeat(MAX_PROMPT_BYTES + 1);
    assert_eq!(
        invalid_id.validate(JANUARY_1_2025_MS),
        Err(DispatchError::InvalidPrompt)
    );

    let mut too_fast = request("fast");
    too_fast.interval_ms = Some(999);
    too_fast.max_runs = Some(2);
    assert_eq!(
        too_fast.validate(JANUARY_1_2025_MS),
        Err(DispatchError::RecurrenceTooFrequent)
    );

    let mut unbounded_interval = request("forever-interval");
    unbounded_interval.interval_ms = Some(60_000);
    assert_eq!(
        unbounded_interval.validate(JANUARY_1_2025_MS),
        Err(DispatchError::UnboundedInterval)
    );

    let mut unbounded = request("forever");
    unbounded.rrule = Some("FREQ=DAILY".to_string());
    assert_eq!(
        unbounded.validate(JANUARY_1_2025_MS),
        Err(DispatchError::UnboundedRRule)
    );

    for rule in [
        "FREQ=DAILY;COUNT=0",
        "FREQ=DAILY;COUNT=2;UNTIL=20250103T000000Z",
        "FREQ=DAILY;UNTIL=20240101T000000Z",
    ] {
        let mut invalid = request("invalid-rule");
        invalid.rrule = Some(rule.to_string());
        assert_eq!(
            invalid.validate(JANUARY_1_2025_MS),
            Err(DispatchError::InvalidRRule),
            "{rule}"
        );
    }
}

#[test]
fn calculates_bounded_rrule_occurrences() {
    let mut daily = request("daily");
    daily.rrule = Some("FREQ=DAILY;COUNT=3".to_string());
    daily.timezone = Some("America/Los_Angeles".to_string());
    let daily = match daily.validate(JANUARY_1_2025_MS) {
        Ok(job) => job,
        Err(error) => panic!("rrule: {}", error.message()),
    };
    assert_eq!(
        daily.next_after(JANUARY_1_2025_MS),
        Ok(Some(JANUARY_2_2025_MS))
    );
    assert!(daily.next_after(JANUARY_2_2025_MS).ok().flatten().is_some());
    assert_eq!(
        daily
            .next_after(JANUARY_2_2025_MS + 24 * 60 * 60 * 1_000)
            .ok()
            .flatten(),
        None
    );
}

#[test]
fn rejects_invalid_timezones_and_fast_rrules() {
    let mut timezone = request("timezone");
    timezone.rrule = Some("FREQ=DAILY;COUNT=2".to_string());
    timezone.timezone = Some("not/a-zone".to_string());
    assert_eq!(
        timezone.validate(JANUARY_1_2025_MS),
        Err(DispatchError::InvalidTimezone)
    );

    let mut fast = request("fast-rule");
    fast.rrule = Some("FREQ=SECONDLY;COUNT=2".to_string());
    assert_eq!(
        fast.validate(JANUARY_1_2025_MS),
        Err(DispatchError::RecurrenceTooFrequent)
    );
}

#[test]
fn store_roundtrips_jobs() {
    let root = temp_root("roundtrip");
    let store = JobStore::new(&root);
    let job = match request("stored").validate(JANUARY_1_2025_MS) {
        Ok(job) => job,
        Err(error) => panic!("job: {}", error.message()),
    };
    let mut jobs = BTreeMap::new();
    jobs.insert(job.request.id.clone(), job.clone());
    if let Err(error) = store.save(&jobs) {
        panic!("save: {}", error.message());
    }
    let loaded = match store.load() {
        Ok(loaded) => loaded,
        Err(error) => panic!("load: {}", error.message()),
    };
    assert_eq!(loaded.get("stored"), Some(&job));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn recovers_interrupted_jobs_without_repeating_one_shots() {
    let mut one_shot = match request("one").validate(JANUARY_1_2025_MS) {
        Ok(job) => job,
        Err(error) => panic!("one shot: {}", error.message()),
    };
    one_shot.status = JobStatus::Running;
    assert_eq!(one_shot.recover(JANUARY_2_2025_MS), Ok(true));
    assert_eq!(one_shot.status, JobStatus::Failed);

    let mut interval_request = request("interval");
    interval_request.interval_ms = Some(60_000);
    interval_request.until_ms = Some(JANUARY_2_2025_MS + 60_000);
    let mut interval = match interval_request.validate(JANUARY_1_2025_MS) {
        Ok(job) => job,
        Err(error) => panic!("interval: {}", error.message()),
    };
    interval.status = JobStatus::Running;
    assert_eq!(interval.recover(JANUARY_2_2025_MS), Ok(true));
    assert_eq!(interval.status, JobStatus::Scheduled);
    assert!(
        interval
            .next_run_at_ms
            .is_some_and(|next| next > JANUARY_2_2025_MS)
    );
}

#[tokio::test]
async fn immediate_dispatch_creates_a_visible_conversation() {
    let root = temp_root("immediate");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let calls = Arc::new(AtomicUsize::new(0));
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::clone(&calls),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }

    let mut immediate = request("immediate");
    immediate.wake_at_ms = None;
    let view = match coordinator.dispatch(immediate).await {
        Ok(view) => view,
        Err(error) => panic!("dispatch: {}", error.message()),
    };
    assert_eq!(view.status, JobStatus::Completed);
    assert_eq!(view.reply.as_deref(), Some("done"));
    let conversation_id = view.last_conversation_id.clone().unwrap_or_default();
    assert!(!conversation_id.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let conversations = match state.conversations.list(false).await {
        Ok(conversations) => conversations,
        Err(error) => panic!("list conversations: {}", error.message()),
    };
    let conversation = match conversations
        .conversations
        .iter()
        .find(|conversation| conversation.id == conversation_id)
    {
        Some(conversation) => conversation,
        None => panic!("dispatcher conversation is missing"),
    };
    assert_eq!(
        conversation.origin,
        harn_protocol::v1::ConversationOrigin::Dispatcher as i32
    );

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn pause_resume_and_cancel_are_durable_operations() {
    let root = temp_root("lifecycle");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }

    let mut future = request("lifecycle");
    future.wake_at_ms = Some(super::job::now_ms() + 60_000);
    if let Err(error) = coordinator.dispatch(future.clone()).await {
        panic!("dispatch: {}", error.message());
    }
    assert!(coordinator.dispatch(future).await.is_ok());
    let mut conflict = request("lifecycle");
    conflict.prompt = "Different work.".to_string();
    assert!(matches!(
        coordinator.dispatch(conflict).await,
        Err(DispatchError::Conflict)
    ));
    let paused = match coordinator.pause("lifecycle").await {
        Ok(view) => view,
        Err(error) => panic!("pause: {}", error.message()),
    };
    assert_eq!(paused.status, JobStatus::Paused);
    let resumed = match coordinator.resume("lifecycle").await {
        Ok(view) => view,
        Err(error) => panic!("resume: {}", error.message()),
    };
    assert_eq!(resumed.status, JobStatus::Scheduled);
    let cancelled = match coordinator.cancel("lifecycle").await {
        Ok(view) => view,
        Err(error) => panic!("cancel: {}", error.message()),
    };
    assert_eq!(cancelled.id, "lifecycle");
    assert!(coordinator.list().await.is_ok_and(|jobs| jobs.is_empty()));

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_route_accepts_json_and_starts_work() {
    let root = temp_root("route");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }
    let app = super::route::router(Arc::clone(&coordinator)).with_state(state.clone());
    let request = match Request::builder()
        .method("POST")
        .uri("/v1/dispatch")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({
                "id": "route",
                "prompt": "Run from HTTP."
            })
            .to_string(),
        )) {
        Ok(request) => request,
        Err(error) => panic!("request: {error}"),
    };
    let response = match app.oneshot(request).await {
        Ok(response) => response,
        Err(error) => match error {},
    };
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = match response.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) => panic!("response body: {error}"),
    };
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => panic!("response JSON: {error}"),
    };
    assert_eq!(
        value.get("id").and_then(serde_json::Value::as_str),
        Some("route")
    );
    let _ = wait_for_completion(&coordinator, "route").await;

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn model_tools_create_list_and_cancel_a_schedule() {
    let root = temp_root("tools");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }

    let tools = Dispatcher::new(Arc::clone(&coordinator)).tools();
    let dispatch = match tools.iter().find(|tool| tool.spec().name == "dispatch") {
        Some(tool) => tool,
        None => panic!("dispatch tool is missing"),
    };
    let schedules = match tools.iter().find(|tool| tool.spec().name == "schedules") {
        Some(tool) => tool,
        None => panic!("schedules tool is missing"),
    };
    let created = match dispatch
        .call(serde_json::json!({
            "id": "tool-job",
            "prompt": "Run later.",
            "delay_ms": 60_000
        }))
        .await
    {
        Ok(value) => value,
        Err(error) => panic!("dispatch tool: {error}"),
    };
    assert_eq!(
        created.get("id").and_then(serde_json::Value::as_str),
        Some("tool-job")
    );
    let listed = match schedules.call(serde_json::json!({"action": "list"})).await {
        Ok(value) => value,
        Err(error) => panic!("list tool: {error}"),
    };
    assert_eq!(
        listed
            .get("schedules")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    if let Err(error) = schedules
        .call(serde_json::json!({"action": "cancel", "id": "tool-job"}))
        .await
    {
        panic!("cancel tool: {error}");
    }

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[test]
fn dispatch_tools_require_approval_and_hide_dispatch_for_scheduled_runs() {
    let root = temp_root("approval");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugin = Dispatcher::new(coordinator);
    let registrations = plugin.tool_registrations();
    assert_eq!(registrations.len(), 2);
    for registration in &registrations {
        assert!(registration.approval_resource.is_some());
        assert!(!registration.skip_approvals_allowed);
    }
    let Some(resource) = registrations[0].approval_resource.as_ref() else {
        panic!("approval resource");
    };
    assert_eq!(
        resource(&serde_json::json!({"id": "morning"})),
        "dispatcher://morning"
    );
    let names: Vec<String> = plugin
        .tools_for(true)
        .iter()
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(names, ["schedules"]);
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn failed_start_leaves_the_coordinator_unavailable() {
    let root = temp_root("start-fail");
    let store = root.join(".dispatcher");
    if let Err(error) = fs::create_dir_all(&store) {
        panic!("store directory: {error}");
    }
    if let Err(error) = fs::write(store.join("jobs.json"), b"{") {
        panic!("store file: {error}");
    }
    let coordinator = DispatcherCoordinator::new(root.clone());
    assert!(matches!(
        coordinator.start(std::sync::Weak::new()).await,
        Err(DispatchError::Store)
    ));
    assert!(matches!(
        coordinator.dispatch(request("after-fail")).await,
        Err(DispatchError::Unavailable)
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn dispatcher_origin_is_detected_from_the_session_store() {
    let root = temp_root("origin");
    let mut session = crate::plugins::sessions::Session::disk_with_origin(
        &root,
        "/work",
        crate::plugins::sessions::ConversationVisibility::User,
        crate::plugins::sessions::ConversationOrigin::Dispatcher,
    );
    if let Err(error) = session.persist_header() {
        panic!("persist header: {error}");
    }
    let coordinator = DispatcherCoordinator::new(root.clone());
    assert!(coordinator.conversation_is_dispatcher(session.id()));
    assert!(!coordinator.conversation_is_dispatcher("missing"));
    let _ = fs::remove_dir_all(root);
}

struct FailReply;

impl Completer for FailReply {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if request
            .messages
            .iter()
            .any(|message| crate::turns::is_chooser_prompt(&message.text))
        {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"answer"}"#.to_string(),
                    usage: None,
                })
            });
        }
        Box::pin(async { Err(CompleterError::Failed("model down".to_string())) })
    }
}

struct ToolReply;

impl Completer for ToolReply {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if request
            .messages
            .iter()
            .any(|message| crate::turns::is_chooser_prompt(&message.text))
        {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"answer"}"#.to_string(),
                    usage: None,
                })
            });
        }
        let lane = request.lane;
        Box::pin(async move {
            lane.push(StreamPiece::Tool(ToolPiece {
                name: "read".to_string(),
                point: ToolPoint::Result,
                ok: true,
                error: String::new(),
                arguments: "{}".to_string(),
                call_id: "call-child".to_string(),
                result: String::new(),
            }));
            lane.push(StreamPiece::Text("done".to_string()));
            Ok(ModelReply {
                text: "done".to_string(),
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn a_failed_one_shot_is_stored_on_the_child_session() {
    let root = temp_root("failed-shot");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(FailReply),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }
    let mut immediate = request("failed-shot");
    immediate.wake_at_ms = None;
    let view = match coordinator.dispatch(immediate).await {
        Ok(view) => view,
        Err(error) => panic!("dispatch: {}", error.message()),
    };
    assert_eq!(view.status, JobStatus::Failed);
    assert_eq!(view.last_error.as_deref(), Some("model down"));
    let conversation_id = view.last_conversation_id.clone().unwrap_or_default();
    let runtime = match state.conversations.runtime(&conversation_id).await {
        Ok(runtime) => runtime,
        Err(_) => panic!("child runtime"),
    };
    let snapshot = runtime.snapshot().await.unwrap_or_default();
    let stored = snapshot.entries.iter().any(|entry| {
        matches!(
            &entry.body,
            Some(harn_protocol::v1::session_entry::Body::Failure(failure))
                if failure.text == "model down"
        )
    });
    assert!(stored);

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_child_tool_is_copied_onto_the_parent_command() {
    let root = temp_root("mirror-shot");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(ToolReply),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }
    let parent = match state
        .conversations
        .create_with_origin(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
        )
        .await
    {
        Ok(parent) => parent,
        Err(_) => panic!("parent conversation"),
    };
    let (parent_id, _) = parent.session_ids().await;
    let mut immediate = request("mirror-shot");
    immediate.wake_at_ms = None;
    let view = match crate::turns::with_tool_parent(&parent_id, "parent-cmd", {
        let coordinator = Arc::clone(&coordinator);
        async move { coordinator.dispatch(immediate).await }
    })
    .await
    {
        Ok(view) => view,
        Err(error) => panic!("dispatch: {}", error.message()),
    };
    assert_eq!(view.status, JobStatus::Completed);
    let subscription = parent.subscribe(0).await;
    let mirrored = subscription.replay.iter().any(|event| {
        let Some(body) = decode_tool(&event.frame) else {
            return false;
        };
        body.owner == "Morning review" && body.name == "read" && body.command_id == "parent-cmd"
    });
    assert!(mirrored);

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

fn decode_tool(frame: &[u8]) -> Option<harn_protocol::v1::ToolEvent> {
    let mut decoder = harn_protocol::FrameDecoder::new();
    let payloads = decoder.push(frame).ok()?;
    let payload = payloads.first()?;
    let envelope =
        harn_protocol::decode_message::<harn_protocol::v1::AgentEventEnvelope>(payload).ok()?;
    match envelope.event.and_then(|event| event.event) {
        Some(harn_protocol::v1::agent_event::Event::Tool(tool)) => Some(tool),
        _ => None,
    }
}

async fn wait_for_completion(coordinator: &DispatcherCoordinator, id: &str) -> String {
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let jobs = match coordinator.list().await {
                Ok(jobs) => jobs,
                Err(error) => panic!("list schedules: {}", error.message()),
            };
            if let Some(job) = jobs.iter().find(|job| job.id == id)
                && job.status == JobStatus::Completed
            {
                return job.last_conversation_id.clone().unwrap_or_default();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    match result {
        Ok(conversation_id) if !conversation_id.is_empty() => conversation_id,
        Ok(_) => panic!("completed job has no conversation"),
        Err(_) => panic!("dispatch did not complete"),
    }
}

async fn started_dispatch(
    label: &str,
) -> (
    Arc<DispatcherCoordinator>,
    Arc<dyn superglue::tools::Tool>,
    PathBuf,
) {
    let root = temp_root(label);
    let coordinator = DispatcherCoordinator::new(root.clone());
    if let Err(error) = coordinator.start(std::sync::Weak::new()).await {
        panic!("start: {}", error.message());
    }
    let tool = Dispatcher::new(Arc::clone(&coordinator))
        .tools()
        .into_iter()
        .find(|tool| tool.spec().name == "dispatch")
        .unwrap_or_else(|| panic!("dispatch tool is missing"));
    (coordinator, tool, root)
}

fn rfc3339(ms: u64) -> String {
    let ms = i64::try_from(ms).unwrap_or_else(|error| panic!("ms: {error:?}"));
    jiff::Timestamp::from_millisecond(ms)
        .unwrap_or_else(|error| panic!("time: {error:?}"))
        .to_string()
}

#[tokio::test]
async fn dispatch_tool_schedules_after_a_delay_once() {
    let (coordinator, tool, root) = started_dispatch("delay").await;
    let input = serde_json::json!({"id": "later", "prompt": "Run later.", "delay_ms": 60_000});
    let first = tool
        .call(input.clone())
        .await
        .unwrap_or_else(|error| panic!("delay: {error}"));
    let created = first["created_at_ms"].as_u64().unwrap_or_default();
    assert_eq!(first["next_run_at_ms"].as_u64(), Some(created + 60_000));
    tokio::time::sleep(Duration::from_millis(5)).await;
    let again = tool
        .call(input)
        .await
        .unwrap_or_else(|error| panic!("repeat: {error}"));
    assert_eq!(again, first);
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_accepts_a_future_rfc3339_wake_time() {
    let (coordinator, tool, root) = started_dispatch("wake-at").await;
    let at = super::job::now_ms() + 120_000;
    let created = tool
        .call(serde_json::json!({"id": "at", "prompt": "Run then.", "wake_at": rfc3339(at)}))
        .await
        .unwrap_or_else(|error| panic!("wake_at: {error}"));
    assert_eq!(created["next_run_at_ms"].as_u64(), Some(at));
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_rejects_a_past_wake_time_for_a_new_job() {
    let (coordinator, tool, root) = started_dispatch("past").await;
    let past = rfc3339(super::job::now_ms() - 60_000);
    let refused = tool
        .call(serde_json::json!({"id": "past", "prompt": "Run then.", "wake_at": past}))
        .await;
    let error = refused
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(error.contains("in the future"), "{error}");
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_repeats_a_stored_job_after_its_wake_time() {
    let (coordinator, tool, root) = started_dispatch("repeat-past").await;
    let stored = request("stored");
    if let Err(error) = coordinator.dispatch(stored.clone()).await {
        panic!("store: {}", error.message());
    }
    let again = tool
        .call(serde_json::json!({
            "id": stored.id,
            "name": stored.name,
            "prompt": stored.prompt,
            "wake_at": rfc3339(JANUARY_1_2025_MS)
        }))
        .await
        .unwrap_or_else(|error| panic!("repeat: {error}"));
    assert_eq!(again["id"], "stored");
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_rejects_conflicting_and_malformed_times() {
    let (coordinator, tool, root) = started_dispatch("bad-times").await;
    let future = rfc3339(super::job::now_ms() + 60_000);
    for input in [
        serde_json::json!({"id": "a", "prompt": "x", "delay_ms": 60_000, "wake_at": future}),
        serde_json::json!({"id": "b", "prompt": "x", "delay_ms": 0}),
        serde_json::json!({"id": "c", "prompt": "x", "delay_ms": u64::MAX}),
        serde_json::json!({"id": "d", "prompt": "x", "wake_at": "2026-12-28T18:00:00"}),
        serde_json::json!({"id": "e", "prompt": "x", "wake_at_ms": super::job::now_ms() + 60_000}),
    ] {
        assert!(tool.call(input.clone()).await.is_err(), "{input}");
    }
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}
