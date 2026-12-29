use super::{
    HARN_USAGE_META, approval_from_option, approval_options, plan_from_result, prompt_parts,
    slash_command, stop_reason, tool_kind, tool_update, usage_update,
};
use agent_client_protocol::v1::schema::{
    ContentBlock, StopReason, TextContent, ToolCallContent, ToolCallStatus, ToolKind,
};
use harn_protocol::v1;

#[test]
fn usage_update_puts_last_call_cache_in_meta() {
    let update = usage_update(16_950, 1_000_000, Some(16_950), Some(15_104));
    assert_eq!(update.used, 16_950);
    assert_eq!(update.size, 1_000_000);
    let Some(meta) = update.meta else {
        panic!("cache meta");
    };
    let Some(harn) = meta
        .get(HARN_USAGE_META)
        .and_then(|value| value.as_object())
    else {
        panic!("harn usage object");
    };
    assert_eq!(
        harn.get("promptTokens").and_then(|value| value.as_u64()),
        Some(16_950)
    );
    assert_eq!(
        harn.get("cachedTokens").and_then(|value| value.as_u64()),
        Some(15_104)
    );

    let bare = usage_update(0, 200_000, None, None);
    assert!(bare.meta.is_none());
}

#[test]
fn approval_options_cover_once_and_session() {
    let ids = approval_options()
        .into_iter()
        .map(|option| option.option_id.0.to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        ["allow_once", "allow_always", "reject_once", "reject_always"]
    );
    assert!(approval_from_option("allow_always").is_some());
    assert!(approval_from_option("other").is_none());
}

#[test]
fn stop_reasons_follow_the_event() {
    let assistant = v1::AgentEvent {
        event: Some(v1::agent_event::Event::Assistant(v1::Assistant {
            text: "done".to_string(),
            command_id: "c".to_string(),
            prompt_tokens: None,
            cached_tokens: None,
        })),
    };
    assert_eq!(stop_reason(&assistant), Some(StopReason::EndTurn));
    let cancelled = v1::AgentEvent {
        event: Some(v1::agent_event::Event::PromptCancelled(
            v1::PromptCancelled {
                command_id: "c".to_string(),
            },
        )),
    };
    assert_eq!(stop_reason(&cancelled), Some(StopReason::Cancelled));
    let error = v1::AgentEvent {
        event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
            message: "turn cancelled".to_string(),
            command_id: "c".to_string(),
            code: 0,
        })),
    };
    assert_eq!(stop_reason(&error), Some(StopReason::Cancelled));
}

#[test]
fn slash_commands_keep_the_argument() {
    assert_eq!(slash_command("/compact now"), Some(("compact", "now")));
    assert_eq!(slash_command("hello"), None);
    assert_eq!(slash_command("/"), None);
}

#[test]
fn prompt_text_includes_links_and_resources() {
    let (text, images) = prompt_parts(&[
        ContentBlock::Text(TextContent::new("see")),
        super::resource_link("note", "file:///note"),
        super::embedded_text("body", "mem://1"),
    ]);
    assert!(text.contains("see"));
    assert!(text.contains("note"));
    assert!(text.contains("body"));
    assert!(images.is_empty());
}

#[test]
fn tool_kinds_follow_the_name() {
    assert_eq!(tool_kind("read"), ToolKind::Read);
    assert_eq!(tool_kind("apply_patch"), ToolKind::Edit);
    assert_eq!(tool_kind("process_start"), ToolKind::Execute);
}

#[test]
fn a_call_and_a_result_share_the_call_id() {
    let call = v1::ToolEvent {
        command_id: "c".to_string(),
        name: "read".to_string(),
        phase: v1::ToolPhase::Call as i32,
        ok: true,
        error: String::new(),
        arguments: r#"{"path":"/tmp/a"}"#.to_string(),
        call_id: "call-7".to_string(),
        result: String::new(),
        owner: String::new(),
    };
    let result = v1::ToolEvent {
        phase: v1::ToolPhase::Result as i32,
        ..call.clone()
    };
    let ToolUpdate::Call(started) = tool_update(&call) else {
        panic!("call");
    };
    let ToolUpdate::Update(finished) = tool_update(&result) else {
        panic!("result");
    };
    assert_eq!(started.tool_call_id.0.as_ref(), "call-7");
    assert_eq!(finished.tool_call_id.0.as_ref(), "call-7");
    assert_eq!(started.locations.len(), 1);
    assert_eq!(started.title, "Read a");
    assert_eq!(started.status, ToolCallStatus::InProgress);
    assert!(started.raw_input.is_some());
    assert!(finished.fields.raw_input.is_none());
}

#[test]
fn an_agents_call_uses_the_action_and_shares_the_result() {
    let call = v1::ToolEvent {
        command_id: "c".to_string(),
        name: "agents".to_string(),
        phase: v1::ToolPhase::Call as i32,
        ok: true,
        error: String::new(),
        arguments: r#"{"action":"spawn","label":"settings"}"#.to_string(),
        call_id: "call-9".to_string(),
        result: String::new(),
        owner: String::new(),
    };
    let result = v1::ToolEvent {
        phase: v1::ToolPhase::Result as i32,
        result: r#"{"ok":true}"#.to_string(),
        ..call.clone()
    };
    let ToolUpdate::Call(started) = tool_update(&call) else {
        panic!("call");
    };
    let ToolUpdate::Update(finished) = tool_update(&result) else {
        panic!("result");
    };
    assert_eq!(started.title, "Started settings");
    let owned = v1::ToolEvent {
        owner: "Explorer".to_string(),
        ..call.clone()
    };
    let ToolUpdate::Call(named) = tool_update(&owned) else {
        panic!("owned call");
    };
    assert_eq!(named.title, "Explorer: Started settings");
    assert_eq!(started.name.as_deref(), Some("agents"));
    assert_eq!(finished.tool_call_id, started.tool_call_id);
    assert_eq!(
        finished.fields.raw_output,
        Some(serde_json::json!({"ok": true}))
    );
    assert!(text_of(finished.fields.content.as_deref().unwrap_or(&[])).contains("ok"));
}

#[test]
fn spawn_title_uses_tasks_without_duplicating_top_level_label() {
    let call = v1::ToolEvent {
        command_id: "c".to_string(),
        name: "agents".to_string(),
        phase: v1::ToolPhase::Call as i32,
        ok: true,
        error: String::new(),
        arguments: r#"{"action":"spawn","label":"review-core","tasks":[{"label":"review-core"},{"label":"review-config"},{"label":"review-tests"}]}"#.to_string(),
        call_id: "call-10".to_string(),
        result: String::new(),
        owner: String::new(),
    };
    let ToolUpdate::Call(started) = tool_update(&call) else {
        panic!("call");
    };
    assert_eq!(
        started.title,
        "Started review-core, review-config, review-tests"
    );
}

#[test]
fn shell_title_summarizes_cargo_and_git_commands() {
    let clippy = v1::ToolEvent {
        command_id: "c".to_string(),
        name: "shell".to_string(),
        phase: v1::ToolPhase::Call as i32,
        ok: true,
        error: String::new(),
        arguments: r#"{"command":"cargo --config 'patch.\"https://github.com/pinhole-io/superglue\"' clippy --offline --locked --all-targets -- -D warnings"}"#.to_string(),
        call_id: "call-11".to_string(),
        result: String::new(),
        owner: String::new(),
    };
    let ToolUpdate::Call(clippy_call) = tool_update(&clippy) else {
        panic!("clippy");
    };
    assert_eq!(clippy_call.title, "Run cargo clippy");

    let git = v1::ToolEvent {
        arguments: r#"{"command":"cd /work/repo && git -C /work/repo status --short"}"#.to_string(),
        ..clippy.clone()
    };
    let ToolUpdate::Call(git_call) = tool_update(&git) else {
        panic!("git");
    };
    assert_eq!(git_call.title, "Run git status");

    let simple = v1::ToolEvent {
        arguments: r#"{"command":"echo a: b"}"#.to_string(),
        ..clippy
    };
    let ToolUpdate::Call(simple_call) = tool_update(&simple) else {
        panic!("simple");
    };
    assert_eq!(simple_call.title, "Run echo a: b");
}

#[test]
fn a_running_sub_agent_keeps_summary_content_empty_until_finished() {
    let running = super::subagent_card(&v1::SubAgentSummary {
        id: "a1".to_string(),
        label: "review-core".to_string(),
        profile: v1::SubAgentProfile::Explorer as i32,
        state: v1::SubAgentState::Running as i32,
        run_number: 1,
        current_step: "read state.rs".to_string(),
        result: String::new(),
        error: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        resumable: false,
        agent_id: "harn/explorer".to_string(),
    });
    assert_eq!(running.status, ToolCallStatus::InProgress);
    assert!(running.content.is_empty());

    let failed = super::subagent_card(&v1::SubAgentSummary {
        id: "a1".to_string(),
        label: "review-core".to_string(),
        profile: v1::SubAgentProfile::Explorer as i32,
        state: v1::SubAgentState::Failed as i32,
        run_number: 1,
        current_step: "shell cargo clippy".to_string(),
        result: String::new(),
        error: "build failed".to_string(),
        created_at: String::new(),
        updated_at: String::new(),
        resumable: false,
        agent_id: "harn/explorer".to_string(),
    });
    assert_eq!(failed.status, ToolCallStatus::Failed);
    assert!(text_of(&failed.content).contains("Failed: build failed"));
}

#[test]
fn a_completed_sub_agent_keeps_its_label_and_last_step() {
    let card = super::subagent_card(&v1::SubAgentSummary {
        id: "a1".to_string(),
        label: "Read settings".to_string(),
        profile: v1::SubAgentProfile::Explorer as i32,
        state: v1::SubAgentState::Completed as i32,
        run_number: 1,
        current_step: "tool: read".to_string(),
        result: "done".to_string(),
        error: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        resumable: false,
        agent_id: "harn/explorer".to_string(),
    });
    assert_eq!(card.title, "Read settings");
    assert_eq!(card.status, ToolCallStatus::Completed);
    let text = text_of(&card.content);
    assert!(text.contains("tool: read"));
    assert!(text.contains("done"));
    assert!(!text.contains("finished"));
}

#[test]
fn a_commit_becomes_a_plan_and_delete_clears_it() {
    let phase = v1::ToolPhase::Result as i32;
    let committed = plan_from_result(
        "plan",
        r#"{"action":"commit","tasks":[{"title":"Add the route"}]}"#,
        r#"{"message":"plan committed to registry"}"#,
        true,
        phase,
    )
    .unwrap_or_else(|| panic!("plan"));
    assert_eq!(committed.entries.len(), 1);
    assert_eq!(committed.entries[0].content, "Add the route");
    assert_eq!(
        committed.entries[0].priority,
        agent_client_protocol::v1::schema::PlanEntryPriority::Medium
    );
    assert_eq!(
        committed.entries[0].status,
        agent_client_protocol::v1::schema::PlanEntryStatus::Pending
    );
    let cleared = plan_from_result("plan", r#"{"action":"delete"}"#, "", true, phase)
        .unwrap_or_else(|| panic!("clear"));
    assert!(cleared.entries.is_empty());
    assert!(
        plan_from_result(
            "plan",
            r#"{"action":"get"}"#,
            r#"{"tasks":[{"title":"Read"}]}"#,
            true,
            phase
        )
        .is_none()
    );
}

fn text_of(content: &[ToolCallContent]) -> String {
    content
        .iter()
        .filter_map(|item| match item {
            ToolCallContent::Content(block) => match &block.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

use super::ToolUpdate;
