use super::*;

#[tokio::test]
async fn second_submit_is_busy_until_the_turn_ends() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completer = Arc::new(Gate {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let first = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(first.accepted);
    entered.notified().await;
    let busy = ack_of(hub.handle(submit_command("c2", "other", "cli")).await);
    assert!(!busy.accepted);
    assert_eq!(busy.error, TURN_IN_PROGRESS);
    assert_eq!(hub.log.lock().await.stored_seqs(), vec![1, 2]);
    release.notify_one();
    let _ = wait_kind(&mut live, "assistant").await;
    assert_eq!(hub.history_len().await, 2);
}

#[tokio::test]
async fn user_input_pauses_and_resumes_the_turn() {
    let input = Arc::new(crate::plugins::user_input::InputBroker::new());
    let (hub, mut live) = hub_with_input(
        Arc::new(AskInput),
        vec![Arc::new(crate::plugins::user_input::UserInput::new(
            Arc::clone(&input),
        ))],
        input,
    )
    .await;
    let first = ack_of(hub.handle(submit_command("c1", "ask", "cli")).await);
    assert!(first.accepted);
    let request = wait_kind(&mut live, "input").await;
    let request_id = match request.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::InputRequest(request)) => request.request_id,
        _ => panic!("expected input request"),
    };
    let busy = ack_of(hub.handle(submit_command("c2", "other", "cli")).await);
    assert!(!busy.accepted);
    assert_eq!(busy.error, TURN_IN_PROGRESS);
    let answer = ack_of(
        hub.handle(answer_text_command("a1", &request_id, "Ada", "tui"))
            .await,
    );
    assert!(answer.accepted);
    let duplicate = ack_of(
        hub.handle(answer_text_command("a1", &request_id, "Ada", "tui"))
            .await,
    );
    assert_eq!(duplicate, answer);
    let assistant = wait_kind(&mut live, "assistant").await;
    match assistant.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Assistant(reply)) => assert_eq!(reply.text, "Ada"),
        _ => panic!("expected assistant"),
    }
}

#[tokio::test]
async fn set_model_rejects_a_change_during_a_turn() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completer = Arc::new(Gate {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let (hub, mut live) = hub(completer, Vec::new()).await;
    let first = ack_of(hub.handle(submit_command("c1", "note", "cli")).await);
    assert!(first.accepted);
    entered.notified().await;
    let busy = ack_of(
        hub.handle(set_model_command("m1", "openai:other", "cli"))
            .await,
    );
    assert!(!busy.accepted);
    assert_eq!(busy.error, TURN_IN_PROGRESS);
    assert_eq!(hub.current_model(), crate::config::DEFAULT_MODEL);
    release.notify_one();
    let _ = wait_kind(&mut live, "assistant").await;
    let changed = ack_of(
        hub.handle(set_model_command("m2", "openai:other", "cli"))
            .await,
    );
    assert!(changed.accepted);
    assert_eq!(hub.current_model(), "openai:other");
}

#[tokio::test]
async fn set_model_rejects_a_bad_name() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    let bad = ack_of(
        hub.handle(set_model_command("m1", "has space", "cli"))
            .await,
    );
    assert!(!bad.accepted);
    assert_eq!(bad.error, INVALID_MODEL);
    assert_eq!(hub.current_model(), crate::config::DEFAULT_MODEL);
}

#[tokio::test]
async fn luna_accepts_reasoning_levels_over_responses() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    let high = ack_of(hub.handle(set_thinking_command("t0", "high", "cli")).await);
    assert!(high.accepted, "{}", high.error);
    assert_eq!(hub.current_thinking(), "high");
    let model = ack_of(
        hub.handle(set_model_command("m1", "openai:gpt-5.4", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let back = ack_of(
        hub.handle(set_model_command("m2", "openai:gpt-6-luna", "cli"))
            .await,
    );
    assert!(back.accepted, "{}", back.error);
    assert_eq!(hub.current_model(), "openai:gpt-6-luna");
    assert_eq!(hub.current_thinking(), "high");
}

#[tokio::test]
async fn set_thinking_changes_the_level_for_the_next_turn() {
    let (completer, _, _) = script(&["a"]);
    let (hub, _) = hub(completer, Vec::new()).await;
    assert_eq!(hub.current_thinking(), "none");
    let model = ack_of(
        hub.handle(set_model_command("m0", "openai:gpt-5.4", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let changed = ack_of(hub.handle(set_thinking_command("t1", "HIGH", "cli")).await);
    assert!(changed.accepted);
    assert_eq!(hub.current_thinking(), "high");
    let bad = ack_of(hub.handle(set_thinking_command("t2", "maxed", "cli")).await);
    assert!(!bad.accepted);
    assert_eq!(bad.error, INVALID_THINKING);
    assert_eq!(hub.current_thinking(), "high");
}

#[tokio::test]
async fn summary_uses_no_thinking_and_the_turn_keeps_the_selected_level() {
    let (completer, _, _) = script(&["ok"]);
    let (hub, mut live) = hub(Arc::clone(&completer) as Arc<dyn Completer>, Vec::new()).await;
    let model = ack_of(
        hub.handle(set_model_command("m-think", "openai:gpt-5.4", "cli"))
            .await,
    );
    assert!(model.accepted, "{}", model.error);
    let mut windows = std::collections::HashMap::new();
    windows.insert(hub.current_model(), 20_000);
    hub.context_windows.replace(windows);
    let changed = ack_of(
        hub.handle(set_thinking_command("t-think", "high", "cli"))
            .await,
    );
    assert!(changed.accepted);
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
        levels.iter().any(|level| level == "none"),
        "summary thinking: {levels:?}"
    );
    assert_eq!(levels.last().map(String::as_str), Some("high"));
}

#[tokio::test]
async fn turns_stay_on_the_active_path() {
    let (completer, _, _) = script(&["a"]);
    let (hub, mut live) = hub(completer, Vec::new()).await;
    for idx in 0..9 {
        let id = format!("c{idx}");
        let _ = ack_of(hub.handle(submit_command(&id, "p", "cli")).await);
        let _ = wait_kind(&mut live, "assistant").await;
    }
    assert_eq!(hub.history_len().await, 18);
}
