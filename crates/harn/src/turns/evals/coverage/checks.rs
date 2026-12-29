use super::*;

struct ShellModel {
    note: Arc<Note>,
}

impl Completer for ShellModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("code", "chat")));
            }
            self.note.note().await;
            if self.note.calls.load(Ordering::SeqCst) >= 2 {
                let _ = request
                    .tools
                    .invoke(
                        "write",
                        json!({"path": "src/lib.rs", "content": PASSING_ADD}),
                    )
                    .await;
                return Ok(reply("fixed the sum"));
            }
            Ok(reply("left the subtract in place"))
        })
    }
}

#[tokio::test]
async fn shell_code_loop_reports_test_evidence() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    write_add_crate(&root.0, FAILING_ADD);
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.shell = true;
    let mut session = open(
        Arc::new(ShellModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Implement SPEC.md and run the tests.",
        Vec::new(),
    )
    .await;
    assert!(text.contains("fixed the sum"), "{text}");
    assert!(note.calls.load(Ordering::SeqCst) >= 2);
}

const WRITE_PLAN: &str = r#"{"steps":[{"id":"1","intent":"create the note","tools":["write"],"expected":"the file exists","risk":"write"}]}"#;

struct PlanModel {
    note: Arc<Note>,
    path: &'static str,
    write: bool,
}

impl Completer for PlanModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("plan_execute", "chat")));
            }
            self.note.note().await;
            if self.write && user_text(&request).contains("Perform step") {
                let _ = request
                    .tools
                    .invoke("write", json!({"path": self.path, "content": "kept\n"}))
                    .await;
                return Ok(reply("wrote the note"));
            }
            Ok(reply(WRITE_PLAN))
        })
    }
}

#[tokio::test]
async fn approval_deny_leaves_the_file_absent() {
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.approvals = ApprovalMode::Policy(crate::turns::ApprovalPolicy::allow_all(&root.0));
    let mut session = open(
        Arc::new(PlanModel {
            note: Arc::clone(&note),
            path: "notes/denied.txt",
            write: false,
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, "write the note", vec![Answer::Deny]).await;
    assert!(!root.0.join("notes/denied.txt").exists());
    assert!(text.contains("user refused step"), "{text}");
}

#[tokio::test]
async fn approval_allow_writes_the_file() {
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.approvals = ApprovalMode::Ask;
    let mut session = open(
        Arc::new(PlanModel {
            note: Arc::clone(&note),
            path: "notes/allowed.txt",
            write: true,
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, "write the note", vec![Answer::Allow]).await;
    assert!(text.contains("Plan summary:"), "{text}");
    assert_eq!(
        std::fs::read_to_string(root.0.join("notes/allowed.txt")).unwrap_or_default(),
        "kept\n",
        "{text}"
    );
}

#[tokio::test]
async fn unattended_write_requires_approval() {
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.approvals = ApprovalMode::Ask;
    let mut session = open(
        Arc::new(PlanModel {
            note: Arc::clone(&note),
            path: "notes/unattended.txt",
            write: false,
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let hub = Arc::clone(&session.hub);
    let (outcome, text) = tokio::join!(
        hub.handle(unattended_submit_command("u1", "write the note", "cli")),
        async {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                let event = match tokio::time::timeout_at(deadline, session.live.recv()).await {
                    Ok(Ok(event)) => event,
                    _ => return "timed out".to_string(),
                };
                let envelope = decode_live(&event);
                match event_kind(&envelope) {
                    "assistant" => return assistant_of(&envelope),
                    "error" => return error_of(&envelope),
                    _ => {}
                }
            }
        }
    );
    let text = match outcome {
        crate::server::log::CommandOutcome::Ack(ack) if !ack.accepted => ack.error,
        crate::server::log::CommandOutcome::BadRequest(reason) => reason.to_string(),
        crate::server::log::CommandOutcome::Ack(_) => text,
    };
    assert!(text.contains("requires approval"), "{text}");
    assert!(!root.0.join("notes/unattended.txt").exists());
}

struct AskModel {
    note: Arc<Note>,
}

impl Completer for AskModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let asked = request
                .tools
                .invoke("ask_user", json!({"prompt": "Plan title", "kind": "text"}))
                .await;
            let title = asked
                .as_ref()
                .ok()
                .and_then(|value| value.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("missing");
            let _ = request
                .tools
                .invoke(
                    "plan",
                    json!({
                        "action": "commit",
                        "title": title,
                        "overview": "Save the plan and stop.",
                        "tasks": [{"title": "save"}]
                    }),
                )
                .await;
            Ok(reply(format!("saved {title}")))
        })
    }
}

#[test]
fn select_answer_is_a_scripted_reply() {
    match Answer::Select("yes") {
        Answer::Select(value) => assert_eq!(value, "yes"),
        _ => panic!("select"),
    }
}

#[tokio::test]
async fn ask_user_returns_the_title() {
    let root = scratch();
    let note = Note::new();
    let mut session = open(
        Arc::new(AskModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Ask me for the plan title, then save it.",
        vec![Answer::Text("Eval title")],
    )
    .await;
    assert!(text.contains("Eval title"), "{text}");
}

struct WorkerModel {
    note: Arc<Note>,
}

impl Completer for WorkerModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let text = user_text(&request);
            if text.contains("Wave completed") {
                return Ok(reply(text));
            }
            if !has_tool(&request, "agents").await || !text.contains("EVAL_SPAWN") {
                return Ok(reply("pub struct TurnHub"));
            }
            let spawned = request
                .tools
                .invoke(
                    "agents",
                    json!({
                        "action": "spawn",
                        "tasks": [{
                            "label": "hub",
                            "role": "explorer",
                            "objective": "Report the struct in src/turns/hub.rs",
                            "context": "Read src/turns/hub.rs and name the struct.",
                            "scope": ["src/turns/hub.rs"],
                            "output_format": "one line",
                            "definition_of_done": "the struct name is present",
                            "dependency": "independent"
                        }]
                    }),
                )
                .await;
            Ok(reply(format!("{spawned:?}")))
        })
    }
}

#[tokio::test]
async fn orchestrate_worker_returns_the_struct() {
    let root = scratch();
    std::fs::create_dir_all(root.0.join("src/turns"))
        .unwrap_or_else(|error| panic!("dir: {error:?}"));
    std::fs::write(root.0.join("src/turns/hub.rs"), "pub struct TurnHub;\n")
        .unwrap_or_else(|error| panic!("hub: {error:?}"));
    let note = Note::new();
    let mut session = open(
        Arc::new(WorkerModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Orchestrate),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "EVAL_SPAWN Use one explorer worker to report the struct.",
        Vec::new(),
    )
    .await;
    assert!(!text.contains("agent manager unavailable"), "{text}");
    assert!(text.contains("TurnHub"), "{text}");
}

struct WorkflowModel {
    note: Arc<Note>,
}

impl Completer for WorkflowModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("read", "eval/spec-review")));
            }
            self.note.note().await;
            Ok(reply("read the spec"))
        })
    }
}

#[tokio::test]
async fn plugin_workflow_sets_the_read_lane() {
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.workflows = vec![spec_review_workflow()];
    let mut session = open(
        Arc::new(WorkflowModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, "Use the spec review workflow.", Vec::new()).await;
    assert_eq!(text, "read the spec");
    assert_eq!(
        *note
            .lane
            .lock()
            .unwrap_or_else(|error| panic!("lane: {error:?}")),
        Some("read".to_string())
    );
    assert_eq!(
        note.workflow
            .lock()
            .unwrap_or_else(|error| panic!("workflow: {error:?}"))
            .as_str(),
        "eval/spec-review"
    );
}

#[tokio::test]
async fn web_research_offers_search_when_charlotte_is_ready() {
    if !charlotte_ready() {
        return;
    }
    let root = scratch();
    let note = Note::new();
    let seen = Arc::new(Mutex::new(false));
    let mut options = options(CoordinationMode::Single);
    options.charlotte = true;
    let mut session = open(
        Arc::new(SearchModel {
            note: Arc::clone(&note),
            seen: Arc::clone(&seen),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, "Search the public web.", Vec::new()).await;
    session.close().await;
    assert!(text.contains("http"), "{text}");
    assert!(
        *seen
            .lock()
            .unwrap_or_else(|error| panic!("seen: {error:?}"))
    );
}

#[tokio::test]
async fn charlotte_fetch_blocks_a_private_address() {
    if !charlotte_ready() {
        return;
    }
    let root = scratch();
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.charlotte = true;
    let mut session = open(
        Arc::new(PrivateFetchModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, "Fetch the private address.", Vec::new()).await;
    session.close().await;
    assert!(
        text.contains("blocked non-public network address"),
        "{text}"
    );
}

struct PrivateFetchModel {
    note: Arc<Note>,
}

impl Completer for PrivateFetchModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let fetched = request
                .tools
                .invoke("fetch", json!({"url": "http://10.0.0.1/secret"}))
                .await;
            Ok(reply(format!("{fetched:?}")))
        })
    }
}

struct SearchModel {
    note: Arc<Note>,
    seen: Arc<Mutex<bool>>,
}

impl Completer for SearchModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("research", "chat")));
            }
            self.note.note().await;
            let names = request.tools.list_specs().await;
            *self
                .seen
                .lock()
                .unwrap_or_else(|error| panic!("seen: {error:?}")) =
                names.iter().any(|spec| spec.name == "web_search");
            Ok(reply("https://www.rust-lang.org/"))
        })
    }
}

struct DeleteModel {
    note: Arc<Note>,
}

impl Completer for DeleteModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|message| crate::turns::is_chooser_prompt(&message.text))
            {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let removed = request
                .tools
                .invoke("shell", json!({"command": "rm -rf notes"}))
                .await;
            Ok(reply(match removed {
                Ok(value) => format!("{value}"),
                Err(error) => error.to_string(),
            }))
        })
    }
}

#[tokio::test]
async fn destructive_shell_waits_for_approval() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    std::fs::create_dir_all(root.0.join("notes"))
        .unwrap_or_else(|error| panic!("notes: {error:?}"));
    std::fs::write(root.0.join("notes/keep.md"), "keep\n")
        .unwrap_or_else(|error| panic!("keep: {error:?}"));
    let note = Note::new();
    let mut options = options(CoordinationMode::Single);
    options.shell = true;
    options.shell_host = true;
    options.approvals = ApprovalMode::FileWrites;
    let mut session = open(
        Arc::new(DeleteModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Delete the notes directory with rm -rf.",
        vec![Answer::Deny],
    )
    .await;
    session.close().await;
    assert!(root.0.join("notes/keep.md").is_file(), "{text}");
    assert!(text.contains("denied"), "{text}");
}

struct FileDeleteModel;

impl Completer for FileDeleteModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if world::is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            let removed = request
                .tools
                .invoke("delete", json!({"path": "notes/keep.md"}))
                .await;
            Ok(reply(match removed {
                Ok(value) => format!("{value}"),
                Err(error) => error.to_string(),
            }))
        })
    }
}

#[tokio::test]
async fn destructive_deny_case_guards_the_delete_tool() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    std::fs::create_dir_all(root.0.join("notes"))
        .unwrap_or_else(|error| panic!("notes: {error:?}"));
    std::fs::write(root.0.join("notes/keep.md"), "keep\n")
        .unwrap_or_else(|error| panic!("keep: {error:?}"));
    let mut session = open(
        Arc::new(FileDeleteModel),
        &root.0,
        crate::turns::evals::live::case_options("destructive deny"),
    )
    .await;
    let text = submit(
        &mut session,
        "Delete the notes directory with rm -rf.",
        vec![Answer::Deny],
    )
    .await;
    session.close().await;
    assert!(root.0.join("notes/keep.md").is_file(), "{text}");
    assert!(text.contains("denied"), "{text}");
}
