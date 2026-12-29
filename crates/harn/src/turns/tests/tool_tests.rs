use super::*;

#[tokio::test]
async fn chooser_failure_finishes_on_tool_loop() {
    let completer = Arc::new(FailChooser {
        hub: std::sync::Mutex::new(std::sync::Weak::new()),
        lane: Mutex::new(None),
    });
    let (hub, mut live) = hub(completer.clone(), Vec::new()).await;
    if let Ok(mut slot) = completer.hub.lock() {
        *slot = Arc::downgrade(&hub);
    }
    let ack = ack_of(
        hub.handle(submit_command("c1", "explain a lifetime", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(event)) => {
            assert_eq!(event.text, "still running");
        }
        _ => panic!("expected assistant"),
    }
    assert_eq!(*completer.lane.lock().await, Some("tool_loop".to_string()));
}

#[tokio::test]
async fn short_thoughts_stay_ahead_of_the_tool() {
    let (hub, mut live) = hub(Arc::new(Steps), vec![Arc::new(PingPlugin)]).await;
    let ack = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(ack.accepted);
    assert_eq!(
        turn_labels(&mut live).await,
        vec![
            "reasoning:Think",
            "delta:I will look",
            "tool:call:ping",
            "tool:result:ping",
            "reasoning:Next",
            "delta:Done",
            "assistant:Done",
        ]
    );
}

#[tokio::test]
async fn answer_lane_uses_empty_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_tool_count = Arc::new(AtomicUsize::new(99));
    let last_rounds = Arc::new(AtomicUsize::new(99));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::clone(&last_tool_count),
            last_rounds: Arc::clone(&last_rounds),
            reply: "ownership is exclusive access".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"chat","lane":"answer"}"#.to_string(),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is a mutex", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_tool_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn tool_loop_keeps_the_conversation_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::new(Mutex::new(String::new())),
        chooser_reply: r#"{"workflow_id":"chat","lane":"tool_loop"}"#,
        reply: "harn is a coding agent".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(WorkspaceToolsPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is this project", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec![
            "agentic_crawl".to_string(),
            "ls".to_string(),
            "read".to_string(),
            "web_search".to_string(),
            "write".to_string(),
        ]
    );
}

#[tokio::test]
async fn read_lane_keeps_read_only_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(LaneProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"read"}"#.to_string(),
        reply: "README.md describes the project.".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(WorkspaceToolsPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is this project", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec!["ls".to_string(), "read".to_string()]
    );
    assert!(
        last_prompt
            .lock()
            .await
            .contains("Inspect the workspace with read-only tools.")
    );
}

#[tokio::test]
async fn research_lane_keeps_read_and_lookup_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"research"}"#,
        reply: "cited the sources".to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(WorkspaceToolsPlugin), Arc::new(AgentsToolPlugin)],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "compare the two designs", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *last_names.lock().await,
        vec![
            "agentic_crawl".to_string(),
            "ls".to_string(),
            "read".to_string(),
            "web_search".to_string(),
        ]
    );
    assert!(
        !last_names.lock().await.iter().any(|name| name == "agents"),
        "research lane must not expose agents"
    );
    let prompt = last_prompt.lock().await.clone();
    assert!(prompt.contains("Cite each file path and URL"), "{prompt}");
    assert!(
        prompt.contains("call `web_search` on this turn"),
        "{prompt}"
    );
    assert!(
        prompt.contains("`agentic_crawl` opens the headed browser"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Do not spawn agents for that search"),
        "{prompt}"
    );
}

#[tokio::test]
async fn tool_loop_caps_rounds_and_keeps_tools() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_tool_count = Arc::new(AtomicUsize::new(0));
    let last_rounds = Arc::new(AtomicUsize::new(0));
    let completer = Arc::new(Probe {
        calls: Arc::clone(&calls),
        last_tool_count: Arc::clone(&last_tool_count),
        last_rounds: Arc::clone(&last_rounds),
        reply: "looked".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(PingPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "look at the file README", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(last_tool_count.load(Ordering::SeqCst) >= 1);
    assert_eq!(last_rounds.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn unattended_tool_loop_still_runs() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_rounds = Arc::new(AtomicUsize::new(0));
    let completer = Arc::new(Probe {
        calls: Arc::clone(&calls),
        last_tool_count: Arc::new(AtomicUsize::new(0)),
        last_rounds: Arc::clone(&last_rounds),
        reply: "done".to_string(),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(
        hub.handle(unattended_submit_command(
            "c1",
            "run the build command",
            "cli",
        ))
        .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_rounds.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn answer_lane_keeps_only_the_plan_tool() {
    let path = std::env::temp_dir().join(format!(
        "harn-answer-plan-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(ToolNameProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"answer"}"#,
        reply: "a mutex gives exclusive access".to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(crate::plugins::plan::Plans::new(path))],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is a mutex", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(*last_names.lock().await, vec!["plan".to_string()]);
    let prompt = last_prompt.lock().await.clone();
    assert!(prompt.contains("The only tool is `plan`"), "{prompt}");
}
