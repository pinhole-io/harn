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

mod dispatch_failed_tests;
mod resume_tests;
mod tool_tests;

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
