use super::*;

#[tokio::test]
async fn cancel_stores_an_error_and_skips_history() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completer = Arc::new(Gate {
        entered: Arc::clone(&entered),
        release,
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    entered.notified().await;
    let ack = ack_of(hub.handle(cancel_command("stop", "cli")).await);
    assert!(ack.accepted);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, TURN_CANCELLED);
        }
        _ => panic!("expected error"),
    }
    assert_eq!(hub.history_len().await, 1);
}

#[tokio::test]
async fn plugin_error_skips_the_model() {
    let (completer, calls, _) = script(&["a"]);
    let (hub, mut live) = hub(completer, vec![Arc::new(FailPlugin)]).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, "plugin failed");
        }
        _ => panic!("expected error"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(hub.history_len().await, 1);
}

#[tokio::test]
async fn long_chunk_is_split_and_not_stored() {
    let chunk = "abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    assert_eq!(chunk.chars().count(), 40);
    let (completer, _, _) = script(&[chunk]);
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    let first = wait_kind(&mut live, "delta").await;
    match first.event.as_ref().and_then(|event| event.event.as_ref()) {
        Some(v1::agent_event::Event::Delta(event)) => {
            assert_eq!(event.text.chars().count(), 32)
        }
        _ => panic!("expected delta"),
    }
    let assistant = wait_kind(&mut live, "assistant").await;
    let seqs = hub.log.lock().await.stored_seqs();
    assert_eq!(seqs, vec![1, 2, assistant.event_seq]);
}

#[tokio::test]
async fn short_delta_flushes_while_the_model_pauses() {
    let (hub, mut live) = hub(Arc::new(PauseAfterText), Vec::new()).await;
    let _ = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    let started = tokio::time::Instant::now();
    let first = wait_kind(&mut live, "delta").await;
    let elapsed = started.elapsed();
    match first.event.as_ref().and_then(|event| event.event.as_ref()) {
        Some(v1::agent_event::Event::Delta(event)) => assert_eq!(event.text, "hi"),
        _ => panic!("expected delta"),
    }
    assert!(
        elapsed < std::time::Duration::from_millis(DELTA_IDLE_MS.saturating_mul(4)),
        "delta waited for the model pause: {elapsed:?}"
    );
    let _ = wait_kind(&mut live, "assistant").await;
}

#[tokio::test]
async fn code_lane_without_shell_skips_the_test_instruction() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_names = Arc::new(Mutex::new(Vec::new()));
    let last_prompt = Arc::new(Mutex::new(String::new()));
    let completer = Arc::new(LaneProbe {
        calls: Arc::clone(&calls),
        last_names: Arc::clone(&last_names),
        last_prompt: Arc::clone(&last_prompt),
        chooser_reply: r#"{"workflow_id":"chat","lane":"code"}"#.to_string(),
        reply: "updated the parser".to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(WorkspaceToolsPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "fix the parser", "cli"))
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
    let prompt = last_prompt.lock().await;
    assert!(prompt.contains("The shell tool is not on this turn."));
    assert!(prompt.contains("Say that tests were not run"));
    assert!(!prompt.contains("Run this project's tests before you say the work is done."));
}

#[tokio::test]
async fn plan_execute_runs_outline_steps_with_skip_approvals() {
    let calls = Arc::new(AtomicUsize::new(0));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::new(AtomicUsize::new(0)),
            last_rounds: Arc::new(AtomicUsize::new(0)),
            reply: "step done".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"demo/migrate","lane":"plan_execute"}"#.to_string(),
    });
    let (hub, mut live) = hub_with_options(
        completer,
        vec![Arc::new(MigrateWorkflowPlugin)],
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        true,
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command(
            "c1",
            "migrate the config then deploy the service",
            "cli",
        ))
        .await,
    );
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(reply)) => {
            assert!(reply.text.contains("step done"), "{}", reply.text);
            assert!(reply.text.contains("Plan summary:"), "{}", reply.text);
        }
        _ => panic!("expected assistant"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn answer_lane_keeps_plan_and_skill_tools() {
    let path = std::env::temp_dir().join(format!(
        "harn-answer-skill-{}-{}.json",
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
        reply: "done".to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![
            Arc::new(crate::plugins::plan::Plans::new(path)),
            Arc::new(crate::plugins::skills::Skills::new()),
        ],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "create a pirate-story skill", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let mut names = last_names.lock().await.clone();
    names.sort();
    assert_eq!(names, vec!["plan".to_string(), "skill".to_string()]);
    let prompt = last_prompt.lock().await.clone();
    assert!(
        prompt.contains("The tools are `plan` and `skill`"),
        "{prompt}"
    );
}

#[tokio::test]
async fn invented_plan_id_is_marked_unsaved() {
    let path = std::env::temp_dir().join(format!(
        "harn-invented-plan-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::new(AtomicUsize::new(0)),
            last_tool_count: Arc::new(AtomicUsize::new(0)),
            last_rounds: Arc::new(AtomicUsize::new(0)),
            reply: "Created plan `K3M9P2QX`.".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(crate::plugins::plan::Plans::new(path))],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "create a plan", "cli"))
            .await,
    );
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(reply)) => {
            assert!(reply.text.contains("K3M9P2QX"), "{}", reply.text);
            assert!(
                reply.text.contains("not in the plan registry"),
                "{}",
                reply.text
            );
        }
        _ => panic!("expected assistant"),
    }
}
