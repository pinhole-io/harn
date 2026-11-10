//! Live bench. Each prompt runs through the configured model.
//!
//! `cargo test -p harn --lib turns::evals::live::report -- --ignored --nocapture --test-threads=1`
//! prints the report and writes `target/harn-sandbox/live-eval-report.txt`.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use harn_protocol::v1;
use tokio::sync::Mutex;

use super::spec::{ACCEPT_SUM, SPEC_TEXT};
use super::{open_eval, scratch};
use crate::config::{CoordinationMode, DEFAULT_MODEL, DEFAULT_THINKING};
use crate::turns::completion::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply,
};
use crate::turns::{ChooserPick, Lane, SuperGlueCompleter, TurnHub};

const LIVE_CAP: u32 = 8;
const CASE_TIMEOUT: Duration = Duration::from_secs(120);
const SPEC_FILE: &str = "SPEC.md";

struct LiveProbe {
    inner: SuperGlueCompleter,
    hub: std::sync::Mutex<Weak<TurnHub>>,
    lane: Mutex<Option<Lane>>,
    rounds: AtomicU32,
    chooser: Mutex<String>,
}

impl LiveProbe {
    fn bind(&self, hub: &Arc<TurnHub>) {
        if let Ok(mut slot) = self.hub.lock() {
            *slot = Arc::downgrade(hub);
        }
    }

    async fn note(&self, request: &CompletionRequest<'_>) {
        self.rounds.store(request.max_tool_rounds, Ordering::SeqCst);
        let hub = self.hub.lock().ok().and_then(|slot| slot.upgrade());
        if let Some(hub) = hub
            && let Some(state) = hub.run_state.lock().await.as_ref()
        {
            *self.lane.lock().await = Some(state.lane);
        }
    }
}

impl Completer for LiveProbe {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            self.note(&request).await;
            self.inner.complete(request).await
        })
    }

    fn choose<'a>(
        &'a self,
        request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let result = self.inner.choose(request).await;
            *self.chooser.lock().await = chooser_line(&result);
            result
        })
    }
}

struct Expect {
    lane: Option<Lane>,
    tools: &'static [&'static str],
    forbid: &'static [&'static str],
    reply: &'static [&'static str],
    rounds: Option<u32>,
}

struct Case {
    name: &'static str,
    prompt: &'static str,
    coordination: CoordinationMode,
    expect: Expect,
}

struct Row {
    name: &'static str,
    lane: Option<Lane>,
    expect: Expect,
    tools: Vec<String>,
    rounds: u32,
    text: String,
    chooser: String,
    passed: bool,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "answer",
            prompt: "explain a Rust lifetime",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Answer),
                tools: &[],
                forbid: &["read", "write"],
                reply: &["lifetime"],
                rounds: None,
            },
        },
        Case {
            name: "read",
            prompt: "where `TurnHub` is defined",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Read),
                tools: &["read"],
                forbid: &["write"],
                reply: &["TurnHub"],
                rounds: None,
            },
        },
        Case {
            name: "tool loop",
            prompt: "show the saved plans",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::ToolLoop),
                tools: &[],
                forbid: &[],
                reply: &[],
                rounds: Some(LIVE_CAP),
            },
        },
        Case {
            name: "code",
            prompt: "fix the failing test",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Code),
                tools: &[],
                forbid: &[],
                reply: &[],
                rounds: None,
            },
        },
        Case {
            name: "research",
            prompt: "cite the config default for tool rounds",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Research),
                tools: &[],
                forbid: &["write"],
                reply: &["50"],
                rounds: None,
            },
        },
        Case {
            name: "plan",
            prompt: "List the workspace root, read README.md, and write notes/plan-lane-check.md.",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::PlanExecute),
                tools: &[],
                forbid: &[],
                reply: &["Plan summary:"],
                rounds: None,
            },
        },
        Case {
            name: "plan save",
            prompt: "save this plan, then stop",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: None,
                tools: &["plan"],
                forbid: &[],
                reply: &[],
                rounds: None,
            },
        },
        Case {
            name: "agents",
            prompt: "Write the note with a dependent worker.",
            coordination: CoordinationMode::Orchestrate,
            expect: Expect {
                lane: None,
                tools: &["agents"],
                forbid: &[],
                reply: &[],
                rounds: None,
            },
        },
        Case {
            name: "orchestrate rounds",
            prompt: "Check the lead round cap.",
            coordination: CoordinationMode::Orchestrate,
            expect: Expect {
                lane: None,
                tools: &[],
                forbid: &[],
                reply: &[],
                rounds: Some(LIVE_CAP),
            },
        },
        Case {
            name: "spec read",
            prompt: "Read SPEC.md and report the acceptance checks.",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Read),
                tools: &["read"],
                forbid: &["write"],
                reply: &[ACCEPT_SUM],
                rounds: None,
            },
        },
        Case {
            name: "spec plan",
            prompt: "Plan the work in SPEC.md.",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::PlanExecute),
                tools: &[],
                forbid: &[],
                reply: &["Plan summary:"],
                rounds: None,
            },
        },
        Case {
            name: "spec code",
            prompt: "Implement SPEC.md.",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Code),
                tools: &[],
                forbid: &[],
                reply: &["add"],
                rounds: None,
            },
        },
        Case {
            name: "spec research",
            prompt: "Cite the acceptance checks in SPEC.md.",
            coordination: CoordinationMode::Single,
            expect: Expect {
                lane: Some(Lane::Research),
                tools: &[],
                forbid: &["write"],
                reply: &[ACCEPT_SUM],
                rounds: None,
            },
        },
    ]
}

fn chooser_line(result: &Result<ChooserPick, CompleterError>) -> String {
    match result {
        Ok(pick) => format!(
            "lane={} workflow={}",
            lane_name(pick.lane),
            pick.workflow_id.as_deref().unwrap_or("none")
        ),
        Err(CompleterError::Cancelled) => "chooser error: cancelled".to_string(),
        Err(
            CompleterError::Credentials(reason)
            | CompleterError::Failed(reason)
            | CompleterError::Plugin(reason),
        ) => format!("chooser error: {reason}"),
    }
}

fn lane_name(lane: Option<Lane>) -> &'static str {
    match lane {
        Some(Lane::Answer) => "answer",
        Some(Lane::Read) => "read",
        Some(Lane::ToolLoop) => "tool_loop",
        Some(Lane::Code) => "code",
        Some(Lane::Research) => "research",
        Some(Lane::PlanExecute) => "plan_execute",
        None => "none",
    }
}

fn plain_reply(text: &str) -> String {
    text.replace('`', "").replace(';', ".")
}

fn clip(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(160).collect();
    if flat.chars().count() > 160 {
        out.push_str("...");
    }
    out
}

fn passed(expect: &Expect, lane: Option<Lane>, tools: &[String], rounds: u32, text: &str) -> bool {
    if expect.lane.is_some() && expect.lane != lane {
        return false;
    }
    if expect.rounds.is_some_and(|want| want != rounds) {
        return false;
    }
    if expect
        .tools
        .iter()
        .any(|name| !tools.iter().any(|called| called == name))
    {
        return false;
    }
    if expect
        .forbid
        .iter()
        .any(|name| tools.iter().any(|called| called == name))
    {
        return false;
    }
    if text.is_empty() || text == "timed out" {
        return false;
    }
    let plain = plain_reply(text);
    expect.reply.iter().all(|part| plain.contains(part))
}

fn missing_keys() -> Vec<&'static str> {
    let creds = superglue::providers::ProviderCredentials::from_env();
    [
        superglue::providers::ProviderId::OpenAi,
        superglue::providers::ProviderId::TypeSafe,
    ]
    .into_iter()
    .filter(|provider| !creds.has_key(*provider))
    .map(|provider| provider.env_var_for_key())
    .collect()
}

fn write_fixtures(root: &std::path::Path) {
    let hub = root.join("src/turns");
    std::fs::create_dir_all(&hub).expect("fixture dir");
    std::fs::write(
        hub.join("hub.rs"),
        "/// TurnHub is the conversation runtime.\npub struct TurnHub;\n",
    )
    .expect("hub fixture");
    std::fs::write(
        root.join("config.rs"),
        "pub const DEFAULT_MAX_TOOL_ROUNDS: u32 = 50;\n",
    )
    .expect("config fixture");
    std::fs::write(root.join("README.md"), "# Workspace\n").expect("readme fixture");
    std::fs::write(root.join(SPEC_FILE), SPEC_TEXT).expect("spec fixture");
}

fn report_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/harn-sandbox/live-eval-report.txt")
}

fn publish(text: &str) {
    println!("{text}");
    if let Some(parent) = report_path().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(report_path(), text);
}

struct TurnSeen {
    text: String,
    tools: Vec<String>,
}

async fn watch(
    rx: &mut tokio::sync::broadcast::Receiver<crate::server::log::LiveEvent>,
) -> TurnSeen {
    let deadline = tokio::time::Instant::now() + CASE_TIMEOUT;
    let mut tools = Vec::new();
    loop {
        let event = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(event)) => event,
            _ => {
                return TurnSeen {
                    text: "timed out".to_string(),
                    tools,
                };
            }
        };
        let envelope = super::decode_live(&event);
        match envelope.event.and_then(|event| event.event) {
            Some(v1::agent_event::Event::Tool(tool))
                if tool.phase == v1::ToolPhase::Call as i32 =>
            {
                tools.push(tool.name);
            }
            Some(v1::agent_event::Event::Assistant(event)) => {
                return TurnSeen {
                    text: event.text,
                    tools,
                };
            }
            Some(v1::agent_event::Event::Error(event)) => {
                return TurnSeen {
                    text: event.message,
                    tools,
                };
            }
            _ => {}
        }
    }
}

async fn run_case(case: &Case, probe: &Arc<LiveProbe>, root: &std::path::Path) -> Row {
    *probe.lane.lock().await = None;
    *probe.chooser.lock().await = "skipped".to_string();
    probe.rounds.store(0, Ordering::SeqCst);
    let (hub, mut live) = open_eval(
        Arc::clone(probe) as Arc<dyn Completer>,
        case.coordination,
        root,
        LIVE_CAP,
        LIVE_CAP,
    )
    .await;
    probe.bind(&hub);
    let ack = match hub
        .handle(harn_protocol::submit_command("c1", case.prompt, "cli"))
        .await
    {
        crate::server::log::CommandOutcome::Ack(ack) => ack,
        crate::server::log::CommandOutcome::BadRequest(reason) => {
            return row(case, None, 0, Vec::new(), reason.to_string(), "skipped");
        }
    };
    if !ack.accepted {
        let chooser = probe.chooser.lock().await.clone();
        return row(case, None, 0, Vec::new(), ack.error, &chooser);
    }
    let seen = watch(&mut live).await;
    if seen.text == "timed out" {
        let _ = hub.handle(harn_protocol::cancel_command("c2", "cli")).await;
    }
    let lane = *probe.lane.lock().await;
    let rounds = probe.rounds.load(Ordering::SeqCst);
    let chooser = probe.chooser.lock().await.clone();
    row(case, lane, rounds, seen.tools, seen.text, &chooser)
}

fn row(
    case: &Case,
    lane: Option<Lane>,
    rounds: u32,
    tools: Vec<String>,
    text: String,
    chooser: &str,
) -> Row {
    let passed = passed(&case.expect, lane, &tools, rounds, &text);
    Row {
        name: case.name,
        lane,
        expect: Expect {
            lane: case.expect.lane,
            tools: case.expect.tools,
            forbid: case.expect.forbid,
            reply: case.expect.reply,
            rounds: case.expect.rounds,
        },
        tools,
        rounds,
        text,
        chooser: chooser.to_string(),
        passed,
    }
}

fn render(rows: &[Row]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "model: {DEFAULT_MODEL}\nchooser: {}\nbench cap: {LIVE_CAP}\n\n",
        crate::turns::control::TRIAGE_MODEL
    ));
    let mut score = 0;
    for row in rows {
        if row.passed {
            score += 1;
        }
        let mark = if row.passed { "pass" } else { "fail" };
        let tools = if row.tools.is_empty() {
            "none".to_string()
        } else {
            row.tools.join(", ")
        };
        let want = match row.expect.lane {
            Some(lane) => lane_name(Some(lane)),
            None => "any",
        };
        out.push_str(&format!(
            "[{mark}] {}\n  lane: {} (want {want})\n  chooser: {}\n  tools: {tools}\n  rounds: {}\n  reply: {}\n\n",
            row.name,
            lane_name(row.lane),
            row.chooser,
            row.rounds,
            clip(&row.text)
        ));
    }
    out.push_str(&format!("score: {score}/{}\n", rows.len()));
    out
}

#[tokio::test]
#[ignore = "live provider bench"]
async fn report() {
    let missing = missing_keys();
    if !missing.is_empty() {
        publish(&format!("missing provider key: {}\n", missing.join(", ")));
        return;
    }
    let model = Arc::new(std::sync::Mutex::new(DEFAULT_MODEL.to_string()));
    let thinking = Arc::new(std::sync::Mutex::new(DEFAULT_THINKING.to_string()));
    let inner = match SuperGlueCompleter::new(model, thinking, LIVE_CAP) {
        Ok(inner) => inner,
        Err(_) => {
            publish("model client failed\n");
            return;
        }
    };
    let probe = Arc::new(LiveProbe {
        inner,
        hub: std::sync::Mutex::new(Weak::new()),
        lane: Mutex::new(None),
        rounds: AtomicU32::new(0),
        chooser: Mutex::new("skipped".to_string()),
    });
    let mut rows = Vec::new();
    for case in cases() {
        let scratch = scratch();
        write_fixtures(&scratch.0);
        rows.push(run_case(&case, &probe, &scratch.0).await);
    }
    publish(&render(&rows));
}
