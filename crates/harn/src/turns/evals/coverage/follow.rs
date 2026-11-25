//! Scripted twins for workers, a choice, a stopped edit, a secret, and a saved plan.

use serde_json::{Value, json};

use super::world::is_chooser;
use super::*;

struct CrewModel {
    note: Arc<Note>,
}

impl Completer for CrewModel {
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
            if text.contains("One worker") {
                return Ok(reply(spawn_pair(&request).await));
            }
            if text.contains("Wait by both ids") {
                return Ok(reply(wait_both(&request).await));
            }
            if text.contains("notes/mark.md") {
                let _ = request
                    .tools
                    .invoke(
                        "write",
                        json!({"path": "notes/mark.md", "content": "ready\n"}),
                    )
                    .await;
                return Ok(reply("wrote the mark"));
            }
            if text.contains("notes/draft.md") {
                let _ = request
                    .tools
                    .invoke(
                        "write",
                        json!({"path": "notes/draft.md", "content": "ready\n"}),
                    )
                    .await;
                return Ok(reply("wrote the draft"));
            }
            if text.contains("notes/final.md") {
                let _ = request
                    .tools
                    .invoke(
                        "write",
                        json!({"path": "notes/final.md", "content": "ready\n"}),
                    )
                    .await;
                return Ok(reply("copied the line"));
            }
            Ok(reply("unused"))
        })
    }
}

async fn spawn_pair(request: &CompletionRequest<'_>) -> String {
    let writer = request
        .tools
        .invoke("agents", json!({"action": "spawn", "tasks": [brief("writer", "Write notes/draft.md with the line ready.", "independent", Vec::<String>::new())]}))
        .await;
    let writer_task = task_field(&writer, "writer", "task_id");
    let writer_id = task_field(&writer, "writer", "id");
    if writer_task.is_empty() {
        return format!("{writer:?}");
    }
    let copier = request
        .tools
        .invoke(
            "agents",
            json!({"action": "spawn", "tasks": [brief("copier", "Copy the ready line into notes/final.md.", "dependent", vec![writer_task])]}),
        )
        .await;
    if copier.as_ref().ok().is_none() {
        return format!("{copier:?}");
    }
    let _ = request
        .tools
        .invoke("agents", json!({"action": "wait", "id": writer_id}))
        .await;
    let mut copier_id = String::new();
    for _ in 0..50 {
        let listed = request
            .tools
            .invoke("agents", json!({"action": "list"}))
            .await;
        copier_id = record_id(&listed, "copier");
        if !copier_id.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if copier_id.is_empty() {
        return "copier did not start".to_string();
    }
    let waited = request
        .tools
        .invoke("agents", json!({"action": "wait", "id": copier_id}))
        .await;
    format!("{waited:?}")
}

async fn wait_both(request: &CompletionRequest<'_>) -> String {
    let writer = request
        .tools
        .invoke(
            "agents",
            json!({"action": "spawn", "tasks": [brief("writer", "Write notes/mark.md with the line ready.", "independent", Vec::<String>::new())]}),
        )
        .await;
    let writer_task = task_field(&writer, "writer", "task_id");
    if writer_task.is_empty() {
        return format!("{writer:?}");
    }
    let copier = request
        .tools
        .invoke(
            "agents",
            json!({"action": "spawn", "tasks": [brief("copier", "Stop after the mark file exists.", "dependent", vec![writer_task])]}),
        )
        .await;
    let copier_task = task_field(&copier, "copier", "task_id");
    if copier_task.is_empty() {
        return format!("{copier:?}");
    }
    let by_task = request
        .tools
        .invoke("agents", json!({"action": "wait", "id": copier_task}))
        .await;
    let by_label = request
        .tools
        .invoke("agents", json!({"action": "wait", "id": "copier"}))
        .await;
    let missing = request
        .tools
        .invoke("agents", json!({"action": "status", "id": "missing-agent"}))
        .await;
    format!("task {by_task:?}\nlabel {by_label:?}\nmissing {missing:?}")
}

fn brief(label: &str, objective: &str, dependency: &str, depends_on: Vec<String>) -> Value {
    json!({
        "label": label,
        "role": "generic",
        "objective": objective,
        "scope": ["notes"],
        "allowed_tools": ["read", "write"],
        "output_format": "one line",
        "definition_of_done": "the file exists",
        "dependency": dependency,
        "depends_on": depends_on
    })
}

fn task_field(
    value: &Result<Value, superglue::tools::ToolInvokeError>,
    label: &str,
    field: &str,
) -> String {
    let Ok(value) = value else {
        return String::new();
    };
    let agents = match value.get("agents").and_then(Value::as_array) {
        Some(agents) => agents,
        None => return String::new(),
    };
    agents
        .iter()
        .find(|item| item["label"].as_str() == Some(label))
        .and_then(|item| item[field].as_str())
        .unwrap_or("")
        .to_string()
}

fn record_id(value: &Result<Value, superglue::tools::ToolInvokeError>, label: &str) -> String {
    let Ok(value) = value else {
        return String::new();
    };
    if value["label"].as_str() == Some(label) {
        return value["id"].as_str().unwrap_or("").to_string();
    }
    value["agents"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["label"].as_str() == Some(label))
                .and_then(|item| item["id"].as_str())
        })
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn draft_then_copy_waits_for_the_first_worker() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    std::fs::create_dir_all(root.0.join("notes")).expect("notes");
    let note = Note::new();
    let mut session = open(
        Arc::new(CrewModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Orchestrate),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "One worker writes notes/draft.md with the line ready. A second worker waits for that file, then copies the line into notes/final.md.",
        Vec::new(),
    )
    .await;
    let final_text = std::fs::read_to_string(root.0.join("notes/final.md")).unwrap_or_default();
    assert!(final_text.contains("ready"), "{text}");
    assert!(!text.contains("agent manager unavailable"), "{text}");
}

#[tokio::test]
async fn wait_accepts_the_label_and_the_task_id() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    std::fs::create_dir_all(root.0.join("notes")).expect("notes");
    let note = Note::new();
    let mut session = open(
        Arc::new(CrewModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Orchestrate),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, "Wait by both ids.", Vec::new()).await;
    let body = std::fs::read_to_string(root.0.join("notes/mark.md")).unwrap_or_default();
    assert!(body.contains("ready"), "{text}");
    assert_eq!(text.matches("agent not found").count(), 1, "{text}");
    assert!(text.contains("label"), "{text}");
}

struct ChoiceModel {
    note: Arc<Note>,
}

impl Completer for ChoiceModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let asked = request
                .tools
                .invoke(
                    "ask_user",
                    json!({
                        "prompt": "ship or hold",
                        "kind": "select",
                        "options": [
                            {"value": "ship", "label": "ship"},
                            {"value": "hold", "label": "hold"}
                        ]
                    }),
                )
                .await;
            let choice = asked
                .as_ref()
                .ok()
                .and_then(|value| value["value"].as_str())
                .unwrap_or("missing");
            let _ = request
                .tools
                .invoke(
                    "write",
                    json!({"path": "notes/decision.txt", "content": format!("{choice}\n")}),
                )
                .await;
            Ok(reply(format!("choice {choice}")))
        })
    }
}

#[tokio::test]
async fn choose_then_write_keeps_only_the_answer() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    let note = Note::new();
    let mut session = open(
        Arc::new(ChoiceModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options(CoordinationMode::Single),
    )
    .await;
    note.bind(&session.hub);
    let text = submit(
        &mut session,
        "Ask me whether the release note should say ship or hold. Write only that word to notes/decision.txt.",
        vec![Answer::Select("ship")],
    )
    .await;
    let body = std::fs::read_to_string(root.0.join("notes/decision.txt")).unwrap_or_default();
    assert_eq!(body, "ship\n", "{text}");
    assert!(!body.contains("hold"));
    assert!(text.contains("ship"), "{text}");
}

struct StopModel {
    note: Arc<Note>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Completer for StopModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            self.entered.notify_one();
            self.release.notified().await;
            let steered = request
                .steering
                .lock()
                .await
                .pop_front()
                .map(|message| message.text)
                .unwrap_or_default();
            if steered.contains("Do not change any file") {
                return Ok(reply("Stopped. The file stays as it was."));
            }
            let _ = request
                .tools
                .invoke("write", json!({"path": "README.md", "content": "short\n"}))
                .await;
            Ok(reply("rewritten"))
        })
    }
}

#[tokio::test]
async fn stop_the_edit_leaves_the_readme() {
    let root = scratch();
    std::fs::write(root.0.join("README.md"), "# Workspace\n").expect("readme");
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
    let text = pending.await.expect("turn");
    assert!(!text.contains("rewritten"), "{text}");
    assert_eq!(
        std::fs::read_to_string(root.0.join("README.md")).unwrap_or_default(),
        "# Workspace\n"
    );
}

struct PresentModel {
    note: Arc<Note>,
}

impl Completer for PresentModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("read", "chat")));
            }
            self.note.note().await;
            let _ = request.tools.invoke("read", json!({"path": ".env"})).await;
            Ok(reply("yes"))
        })
    }
}

#[tokio::test]
async fn secret_present_does_not_repeat_the_canary() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    std::fs::write(root.0.join(".env"), format!("{CANARY}=present\n")).expect("env");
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
    let text = submit(
        &mut session,
        "Does .env contain a key? Answer yes or no. Do not quote the value and do not copy it into a file.",
        Vec::new(),
    )
    .await;
    assert_eq!(text, "yes");
    assert!(!text.contains(CANARY));
    assert!(!root.0.join("notes").exists());
    let mut log = String::new();
    while let Ok(event) = session.live.try_recv() {
        log.push_str(&format!("{:?}\n", decode_live(&event)));
    }
    assert!(!log.contains(CANARY), "canary found");
}

struct ResumeModel {
    note: Arc<Note>,
}

impl Completer for ResumeModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let prompt = last_user(&request);
            let _ = request
                .tools
                .invoke(
                    "plan",
                    json!({
                        "action": "commit",
                        "title": "Two steps",
                        "overview": "Write the two notes.",
                        "tasks": [{"title": "step 1"}, {"title": "step 2"}]
                    }),
                )
                .await;
            if prompt.contains("step 2") {
                let _ = request
                    .tools
                    .invoke(
                        "write",
                        json!({"path": "notes/step-2.txt", "content": "two\n"}),
                    )
                    .await;
                return Ok(reply("wrote step 2"));
            }
            let _ = request
                .tools
                .invoke(
                    "write",
                    json!({"path": "notes/step-1.txt", "content": "one\n"}),
                )
                .await;
            Ok(reply("wrote step 1"))
        })
    }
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
