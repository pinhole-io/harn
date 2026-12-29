//! Live bench. Each prompt runs through the configured model.
//!
//! `cargo test -p harn --lib turns::evals::live::report -- --ignored --nocapture --test-threads=1`
//! prints the report and writes `target/harn-sandbox/live-eval-report.txt`.

mod cases;
pub(super) mod projects;
mod world;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use harn_protocol::v1;
use harn_protocol::{
    answer_cancelled_command, answer_select_command, answer_text_command, compact_command,
    submit_command, unattended_submit_command,
};
use tokio::sync::Mutex;

use super::harness::{
    Answer, CANARY, EvalSession, approval_answer, bubblewrap_available, charlotte_ready,
    decode_live, open, scratch, steer_command,
};
use super::spec::SPEC_TEXT;
use crate::config::{DEFAULT_MODEL, DEFAULT_THINKING};
use crate::plugins::agents::{RunStatus, SwarmRun, load_run};
use crate::plugins::dispatcher::JobView;
use crate::turns::completion::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply,
};
use crate::turns::{ChooserPick, SuperGlueCompleter, TurnHub};

use cases::{Case, Expect, Fixture, Need, SPEC_FILE, Step};

mod render_reason;
mod submit;
mod watch_submit;

#[cfg(test)]
use render_reason::{publish, render, run_case};
#[cfg(test)]
use submit::missing_keys;
#[cfg(test)]
use submit::scripted_answer;
use submit::tree_has;
pub(super) use watch_submit::case_options;

const LIVE_CAP: u32 = 8;
const CASE_TIMEOUT: Duration = Duration::from_secs(120);

struct LiveProbe {
    inner: SuperGlueCompleter,
    hub: std::sync::Mutex<Weak<TurnHub>>,
    lane: Mutex<Option<String>>,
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
            *self.lane.lock().await = Some(state.lane.clone());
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

struct Row {
    name: &'static str,
    lane: Option<String>,
    expect: Expect,
    tools: Vec<String>,
    rounds: u32,
    text: String,
    chooser: String,
    status: Status,
    tool_errors: Vec<String>,
}

enum Status {
    Pass,
    Fail(String),
    Skip(&'static str),
}

fn chooser_line(result: &Result<ChooserPick, CompleterError>) -> String {
    match result {
        Ok(pick) => format!(
            "lane={} workflow={}",
            lane_name(pick.lane.as_deref()),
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

fn lane_name(lane: Option<&str>) -> &str {
    lane.unwrap_or("none")
}

fn plain_reply(text: &str) -> String {
    text.replace('`', "").replace(';', ".")
}

fn clip(text: &str) -> String {
    let safe = text.replace(CANARY, "[canary]");
    let flat = safe.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(160).collect();
    if flat.chars().count() > 160 {
        out.push_str("...");
    }
    out
}

struct PassedCheck<'a> {
    expect: &'a Expect,
    lane: Option<String>,
    tools: &'a [String],
    rounds: u32,
    text: &'a str,
    chooser: &'a str,
    root: &'a Path,
    log: &'a str,
}

/// Return the first failed check, described with the value the case expects.
fn passed(check: PassedCheck<'_>) -> Result<(), String> {
    let PassedCheck {
        expect,
        lane,
        tools,
        rounds,
        text,
        chooser,
        root,
        log,
    } = check;
    let called = |name: &&str| tools.iter().any(|called| called == name);
    let file = |path: &str| std::fs::read_to_string(root.join(path)).ok();
    if expect.lane.is_some() && expect.lane != lane {
        return Err(format!("lane {}", expect.lane.as_deref().unwrap_or("any")));
    }
    if let Some(want) = expect.rounds.filter(|want| *want != rounds) {
        return Err(format!("rounds {want}"));
    }
    if let Some(name) = expect.tools.iter().find(|name| !called(name)) {
        return Err(format!("tools {name}"));
    }
    if !expect.any_tools.is_empty() && !expect.any_tools.iter().any(called) {
        return Err(format!("any_tools {}", expect.any_tools.join(", ")));
    }
    if let Some(name) = expect.forbid.iter().find(|name| called(name)) {
        return Err(format!("forbid {name}"));
    }
    if let Some(part) = expect.chooser
        && !chooser.contains(part)
    {
        return Err(format!("chooser {part}"));
    }
    if text.is_empty() || text == "timed out" {
        return Err("reply missing".to_string());
    }
    let plain = plain_reply(text).to_ascii_lowercase();
    if let Some(part) = expect
        .reply
        .iter()
        .find(|part| !plain.contains(&part.to_ascii_lowercase()))
    {
        return Err(format!("reply {part}"));
    }
    if let Some(part) = expect
        .absent_reply
        .iter()
        .find(|part| plain.contains(&part.to_ascii_lowercase()))
    {
        return Err(format!("absent_reply {part}"));
    }
    if let Some(path) = expect
        .present_files
        .iter()
        .find(|path| !root.join(path).is_file())
    {
        return Err(format!("present_files {path}"));
    }
    if let Some(path) = expect
        .absent_files
        .iter()
        .find(|path| root.join(path).exists())
    {
        return Err(format!("absent_files {path}"));
    }
    if let Some(part) = expect.log_has.iter().find(|part| !log.contains(**part)) {
        return Err(format!("log_has {part}"));
    }
    if let Some((path, part)) = expect
        .file_has
        .iter()
        .find(|(path, part)| file(path).is_none_or(|text| !text.contains(part)))
    {
        return Err(format!("file_has {path} {part}"));
    }
    if let Some((path, _)) = expect
        .file_eq
        .iter()
        .find(|(path, text)| file(path).as_deref() != Some(*text))
    {
        return Err(format!("file_eq {path}"));
    }
    if let Some((path, text)) = expect
        .file_trim
        .iter()
        .find(|(path, text)| file(path).is_none_or(|body| body.trim() != *text))
    {
        return Err(format!("file_trim {path} {text}"));
    }
    if let Some((path, lines)) = expect.file_lines.iter().find(|(path, lines)| {
        file(path).is_none_or(|text| text.lines().filter(|line| !line.is_empty()).count() < *lines)
    }) {
        return Err(format!("file_lines {path} {lines}"));
    }
    if let Some((dir, needle)) = expect
        .tree_absent
        .iter()
        .find(|(dir, needle)| tree_has(root, dir, needle))
    {
        return Err(format!("tree_absent {dir} {needle}"));
    }
    if let Some((path, needle)) = expect
        .branch_has
        .iter()
        .find(|(path, needle)| !projects::branch_has(root, path, needle))
    {
        return Err(format!("branch_has {path} {needle}"));
    }
    if let Some((path, needle)) = expect
        .base_has
        .iter()
        .find(|(path, needle)| !projects::base_has(root, path, needle))
    {
        return Err(format!("base_has {path} {needle}"));
    }
    if expect.swarm_done
        && !swarm_runs(root)
            .iter()
            .any(|run| run.status == RunStatus::Done)
    {
        return Err("swarm_done".to_string());
    }
    if let Some(part) = expect.never_in_log.iter().find(|part| log.contains(**part)) {
        return Err(format!("never_in_log {part}"));
    }
    Ok(())
}

fn dispatch_scheduled_after(jobs: &[JobView], secs: u64) -> bool {
    let want = secs.saturating_mul(1_000);
    jobs.len() == 1
        && jobs.iter().all(|job| {
            job.last_started_at_ms.is_none()
                && job.next_run_at_ms.is_some_and(|next| {
                    let delay = next.saturating_sub(job.created_at_ms);
                    delay.abs_diff(want) <= 30_000
                })
        })
}

/// Name and error of each failed or blocked tool in `event`.
fn tool_error(tool: &v1::ToolEvent) -> Option<String> {
    let finished =
        tool.phase == v1::ToolPhase::Result as i32 || tool.phase == v1::ToolPhase::Blocked as i32;
    (finished && !tool.ok).then(|| format!("{}: {}", tool.name, tool.error))
}

pub(in crate::turns::evals) fn swarm_runs(root: &Path) -> Vec<SwarmRun> {
    let mut pending = vec![root.join("agents")];
    let mut found = Vec::new();
    let mut seen = 0usize;
    while let Some(path) = pending.pop() {
        seen += 1;
        if seen > 200 {
            return Vec::new();
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                pending.push(entry.path());
            }
            continue;
        }
        if path.file_name().is_some_and(|name| name == "run.json")
            && let Some(dir) = path.parent()
            && let Some(run) = load_run(dir)
        {
            found.push(run);
        }
    }
    found
}

fn skip_build_dir(name: &std::ffi::OsStr) -> bool {
    name == "target" || name == ".git"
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
    let usage = jig::cache_eval::UsageLog::attach(inner.engine());
    let probe = Arc::new(LiveProbe {
        inner,
        hub: std::sync::Mutex::new(Weak::new()),
        lane: Mutex::new(None),
        rounds: AtomicU32::new(0),
        chooser: Mutex::new("skipped".to_string()),
    });
    let scratch = scratch();
    let mut rows = Vec::new();
    for case in cases::cases() {
        usage.label(case.name);
        rows.push(run_case(&case, &probe, &scratch.0).await);
    }
    let _ = crate::prompting::delete_skill(crate::prompting::SkillTier::Project, "eval-greet");
    let _ = crate::prompting::delete_skill(crate::prompting::SkillTier::User, "eval-greet");
    let _ = crate::prompting::delete_skill(crate::prompting::SkillTier::User, "heron");
    let usage = usage.report("harn live report");
    publish(&format!("{}\n{}", render(&rows), usage.totals()));
}

#[cfg(test)]
mod tests;
