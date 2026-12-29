use super::failure_message;
use harn_protocol::v1;

#[test]
fn a_failed_turn_keeps_its_reason() {
    let error = super::prompt_failure("tool handler failed: tool denied by user");
    assert_eq!(error.code, agent_client_protocol::ErrorCode::INTERNAL_ERROR);
    assert_eq!(
        error.to_string(),
        "tool handler failed: tool denied by user"
    );
    let empty = super::prompt_failure("  ");
    assert_eq!(empty.to_string(), "the turn failed");
}

#[test]
fn a_model_error_is_not_a_successful_stop() {
    let failed = v1::AgentEvent {
        event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
            message: "missing API key for provider openai".to_string(),
            command_id: "c".to_string(),
            code: 0,
        })),
    };
    let message = failure_message(&failed).unwrap_or_else(|| panic!("model error"));
    assert!(message.contains("provider openai"));
    assert!(!message.contains("sk-"));
    let cancelled = v1::AgentEvent {
        event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
            message: "turn cancelled".to_string(),
            command_id: "c".to_string(),
            code: 0,
        })),
    };
    assert!(failure_message(&cancelled).is_none());
}

#[test]
fn gap_frames_count_when_the_command_id_is_empty() {
    let gap = error_event(v1::ErrorCode::EventGap as i32, "", "ignored");
    assert_eq!(super::stream_fault(&gap), Some("event log gap"));
    let lagged = error_event(v1::ErrorCode::EventLagged as i32, "", "");
    assert_eq!(super::stream_fault(&lagged), Some("event stream lagged"));
    let legacy = error_event(v1::ErrorCode::Unspecified as i32, "", "event stream lagged");
    assert_eq!(super::stream_fault(&legacy), Some("event stream lagged"));
    let owned = error_event(v1::ErrorCode::Unspecified as i32, "cmd", "event log gap");
    assert_eq!(super::stream_fault(&owned), None);
}

#[test]
fn session_changed_ends_only_the_conversation_that_changed() {
    let ours = v1::SessionChanged {
        session_id: "conv".to_string(),
        reason: v1::SessionChangeReason::Compact as i32,
    };
    assert!(super::changed_session_ends_turn("conv", &ours, "conv"));
    let other = v1::SessionChanged {
        session_id: "other".to_string(),
        reason: v1::SessionChangeReason::New as i32,
    };
    assert!(!super::changed_session_ends_turn("other", &other, "conv"));
    let unnamed = v1::SessionChanged {
        session_id: String::new(),
        reason: v1::SessionChangeReason::Branch as i32,
    };
    assert!(super::changed_session_ends_turn("", &unnamed, "conv"));
    let unknown = v1::SessionChanged {
        session_id: "conv".to_string(),
        reason: 99,
    };
    assert!(!super::changed_session_ends_turn("conv", &unknown, "conv"));
}

#[test]
fn non_streamed_final_assistant_text_is_emitted_without_duplicating_deltas() {
    let assistant = |text: &str| v1::Assistant {
        text: text.to_string(),
        command_id: "cmd".to_string(),
        prompt_tokens: None,
        cached_tokens: None,
    };
    let tool = |call_id: &str, owner: &str| v1::ToolEvent {
        call_id: call_id.to_string(),
        owner: owner.to_string(),
        ..Default::default()
    };

    // Synthesized final report with no deltas is emitted.
    let mut state = super::StreamState::default();
    assert_eq!(
        state.missing_assistant_text(&assistant("Swarm run unavailable.")),
        Some("Swarm run unavailable.")
    );

    // Streamed deltas across child tool events match the final assistant text -> no duplicate.
    state.record_delta("Wave two is launched");
    state.record_tool(&tool("agent-1-call-2", "swarm-readme"));
    state.record_delta(" — three chunks.\n");
    assert_eq!(
        state.missing_assistant_text(&assistant("Wave two is launched — three chunks.")),
        None
    );

    // A synthesized stop report after earlier streamed deltas is still emitted.
    assert_eq!(
        state.missing_assistant_text(&assistant("Stopped: retry cap reached.")),
        Some("Stopped: retry cap reached.")
    );

    // A parent tool call resets streamed text for the next model turn.
    state.record_tool(&tool("call-9", ""));
    assert_eq!(
        state.missing_assistant_text(&assistant("Wave two is launched — three chunks.")),
        Some("Wave two is launched — three chunks.")
    );

    // Blank assistant text emits nothing.
    assert_eq!(state.missing_assistant_text(&assistant("   \n")), None);
}

fn error_event(code: i32, command_id: &str, message: &str) -> v1::AgentEvent {
    v1::AgentEvent {
        event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
            message: message.to_string(),
            command_id: command_id.to_string(),
            code,
        })),
    }
}
