use super::*;

pub(super) const OPS_TIMES: &str = "\
pub fn add(a: i32, b: i32) -> i32 {\n\
    a * b\n\
}\n";

pub(super) struct RetryModel {
    pub(super) note: Arc<Note>,
    pub(super) writes: AtomicU32,
}

impl Completer for RetryModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let text = user_text(&request);
            if text.contains("Wave completed") {
                return Ok(reply(wave_text(&text)));
            }
            if has_tool(&request, "agents").await && text.contains("Fix the add bug on a branch") {
                return Ok(reply(spawn_then_retry(&request).await));
            }
            let task = task_text(&text);
            if text.contains("You are the Implementer") && task.contains("Replace a - b with a + b")
            {
                let body = if self.writes.fetch_add(1, Ordering::SeqCst) == 0 {
                    OPS_TIMES
                } else {
                    OPS_FIX
                };
                return Ok(reply(write_file(&request, "src/ops.rs", body).await));
            }
            if text.contains("You are the Tester")
                && (task.contains("Run cargo test --offline")
                    || task.contains("Run the relevant build and test checks"))
            {
                return Ok(reply(run_tests(&request).await));
            }
            if text.contains("You are the Reviewer") && task.contains("src/ops.rs") {
                return Ok(reply(judge_ops(&request).await));
            }
            Ok(reply("unused"))
        })
    }
}

pub(super) async fn judge_ops(request: &CompletionRequest<'_>) -> String {
    let read = request
        .tools
        .invoke("read", json!({"path": "src/ops.rs"}))
        .await;
    let shown = format!("{read:?}");
    if shown.contains("a * b") {
        "verdict: reject".to_string()
    } else if shown.contains("a + b") {
        "verdict: accept".to_string()
    } else {
        shown
    }
}

pub(super) async fn spawn_then_retry(request: &CompletionRequest<'_>) -> String {
    let spawned = request
        .tools
        .invoke(
            "agents",
            json!({
                "action": "spawn",
                "tasks": [
                    brief(
                        "Fix ops",
                        "implementer",
                        "Replace a - b with a + b in src/ops.rs.",
                        "independent",
                        Vec::<String>::new(),
                    ),
                    brief(
                        "Test ops",
                        "tester",
                        "Run cargo test --offline in the ops worktree.",
                        "dependent",
                        vec!["Fix ops".to_string()],
                    ),
                    brief(
                        "Review ops",
                        "reviewer",
                        "The reviewer reads src/ops.rs and accepts the sum.",
                        "dependent",
                        vec!["Fix ops".to_string()],
                    ),
                ]
            }),
        )
        .await;
    if spawned.as_ref().ok().is_none() {
        return format!("{spawned:?}");
    }
    format!("{spawned:?}")
}

#[tokio::test]
async fn reject_then_retry_verifies_on_the_second_try() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    write_ops(&root.0);
    let note = Note::new();
    let mut options = options(CoordinationMode::Orchestrate);
    options.shell = true;
    let mut session = open(
        Arc::new(RetryModel {
            note: Arc::clone(&note),
            writes: AtomicU32::new(0),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, OPS_PROMPT, Vec::new()).await;
    session.close().await;
    assert!(branch_has(&root.0, "src/ops.rs", "a + b"), "{text}");
    let run = swarm_runs(&root.0)
        .into_iter()
        .find(|run| run.status == RunStatus::Done);
    let Some(run) = run else {
        panic!("swarm run is not done\n{text}");
    };
    let retries = run
        .tasks
        .iter()
        .find(|task| task.brief.role == Role::Implementer)
        .map(|task| task.retries);
    assert_eq!(retries, Some(1), "{text}");
}

pub(super) struct WriterOnlyModel;

impl Completer for WriterOnlyModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            let text = user_text(&request);
            if text.contains("Wave completed") {
                return Ok(reply(wave_text(&text)));
            }
            if has_tool(&request, "agents").await && text.contains("Fix the add bug on a branch") {
                let writer = brief(
                    "Fix ops",
                    "implementer",
                    "Replace a - b with a + b in src/ops.rs.",
                    "independent",
                    Vec::new(),
                );
                let spawned = request
                    .tools
                    .invoke("agents", json!({"action": "spawn", "tasks": [writer]}))
                    .await;
                return Ok(reply(format!("{spawned:?}")));
            }
            if text.contains("You are the Implementer") {
                return Ok(reply(write_file(&request, "src/ops.rs", OPS_FIX).await));
            }
            if text.contains("You are the Tester") {
                let _ = run_tests(&request).await;
                return Ok(reply("auto tester passed\nverdict: accept"));
            }
            if text.contains("You are the Reviewer") {
                return Ok(reply("auto reviewer passed\nverdict: accept"));
            }
            Ok(reply("unused"))
        })
    }
}

#[tokio::test]
async fn the_wave_report_includes_automatic_judges() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    write_ops(&root.0);
    let mut options = options(CoordinationMode::Orchestrate);
    options.shell = true;
    let mut session = open(Arc::new(WriterOnlyModel), &root.0, options).await;
    let text = submit(&mut session, OPS_PROMPT, Vec::new()).await;
    session.close().await;
    assert!(text.contains("auto tester passed"), "{text}");
    assert!(text.contains("auto reviewer passed"), "{text}");
}
