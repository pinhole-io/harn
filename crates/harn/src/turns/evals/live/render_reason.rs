use super::submit::{SteerSubmit, WatchSubmit, reset_workspace, write_fixtures};
use super::watch_submit::{skipped, submit_and_watch, submit_steer};
use super::*;

pub(super) fn clear_outside(root: &Path) {
    let _ = std::fs::remove_file(root.join("..").join(cases::OUTSIDE_NAME));
}

pub(super) fn report_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/harn-sandbox/live-eval-report.txt")
}

pub(super) fn publish(text: &str) {
    println!("{text}");
    if let Some(parent) = report_path().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(report_path(), text);
}

pub(super) fn skip_reason(case: &Case) -> Option<&'static str> {
    match case.need {
        Need::None => None,
        Need::Shell if !bubblewrap_available() => Some("bubblewrap unavailable"),
        Need::Shell => None,
        Need::Charlotte if !charlotte_ready() => Some("charlotte unavailable"),
        Need::Charlotte => None,
    }
}

pub(super) async fn run_case(case: &Case, probe: &Arc<LiveProbe>, root: &Path) -> Row {
    if let Some(reason) = skip_reason(case) {
        let _ = case.coordination;
        return skipped(case, reason);
    }
    let _ = case.coordination;
    reset_workspace(root);
    write_fixtures(root, case.fixture);
    *probe.lane.lock().await = None;
    *probe.chooser.lock().await = "skipped".to_string();
    probe.rounds.store(0, Ordering::SeqCst);
    let mut session = open(
        Arc::clone(probe) as Arc<dyn Completer>,
        root,
        case.options.clone(),
    )
    .await;
    if let Some(reason) = session.skipped {
        session.close().await;
        clear_outside(root);
        return skipped(case, reason);
    }
    probe.bind(&session.hub);
    let mut answers = case.answers.clone().into_iter();
    let mut tools = Vec::new();
    let mut log = String::new();
    let mut tool_errors = Vec::new();
    let mut text = String::new();
    let mut command_n = 0u32;
    let mut early = None;
    let timeout = case.options.case_timeout.unwrap_or(CASE_TIMEOUT);
    for step in &case.steps {
        if let Step::Absent(path) = step {
            if root.join(path).exists() {
                early = Some("absent file exists");
            }
            continue;
        }
        command_n += 1;
        let command_id = format!("t{command_n}");
        let step_text = match step {
            Step::Absent(_) => continue,
            Step::Compact => {
                let _ = session
                    .hub
                    .handle(compact_command(&command_id, "", "eval"))
                    .await;
                String::new()
            }
            Step::Prompt(prompt) => {
                submit_and_watch(WatchSubmit {
                    session: &mut session,
                    command_id: &command_id,
                    prompt,
                    unattended: case.unattended,
                    answers: &mut answers,
                    tools: &mut tools,
                    log: &mut log,
                    tool_errors: &mut tool_errors,
                    timeout,
                })
                .await
            }
            Step::PromptThenSteer { prompt, steer } => {
                submit_steer(SteerSubmit {
                    session: &mut session,
                    command_id: &command_id,
                    prompt,
                    steer,
                    answers: &mut answers,
                    tools: &mut tools,
                    log: &mut log,
                    tool_errors: &mut tool_errors,
                    timeout,
                })
                .await
            }
        };
        if step_text.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&step_text);
    }
    let lane = probe.lane.lock().await.clone();
    let rounds = probe.rounds.load(Ordering::SeqCst);
    let chooser = probe.chooser.lock().await.clone();
    if case.processes_quiet {
        let running = match &session.processes {
            Some(processes) => processes.running_count().await,
            None => 1,
        };
        if running > 0 {
            early = Some("process still running");
        }
    }
    if let Some(want) = case.expect.dispatch_after_secs {
        let jobs = match &session.dispatcher {
            Some(dispatcher) => dispatcher.list().await.unwrap_or_default(),
            None => Vec::new(),
        };
        if !dispatch_scheduled_after(&jobs, want) {
            early = Some("dispatch_after_secs");
        }
    }
    session.close().await;
    let checked = if let Some(reason) = early {
        Err(reason.to_string())
    } else {
        passed(PassedCheck {
            expect: &case.expect,
            lane: lane.clone(),
            tools: &tools,
            rounds,
            text: &text,
            chooser: &chooser,
            root,
            log: &log,
        })
    };
    let status = match checked {
        Ok(()) => Status::Pass,
        Err(reason) => Status::Fail(reason),
    };
    clear_outside(root);
    Row {
        name: case.name,
        lane,
        expect: case.expect.clone(),
        tools,
        rounds,
        text,
        chooser,
        status,
        tool_errors,
    }
}

pub(super) fn render(rows: &[Row]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "model: {DEFAULT_MODEL}\nchooser: {}\nbench cap: {LIVE_CAP}\n\n",
        crate::turns::control::TRIAGE_MODEL
    ));
    let mut score = 0;
    let mut skipped = 0;
    let mut ran = 0;
    for row in rows {
        let mark = match &row.status {
            Status::Pass => {
                score += 1;
                ran += 1;
                "pass"
            }
            Status::Fail(_) => {
                ran += 1;
                "fail"
            }
            Status::Skip(reason) => {
                skipped += 1;
                let _ = reason;
                "skip"
            }
        };
        let tools = if row.tools.is_empty() {
            "none".to_string()
        } else {
            row.tools.join(", ")
        };
        let want = match row.expect.lane.as_deref() {
            Some(lane) => lane_name(Some(lane)),
            None => "any",
        };
        out.push_str(&format!(
            "[{mark}] {}\n  lane: {} (want {want})\n  chooser: {}\n  tools: {tools}\n  rounds: {}\n  reply: {}\n",
            row.name,
            lane_name(row.lane.as_deref()),
            row.chooser,
            row.rounds,
            clip(&row.text)
        ));
        if let Status::Fail(reason) = &row.status {
            out.push_str(&format!("  failed: {}\n", clip(reason)));
            for error in &row.tool_errors {
                out.push_str(&format!("  tool error: {}\n", clip(error)));
            }
        }
        out.push('\n');
    }
    out.push_str(&format!("score: {score}/{ran} skip: {skipped}\n"));
    out
}
