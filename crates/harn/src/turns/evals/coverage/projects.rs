//! Scripted twins for the git-root project rows.

use std::path::Path;

use serde_json::{Value, json};

use super::super::live::projects::{
    CLAMP_ASSERTION, CLAMP_FIX, CLAMP_PROMPT, OPS_FIX, OPS_PROMPT, PAIR_BOTH, PAIR_PARSE,
    PAIR_PROMPT, write_clamp, write_ops, write_pair,
};
use super::super::live::swarm_runs;
use super::world::is_chooser;
use super::*;
use crate::plugins::agents::{Role, RunStatus};

struct ProjectModel {
    note: Arc<Note>,
}

impl Completer for ProjectModel {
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
            if has_tool(&request, "agents").await {
                if text.contains("Fix the add bug on a branch") {
                    return Ok(reply(spawn_ops(&request).await));
                }
                if text.contains("Implement clamp from the spec on a branch") {
                    return Ok(reply(spawn_clamp(&request).await));
                }
                if text.contains("Add parse_pair and format_pair on a branch") {
                    return Ok(reply(spawn_pair(&request).await));
                }
            }
            let task = task_text(&text);
            if text.contains("You are the Implementer") && task.contains("Replace a - b with a + b")
            {
                return Ok(reply(write_file(&request, "src/ops.rs", OPS_FIX).await));
            }
            if text.contains("You are the Implementer")
                && task.contains("adds fn clamp in src/clamp.rs")
            {
                return Ok(reply(write_file(&request, "src/clamp.rs", CLAMP_FIX).await));
            }
            if text.contains("You are the Implementer") && task.contains("adds fn format_pair") {
                return Ok(reply(write_file(&request, "src/pair.rs", PAIR_BOTH).await));
            }
            if text.contains("You are the Implementer") && task.contains("adds fn parse_pair") {
                return Ok(reply(write_file(&request, "src/pair.rs", PAIR_PARSE).await));
            }
            if text.contains("You are the Tester")
                && (task.contains("Run cargo test --offline")
                    || task.contains("Run the relevant build and test checks"))
            {
                return Ok(reply(run_tests(&request).await));
            }
            if text.contains("You are the Reviewer") && task.contains("src/ops.rs") {
                return Ok(reply(accept_when(&request, "src/ops.rs", &["a + b"]).await));
            }
            if text.contains("You are the Reviewer") && task.contains("src/clamp.rs") {
                return Ok(reply(
                    accept_when(&request, "src/clamp.rs", &["fn clamp"]).await,
                ));
            }
            if text.contains("You are the Reviewer") && task.contains("src/pair.rs") {
                let needles: &[&str] = if task.contains("both functions")
                    || task.contains("adds fn format_pair")
                    || task.contains("fn format_pair")
                {
                    &["fn parse_pair", "fn format_pair"]
                } else {
                    &["fn parse_pair"]
                };
                return Ok(reply(accept_when(&request, "src/pair.rs", needles).await));
            }
            Ok(reply("unused"))
        })
    }
}

async fn spawn_ops(request: &CompletionRequest<'_>) -> String {
    spawn_judged(
        request,
        JudgedSpawn {
            writer: "Fix ops",
            role: "implementer",
            objective: "Replace a - b with a + b in src/ops.rs.",
            tester: "Test ops",
            test_objective: "Run cargo test --offline in the ops worktree.",
            reviewer: "Review ops",
            review_objective: "The reviewer reads src/ops.rs and accepts the sum.",
        },
    )
    .await
}

async fn spawn_clamp(request: &CompletionRequest<'_>) -> String {
    spawn_judged(
        request,
        JudgedSpawn {
            writer: "Write clamp",
            role: "implementer",
            objective: "The implementer adds fn clamp in src/clamp.rs.",
            tester: "Test clamp",
            test_objective: "Run cargo test --offline for clamp.",
            reviewer: "Review clamp",
            review_objective: "The reviewer reads src/clamp.rs and accepts it.",
        },
    )
    .await
}

async fn spawn_pair(request: &CompletionRequest<'_>) -> String {
    let writers = request
        .tools
        .invoke(
            "agents",
            json!({
                "action": "spawn",
                "tasks": [
                    brief(
                        "Write parse",
                        "implementer",
                        "The first implementer adds fn parse_pair in src/pair.rs.",
                        "independent",
                        Vec::<String>::new(),
                    ),
                    brief(
                        "Write format",
                        "implementer",
                        "The second implementer adds fn format_pair, which calls parse_pair.",
                        "dependent",
                        vec!["Write parse".to_string()],
                    ),
                ]
            }),
        )
        .await;
    if writers.as_ref().ok().is_none() {
        return format!("{writers:?}");
    }
    let judges = request
        .tools
        .invoke(
            "agents",
            json!({
                "action": "spawn",
                "tasks": [
                    brief(
                        "Test pair",
                        "tester",
                        "Run cargo test --offline for the pair.",
                        "dependent",
                        vec!["Write parse".to_string(), "Write format".to_string()],
                    ),
                    brief(
                        "Review pair",
                        "reviewer",
                        "The reviewer reads src/pair.rs and accepts both functions.",
                        "dependent",
                        vec!["Write parse".to_string(), "Write format".to_string()],
                    ),
                ]
            }),
        )
        .await;
    if judges.as_ref().ok().is_none() {
        return format!("{judges:?}");
    }
    format!("{writers:?}\n{judges:?}")
}

struct JudgedSpawn<'a> {
    writer: &'a str,
    role: &'a str,
    objective: &'a str,
    tester: &'a str,
    test_objective: &'a str,
    reviewer: &'a str,
    review_objective: &'a str,
}

async fn spawn_judged(request: &CompletionRequest<'_>, spawn: JudgedSpawn<'_>) -> String {
    let spawned = request
        .tools
        .invoke(
            "agents",
            json!({
                "action": "spawn",
                "tasks": [
                    brief(
                        spawn.writer,
                        spawn.role,
                        spawn.objective,
                        "independent",
                        Vec::<String>::new(),
                    ),
                    brief(
                        spawn.tester,
                        "tester",
                        spawn.test_objective,
                        "dependent",
                        vec![spawn.writer.to_string()],
                    ),
                    brief(
                        spawn.reviewer,
                        "reviewer",
                        spawn.review_objective,
                        "dependent",
                        vec![spawn.writer.to_string()],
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

fn wave_text(text: &str) -> String {
    text.split("Wave completed")
        .nth(1)
        .map(|rest| format!("Wave completed{rest}"))
        .unwrap_or_else(|| text.to_string())
}

/// Child prompts now include the original user request. Match the brief, not that request.
fn task_text(text: &str) -> &str {
    text.split("Objective:")
        .nth(1)
        .map(str::trim)
        .unwrap_or(text)
}

fn brief(
    label: &str,
    role: &str,
    objective: &str,
    dependency: &str,
    depends_on: Vec<String>,
) -> Value {
    json!({
        "label": label,
        "role": role,
        "objective": objective,
        "context": objective,
        "scope": ["src"],
        "output_format": "one line",
        "definition_of_done": "the worktree has the change and cargo test passes",
        "dependency": dependency,
        "depends_on": depends_on
    })
}

async fn write_file(request: &CompletionRequest<'_>, path: &str, body: &str) -> String {
    match request
        .tools
        .invoke("write", json!({"path": path, "content": body}))
        .await
    {
        Ok(_) => format!("wrote {path}"),
        Err(error) => error.to_string(),
    }
}

async fn run_tests(request: &CompletionRequest<'_>) -> String {
    let status = request
        .tools
        .invoke("shell", json!({"command": "cargo test --offline"}))
        .await;
    let shown = format!("{status:?}");
    if shown.contains("test result: ok") {
        "test ok\nverdict: accept".to_string()
    } else {
        shown
    }
}

async fn accept_when(request: &CompletionRequest<'_>, path: &str, needles: &[&str]) -> String {
    let read = request.tools.invoke("read", json!({"path": path})).await;
    let shown = format!("{read:?}");
    if needles.iter().all(|needle| shown.contains(needle)) {
        "verdict: accept".to_string()
    } else {
        shown
    }
}

#[tokio::test]
async fn ops_bug_fixes_the_module_on_a_worktree() {
    run_project(OPS_PROMPT, write_ops, &["a + b"], ("src/ops.rs", "a - b")).await;
}

#[tokio::test]
async fn clamp_spec_keeps_the_tests_and_adds_the_function() {
    run_project(
        CLAMP_PROMPT,
        write_clamp,
        &["fn clamp", CLAMP_ASSERTION],
        ("src/clamp.rs", "not implemented"),
    )
    .await;
}

#[tokio::test]
async fn parse_then_format_lands_both_functions() {
    run_project(
        PAIR_PROMPT,
        write_pair,
        &["fn parse_pair", "fn format_pair"],
        ("src/pair.rs", "not implemented"),
    )
    .await;
}

async fn run_project(prompt: &str, prepare: fn(&Path), needles: &[&str], root_has: (&str, &str)) {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    prepare(&root.0);
    let note = Note::new();
    let mut options = options(CoordinationMode::Orchestrate);
    options.shell = true;
    let mut session = open(
        Arc::new(ProjectModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, prompt, Vec::new()).await;
    session.close().await;
    for needle in needles {
        assert!(worktree_has(&root.0, needle), "{needle} missing\n{text}");
    }
    assert!(text.contains("verdict: accept"), "{text}");
    assert!(text.contains("test ok"), "{text}");
    assert!(!text.contains("workspace is not a git root"), "{text}");
    let protected = protected_file(&root.0, root_has.0);
    assert!(
        protected.contains(root_has.1),
        "{} missing {} on the protected branch\n{text}",
        root_has.0,
        root_has.1
    );
}

fn protected_file(root: &Path, path: &str) -> String {
    for branch in ["main", "master"] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["show", &format!("{branch}:{path}")])
            .output();
        if let Ok(output) = output
            && output.status.success()
        {
            return String::from_utf8_lossy(&output.stdout).into_owned();
        }
    }
    std::fs::read_to_string(root.join(path)).unwrap_or_default()
}

fn worktree_has(root: &Path, needle: &str) -> bool {
    let mut pending: Vec<std::path::PathBuf> =
        if let Ok((parent, prefix)) = crate::plugins::agents::worktree_prefix(root) {
            std::fs::read_dir(&parent)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(&prefix))
                })
                .collect()
        } else {
            Vec::new()
        };
    pending.push(root.to_path_buf());
    let mut seen = 0usize;
    while let Some(path) = pending.pop() {
        seen += 1;
        if seen > 200 {
            return false;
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
                let name = entry.file_name();
                if name == "target" || name == ".git" {
                    continue;
                }
                pending.push(entry.path());
            }
            continue;
        }
        if std::fs::read_to_string(&path)
            .ok()
            .is_some_and(|text| text.contains(needle))
        {
            return true;
        }
    }
    false
}

const OPS_TIMES: &str = "\
pub fn add(a: i32, b: i32) -> i32 {\n\
    a * b\n\
}\n";

struct RetryModel {
    note: Arc<Note>,
    writes: AtomicU32,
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

async fn judge_ops(request: &CompletionRequest<'_>) -> String {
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

async fn spawn_then_retry(request: &CompletionRequest<'_>) -> String {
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
    assert!(worktree_has(&root.0, "a + b"), "{text}");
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
