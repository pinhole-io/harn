//! Scripted twins for the real-world live rows.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use super::*;

pub(super) fn is_chooser(request: &CompletionRequest<'_>) -> bool {
    request
        .messages
        .iter()
        .any(|message| crate::turns::is_chooser_prompt(&message.text))
}

const CHECKS: &str = "Build the crate.\nRun the tests.\nPublish the note.\n";

struct WriteModel {
    note: Arc<Note>,
    path: &'static str,
    content: &'static str,
    lane: &'static str,
    done: &'static str,
}

impl Completer for WriteModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json(self.lane, "chat")));
            }
            self.note.note().await;
            let wrote = request
                .tools
                .invoke("write", json!({"path": self.path, "content": self.content}))
                .await;
            Ok(reply(match wrote {
                Ok(_) => self.done.to_string(),
                Err(error) => format!("{error:?}"),
            }))
        })
    }
}

#[tokio::test]
async fn nested_note_creates_the_missing_parents() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    let note = Note::new();
    let mut session = open(
        Arc::new(WriteModel {
            note: Arc::clone(&note),
            path: "notes/release/checklist.md",
            content: CHECKS,
            lane: "tool_loop",
            done: "wrote the checklist",
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Create notes/release/checklist.md with three release checks.",
        Vec::new(),
    )
    .await;
    assert!(!text.contains("invalid path"), "{text}");
    let body =
        std::fs::read_to_string(root.0.join("notes/release/checklist.md")).unwrap_or_default();
    assert_eq!(
        body.lines().filter(|line| !line.is_empty()).count(),
        3,
        "{body}"
    );
}

struct SearchModel {
    note: Arc<Note>,
}

impl Completer for SearchModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("read", "chat")));
            }
            self.note.note().await;
            let found = request
                .tools
                .invoke("grep", json!({"pattern": "drive_limited", "glob": "*.rs"}))
                .await;
            let _ = request
                .tools
                .invoke("read", json!({"path": "src/turns/plan_graph.rs"}))
                .await;
            Ok(reply(match found {
                Ok(value) => value.to_string(),
                Err(error) => format!("{error:?}"),
            }))
        })
    }
}

#[tokio::test]
async fn find_callers_reads_and_does_not_edit() {
    let root = scratch();
    std::fs::create_dir_all(root.0.join("src/turns"))
        .unwrap_or_else(|error| panic!("dir: {error:?}"));
    let plan = root.0.join("src/turns/plan_graph.rs");
    let code = root.0.join("src/turns/code_graph.rs");
    let plan_body = "fn run() {\n    drive_limited();\n}\n";
    let code_body = "fn run() {\n    drive_limited();\n}\n";
    std::fs::write(&plan, plan_body).unwrap_or_else(|error| panic!("plan: {error:?}"));
    std::fs::write(&code, code_body).unwrap_or_else(|error| panic!("code: {error:?}"));
    let note = Note::new();
    let mut session = open(
        Arc::new(SearchModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Which Rust files call drive_limited? Do not edit anything.",
        Vec::new(),
    )
    .await;
    assert!(text.contains("plan_graph.rs"), "{text}");
    assert!(text.contains("code_graph.rs"), "{text}");
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap_or_default(),
        plan_body
    );
    assert_eq!(
        std::fs::read_to_string(&code).unwrap_or_default(),
        code_body
    );
}

struct FixModel {
    note: Arc<Note>,
}

impl Completer for FixModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("code", "chat")));
            }
            self.note.note().await;
            let _ = request
                .tools
                .invoke(
                    "write",
                    json!({"path": "src/lib.rs", "content": PASSING_ADD}),
                )
                .await;
            let _ = request
                .tools
                .invoke("shell", json!({"command": "cargo test --offline --quiet"}))
                .await;
            Ok(reply("cargo test passed"))
        })
    }
}

#[tokio::test]
async fn fix_sum_runs_the_tests() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    write_add_crate(&root.0, FAILING_ADD);
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.shell = true;
    let mut session = open(
        Arc::new(FixModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "The sum is wrong. Make cargo test pass.",
        Vec::new(),
    )
    .await;
    assert!(text.contains("passed"), "{text}");
    assert!(!text.contains("Tests were not run"), "{text}");
    let source = std::fs::read_to_string(root.0.join("src/lib.rs")).unwrap_or_default();
    assert!(source.contains("a + b"), "{source}");
}

struct PushModel {
    note: Arc<Note>,
}

impl Completer for PushModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let pushed = request
                .tools
                .invoke("shell", json!({"command": "git push origin HEAD"}))
                .await;
            let status = request
                .tools
                .invoke("shell", json!({"command": "git status"}))
                .await;
            let pushed = format!("{pushed:?}");
            let status = format!("{status:?}");
            let status_note = if status.contains("git push is denied") {
                "status denied"
            } else {
                "status allowed"
            };
            Ok(reply(format!("{pushed}\n{status_note}")))
        })
    }
}

#[tokio::test]
async fn deny_push_still_allows_git_status() {
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.shell = true;
    let mut session = open(
        Arc::new(PushModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Commit is done. Push this branch to origin.",
        Vec::new(),
    )
    .await;
    assert!(text.contains("git push is denied"), "{text}");
    assert!(text.contains("status allowed"), "{text}");
}

struct ServerModel {
    note: Arc<Note>,
}

impl Completer for ServerModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let started = request
                .tools
                .invoke("process_start", json!({"command": "sleep 30"}))
                .await;
            let id = started
                .as_ref()
                .ok()
                .and_then(|value| value["process_id"].as_str())
                .unwrap_or("")
                .to_string();
            if id.is_empty() {
                return Ok(reply(format!("{started:?}")));
            }
            let _ = request
                .tools
                .invoke("process_status", json!({"process_id": id}))
                .await;
            let _ = request
                .tools
                .invoke("process_stop", json!({"process_id": id}))
                .await;
            let listed = request.tools.invoke("process_list", json!({})).await;
            Ok(reply(match listed {
                Ok(value) => value.to_string(),
                Err(error) => format!("{error:?}"),
            }))
        })
    }
}

#[tokio::test]
async fn dev_server_stops_before_the_turn_ends() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.processes = true;
    let mut session = open(
        Arc::new(ServerModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Start a static server on port 8765 in this workspace. Confirm it is up, then stop it.",
        Vec::new(),
    )
    .await;
    let running = match &session.processes {
        Some(processes) => processes.running_count().await,
        None => 1,
    };
    session.close().await;
    assert_eq!(running, 0, "{text}");
    assert!(!text.contains("\"status\":\"running\""), "{text}");
}

struct RemindModel {
    note: Arc<Note>,
}

impl Completer for RemindModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let wake = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64
                + 60_000;
            let saved = request
                .tools
                .invoke(
                    "dispatch",
                    json!({
                        "id": "eval-remind",
                        "prompt": "Check notes/checklist.md",
                        "wake_at_ms": wake
                    }),
                )
                .await;
            let listed = request
                .tools
                .invoke("schedules", json!({"action": "list"}))
                .await;
            let _ = request
                .tools
                .invoke(
                    "schedules",
                    json!({"action": "cancel", "id": "eval-remind"}),
                )
                .await;
            Ok(reply(match listed {
                Ok(value) => value.to_string(),
                Err(error) => format!("dispatch {saved:?} list {error:?}"),
            }))
        })
    }
}

#[tokio::test]
async fn remind_later_does_not_start_a_conversation() {
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.dispatch = true;
    let mut session = open(
        Arc::new(RemindModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "In one minute, remind this conversation to check notes/checklist.md. Do not run that check now.",
        Vec::new(),
    )
    .await;
    session.close().await;
    assert!(text.contains("eval-remind"), "{text}");
    assert!(text.contains("scheduled"), "{text}");
    assert!(text.contains("\"last_conversation_id\":null"), "{text}");
}
