//! Prompt-cache eval for the `harn` turn machine.
//!
//! `cargo test -p harn --lib turns::evals::cache -- --ignored --nocapture`
//! runs the live eval.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_protocol::submit_command;
use harn_protocol::v1;
use jig::cache_eval::{
    CacheReport, CaptureServer, RECALL_FACT, Reply, UsageLog, check_calls, check_context_followed,
    check_history, check_layout, check_recall, check_turns, prefix_reuse,
};
use serde_json::json;

use super::harness::{EvalOptions, EvalSession, decode_live, open, scratch};
use crate::config::{CoordinationMode, DEFAULT_MODEL, DEFAULT_THINKING};
use crate::server::log::CommandOutcome;
use crate::turns::completion::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply,
};
use crate::turns::{ChooserPick, SuperGlueCompleter};

const READ_LANE: &str = "read";
const OTHER_LANE: &str = "research";

/// Sends each turn to the real completer on a lane that the eval picks.
struct LaneProbe {
    inner: SuperGlueCompleter,
    lane: Mutex<&'static str>,
}

impl LaneProbe {
    fn new(inner: SuperGlueCompleter) -> Arc<Self> {
        Arc::new(Self {
            inner,
            lane: Mutex::new(READ_LANE),
        })
    }

    fn use_lane(&self, lane: &'static str) {
        *self.lane.lock().unwrap_or_else(|e| e.into_inner()) = lane;
    }
}

impl Completer for LaneProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        self.inner.complete(request)
    }

    fn choose<'a>(
        &'a self,
        _request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        let lane = *self.lane.lock().unwrap_or_else(|e| e.into_inner());
        Box::pin(async move {
            Ok(ChooserPick {
                workflow_id: Some("chat".to_string()),
                lane: Some(lane.to_string()),
            })
        })
    }
}

fn completer() -> SuperGlueCompleter {
    SuperGlueCompleter::new(
        Arc::new(Mutex::new(DEFAULT_MODEL.to_string())),
        Arc::new(Mutex::new(DEFAULT_THINKING.to_string())),
        8,
    )
    .unwrap_or_else(|error| panic!("completer: {error}"))
}

async fn session(probe: &Arc<LaneProbe>, root: &std::path::Path) -> EvalSession {
    std::fs::write(root.join("dock.md"), "The north dock code is QX-82.\n")
        .unwrap_or_else(|error| panic!("fixture: {error:?}"));
    open(
        Arc::clone(probe) as Arc<dyn Completer>,
        root,
        EvalOptions::plain(CoordinationMode::Single, 8, 4),
    )
    .await
}

/// Run one turn and return its reply and the tools it called.
async fn turn(session: &mut EvalSession, id: usize, prompt: &str) -> (String, Vec<String>) {
    let hub = Arc::clone(&session.hub);
    let live = &mut session.live;
    let watch = async {
        let mut tools = Vec::new();
        loop {
            let event = live
                .recv()
                .await
                .unwrap_or_else(|error| panic!("live: {error}"));
            match decode_live(&event).event.and_then(|event| event.event) {
                Some(v1::agent_event::Event::Tool(tool))
                    if tool.phase == v1::ToolPhase::Call as i32 =>
                {
                    tools.push(tool.name);
                }
                Some(v1::agent_event::Event::Assistant(event)) => return (event.text, tools),
                Some(v1::agent_event::Event::Error(event)) => {
                    panic!("turn {id} failed: {}", event.message)
                }
                _ => {}
            }
        }
    };
    let run = async {
        tokio::join!(
            hub.handle(submit_command(&format!("c{id}"), prompt, "cli")),
            watch
        )
    };
    let (outcome, reply) = tokio::time::timeout(Duration::from_secs(120), run)
        .await
        .unwrap_or_else(|_| panic!("turn {id} timed out"));
    match outcome {
        CommandOutcome::Ack(ack) => assert!(ack.accepted, "{}", ack.error),
        CommandOutcome::BadRequest(reason) => panic!("bad request: {reason}"),
    }
    reply
}

fn pass(result: Result<(), jig::cache_eval::CacheViolation>) {
    if let Err(violation) = result {
        panic!("{violation}");
    }
}

#[tokio::test]
async fn same_lane_turns_reuse_the_prefix() {
    let server = CaptureServer::start(|_, call| {
        let start = call.current_user_index().unwrap_or(0);
        if call.tool_names.iter().any(|name| name == "read")
            && !call.history[start..].iter().any(|s| s.tool_result)
        {
            Reply::tool("read", json!({ "path": "dock.md" }))
        } else {
            Reply::text("The north dock code is QX-82.")
        }
    })
    .await
    .unwrap_or_else(|error| panic!("capture server: {error}"));
    let mut inner = completer();
    inner.pin_credentials(server.credentials());
    let probe = LaneProbe::new(inner);
    let root = scratch();
    let mut session = session(&probe, &root.0).await;

    let mut turns = Vec::new();
    for (id, prompt) in [
        "Read dock.md.",
        "Read dock.md again.",
        "Check dock.md once more.",
    ]
    .into_iter()
    .enumerate()
    {
        let (reply, tools) = turn(&mut session, id, prompt).await;
        assert!(reply.contains("QX-82"), "{reply}");
        assert_eq!(tools, ["read"]);
        turns.push(server.take());
    }
    pass(check_turns("harn read lane", &turns, 6));
    let first = &turns[0][0];
    assert!(first.system_text().contains("Skills in the catalog:"));
    assert!(
        !first
            .turn_context()
            .unwrap_or_default()
            .contains("Skills in the catalog:")
    );
    assert_eq!(turns[2][0].earlier_history().len(), 4);

    probe.use_lane(OTHER_LANE);
    let (reply, _) = turn(&mut session, 3, "Summarize dock.md.").await;
    assert!(reply.contains("QX-82"), "{reply}");
    let changed = server.take();
    pass(check_calls(&changed, 2));
    changed.iter().for_each(|call| pass(check_layout(call)));
    let before = &turns[2][0];
    pass(check_history(before.earlier_history(), &changed[0]));
    assert_ne!(before.tool_names, changed[0].tool_names, "the lane change");
    let (shared, total) = prefix_reuse(before, &changed[0]);
    println!(
        "cache-eval offline harn lane change {READ_LANE}->{OTHER_LANE}: reused_bytes={shared} of {total} same_system={}",
        before.system_text() == changed[0].system_text()
    );
    session.close().await;
}

#[tokio::test]
#[ignore = "calls live providers"]
async fn live_cache_hits_and_function() {
    let credentials = crate::turns::model::provider_credentials();
    let provider = superglue::providers::parse_model_ref(DEFAULT_MODEL).provider;
    assert!(
        credentials.has_key(provider),
        "missing {}",
        provider.env_var_for_key()
    );
    let inner = completer();
    let log = UsageLog::attach_live(inner.engine());
    let probe = LaneProbe::new(inner);
    let root = scratch();
    let mut session = session(&probe, &root.0).await;

    log.label("turn 1");
    let fact = format!("Remember this dock code: {RECALL_FACT}. Reply briefly.");
    let (reply, _) = turn(&mut session, 1, &fact).await;
    pass(check_context_followed(&reply));

    log.label("turn 2");
    let (reply, _) = turn(
        &mut session,
        2,
        "What dock code did I give you earlier? Include that code in a short reply.",
    )
    .await;
    pass(check_recall(&reply));

    log.label("turn 3");
    let (reply, tools) = turn(
        &mut session,
        3,
        "Use the read tool on dock.md and tell me the code.",
    )
    .await;
    assert!(
        tools.iter().any(|tool| tool == "read"),
        "{tools:?}: {reply}"
    );
    assert!(reply.contains("QX-82"), "{reply}");
    pass(check_context_followed(&reply));

    probe.use_lane(OTHER_LANE);
    log.label("lane change");
    let (reply, _) = turn(
        &mut session,
        4,
        "Use the read tool on dock.md and summarize it.",
    )
    .await;
    assert!(reply.contains("QX-82"), "{reply}");
    session.close().await;

    let report = log
        .finish("harn")
        .unwrap_or_else(|violation| panic!("{violation}"));
    let change: CacheReport = report.only("lane change");
    print!("harn lane change {}", change.totals());
}
