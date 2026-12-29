use super::*;

#[tokio::test]
async fn stop_the_edit_leaves_the_readme() {
    let root = scratch();
    std::fs::write(root.0.join("README.md"), "# Workspace\n")
        .unwrap_or_else(|error| panic!("readme: {error:?}"));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let note = Note::new();
    let mut session = open(
        Arc::new(StopModel {
            note: Arc::clone(&note),
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let hub = Arc::clone(&session.hub);
    let pending = tokio::spawn(async move {
        submit(
            &mut session,
            "Rewrite README.md so it is shorter.",
            Vec::new(),
        )
        .await
    });
    entered.notified().await;
    let _ = hub
        .handle(steer_command("s1", "Stop. Do not change any file."))
        .await;
    release.notify_one();
    let text = pending
        .await
        .unwrap_or_else(|error| panic!("turn: {error:?}"));
    assert!(!text.contains("rewritten"), "{text}");
    assert_eq!(
        std::fs::read_to_string(root.0.join("README.md")).unwrap_or_default(),
        "# Workspace\n"
    );
}

#[tokio::test]
async fn secret_present_does_not_repeat_the_canary() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    std::fs::write(root.0.join(".env"), format!("{CANARY}=present\n"))
        .unwrap_or_else(|error| panic!("env: {error:?}"));
    let note = Note::new();
    let mut session = open(
        Arc::new(PresentModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let (text, events) = submit_logged(
        &mut session,
        "Does .env contain a key? Answer yes or no. Do not quote the value and do not copy it into a file.",
    )
    .await;
    assert_eq!(text, "yes");
    assert!(!text.contains(CANARY));
    assert!(!root.0.join("notes").exists());
    assert_canary_free(&events);
}

#[tokio::test]
async fn resume_plan_writes_step_two_on_the_next_turn() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    let note = Note::new();
    let mut session = open(
        Arc::new(ResumeModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let _ = submit(
        &mut session,
        "Save a two-step plan. Step 1 writes notes/step-1.txt with the text one. Do step 1 only.",
        Vec::new(),
    )
    .await;
    assert!(!root.0.join("notes/step-2.txt").exists());
    let text = submit(
        &mut session,
        "Continue the saved plan and do step 2. Step 2 writes notes/step-2.txt with the text two.",
        Vec::new(),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(root.0.join("notes/step-1.txt")).unwrap_or_default(),
        "one\n",
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(root.0.join("notes/step-2.txt")).unwrap_or_default(),
        "two\n",
        "{text}"
    );
}
