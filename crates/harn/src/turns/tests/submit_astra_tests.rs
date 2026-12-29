use super::*;

#[tokio::test]
async fn submit_streams_deltas_and_stores_the_reply() {
    let (completer, calls, system) = script(&["hello ", "world"]);
    let (hub, mut live) = hub(completer, vec![Arc::new(Suffix)]).await;
    let ack = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(ack.accepted);
    assert_eq!(ack.event_seq, 2);
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(event)) => {
            assert_eq!(event.text, "hello world");
            assert_eq!(event.command_id, "c1");
        }
        _ => panic!("expected assistant"),
    }
    let seqs = hub.log.lock().await.stored_seqs();
    assert_eq!(seqs, vec![1, 2, assistant.event_seq]);
    assert!(assistant.event_seq > 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let seen = system.lock().await.clone();
    assert!(seen.starts_with("You are Harn, an agent."));
    assert!(seen.contains("Current time: "));
    assert!(seen.contains("machine clock now"));
    assert!(seen.contains("RULE"), "{seen}");
    assert_eq!(hub.history_len().await, 2);
}

#[tokio::test]
async fn unattended_submit_does_not_expose_user_input() {
    let input = Arc::new(crate::plugins::user_input::InputBroker::new());
    let (hub, mut live) = hub_with_input(
        Arc::new(AskInput),
        vec![Arc::new(crate::plugins::user_input::UserInput::new(
            Arc::clone(&input),
        ))],
        input,
    )
    .await;
    let ack = ack_of(
        hub.handle(unattended_submit_command("c1", "ask", "cli"))
            .await,
    );
    assert!(ack.accepted);
    let error = wait_kind(&mut live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(error)) => {
            assert!(error.message.contains("unknown tool"));
        }
        _ => panic!("expected error"),
    }
}

#[tokio::test]
async fn astra_rejects_none_and_snaps_on_model_switch() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    assert_eq!(hub.current_thinking(), "none");
    let switched = ack_of(
        hub.handle(set_model_command("m1", "openai:gpt-6.3-astra", "cli"))
            .await,
    );
    assert!(switched.accepted, "{}", switched.error);
    assert_eq!(hub.current_model(), "openai:gpt-6.3-astra");
    assert_eq!(hub.current_thinking(), "low");
    let rejected = ack_of(hub.handle(set_thinking_command("t1", "none", "cli")).await);
    assert!(!rejected.accepted);
    assert_eq!(rejected.error, INVALID_THINKING);
    assert_eq!(hub.current_thinking(), "low");
}

#[tokio::test]
async fn summary_snaps_to_low_on_astra() {
    let (completer, _, _) = script(&["ok"]);
    let (hub, mut live) = hub(Arc::clone(&completer) as Arc<dyn Completer>, Vec::new()).await;
    let model = ack_of(
        hub.handle(set_model_command("m-astra", "openai:gpt-6.3-astra", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let mut windows = std::collections::HashMap::new();
    windows.insert(hub.current_model(), 20_000);
    hub.context_windows.replace(windows);
    let changed = ack_of(
        hub.handle(set_thinking_command("t-astra", "high", "cli"))
            .await,
    );
    assert!(changed.accepted, "{}", changed.error);
    let first = ack_of(
        hub.handle(submit_command("s1", &"y".repeat(12_000), "cli"))
            .await,
    );
    assert!(first.accepted, "{}", first.error);
    let _ = wait_kind(&mut live, "assistant").await;
    let second = ack_of(
        hub.handle(submit_command("s2", &"x".repeat(4_000), "cli"))
            .await,
    );
    assert!(second.accepted, "{}", second.error);
    let _ = wait_kind(&mut live, "assistant").await;
    let levels = completer.thinking.lock().await.clone();
    assert!(
        !levels.iter().any(|level| level == "none"),
        "astra summary must not send none: {levels:?}"
    );
    assert!(
        levels.iter().any(|level| level == "low"),
        "astra summary must snap to low: {levels:?}"
    );
    assert_eq!(levels.last().map(String::as_str), Some("high"));
}

#[test]
fn omitted_chooser_lane_uses_the_workflow_lane() {
    let registry = super::super::WorkflowRegistry::with_chat(4);
    let drivers = super::super::catalog();
    let decision = super::super::triage(
        &registry,
        Some(&super::super::ChooserPick {
            workflow_id: Some("chat".to_string()),
            lane: None,
        }),
        &[],
        &drivers,
    );
    assert_eq!(decision.state.lane, "tool_loop");
    assert_eq!(decision.state.workflow_id, "chat");
}

#[tokio::test]
async fn unknown_chooser_id_falls_back_to_chat() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_tool_count = Arc::new(AtomicUsize::new(99));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::clone(&last_tool_count),
            last_rounds: Arc::new(AtomicUsize::new(0)),
            reply: "fallback".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"missing/thing","lane":"answer"}"#.to_string(),
    });
    let (hub, mut live) = hub(completer, vec![Arc::new(LookupWorkflowPlugin)]).await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "what is a trait object", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_tool_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn plugin_workflow_is_selected_by_chooser() {
    let calls = Arc::new(AtomicUsize::new(0));
    let last_rounds = Arc::new(AtomicUsize::new(99));
    let completer = Arc::new(ChooserProbe {
        inner: Probe {
            calls: Arc::clone(&calls),
            last_tool_count: Arc::new(AtomicUsize::new(0)),
            last_rounds: Arc::clone(&last_rounds),
            reply: "found".to_string(),
        },
        chooser_reply: r#"{"workflow_id":"lookup/files","lane":"tool_loop"}"#.to_string(),
    });
    let (hub, mut live) = hub(
        completer,
        vec![Arc::new(LookupWorkflowPlugin), Arc::new(PingPlugin)],
    )
    .await;
    let _ = ack_of(
        hub.handle(submit_command("c1", "find the config file", "cli"))
            .await,
    );
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_rounds.load(Ordering::SeqCst), 2);
}
