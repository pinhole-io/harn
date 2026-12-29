use super::*;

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
