use super::*;

#[tokio::test]
async fn primed_prepare_rejects_a_stale_or_empty_prompt() {
    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    plugin.prime_prompt("stale");
    plugin.prime_prompt("");
    let context = PromptContext {
        user_text: "fresh",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();
    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let inputs = match turns.prepared_inputs.lock() {
        Ok(inputs) => inputs.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    assert!(inputs.iter().any(|input| input == "fresh"));
    assert!(inputs.iter().all(|input| !input.is_empty()));
}

#[tokio::test]
async fn drop_aborts_a_primed_task() {
    let dropped = Arc::new(AtomicBool::new(false));
    let started = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(tokio::sync::Notify::new());
    let turns = Arc::new(WaitingTurns {
        dropped: Arc::clone(&dropped),
        started: Arc::clone(&started),
        finished: Arc::clone(&finished),
    });
    let plugin = match Porque::with_turns(turns).for_runtime("conversation-one") {
        Some(plugin) => plugin,
        None => panic!("waiting porque runtime"),
    };
    let started_wait = started.notified();
    plugin.prime_prompt("hello");
    started_wait.await;
    drop(plugin);
    let aborted = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(aborted.is_ok());
}

#[tokio::test]
async fn retrieval_failure_does_not_fail_the_turn() {
    let turns = Arc::new(MockPorqueTurns::default());
    turns.prepare_fails.store(true, Ordering::Relaxed);
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();

    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    assert!(plugin.on(Hook::AfterModel(&mut done)).await.is_ok());
    assert!(turns.persisted().is_empty());
}

#[tokio::test]
async fn persistence_failure_does_not_fail_the_turn() {
    let turns = Arc::new(MockPorqueTurns::default());
    turns.persist_fails.store(true, Ordering::Relaxed);
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();

    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    assert!(plugin.on(Hook::AfterModel(&mut done)).await.is_ok());
}

#[tokio::test]
async fn session_is_ensured_once_for_each_runtime() {
    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    for input in ["first", "second"] {
        let context = PromptContext {
            user_text: input,
            system_note: "",
            current_time: jiff::Timestamp::now(),
        };
        let mut slots = PromptSlots::new();
        assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    }

    assert_eq!(turns.ensure_count.load(Ordering::Relaxed), 1);
}

#[test]
fn session_mapping_is_stable_and_conversation_specific() {
    assert_eq!(
        porque_session_id("conversation-one"),
        porque_session_id("conversation-one")
    );
    assert_ne!(
        porque_session_id("conversation-one"),
        porque_session_id("conversation-two")
    );
}

#[test]
fn prompt_bound_removes_nuls_without_splitting_utf8() {
    assert_eq!(bounded_prompt("a\0éz", 3), "aé");
}

#[tokio::test]
async fn interaction_hook_records_the_last_turn_without_failing_the_turn() {
    use crate::plugins::user_input::{ApprovalDecision, ApprovalScope};
    use crate::turns::InteractionEvent;

    let turns = Arc::new(MockPorqueTurns::default());
    let plugin = runtime_plugin(&turns);
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time: jiff::Timestamp::now(),
    };
    let mut slots = PromptSlots::new();
    assert!(plugin.contribute_prompt(&context, &mut slots).await.is_ok());
    let mut done = TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "welcome".to_string(),
    };
    assert!(plugin.on(Hook::AfterModel(&mut done)).await.is_ok());

    let event = InteractionEvent::ToolApproval {
        tool: "shell".into(),
        resources: vec!["command://redacted".into()],
        decision: ApprovalDecision::Deny,
        scope: ApprovalScope::Project,
    };
    assert!(plugin.on(Hook::Interaction(&event)).await.is_ok());
    let recorded = wait_for_signal(&turns).await;
    assert_eq!(recorded.0, porque_session_id("conversation-one"));
    assert_eq!(recorded.1, Some(Uuid::from_u128(42)));
    assert!(recorded.2.contains("command://redacted"));
    assert!(recorded.2.contains("shell"));

    turns.signal_fails.store(true, Ordering::Relaxed);
    assert!(plugin.on(Hook::Interaction(&event)).await.is_ok());
}
