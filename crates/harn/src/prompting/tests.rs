use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::clock::clock_line;
use super::*;
use crate::plugins::coding::HARN_PROMPT;

#[test]
fn slots_keep_cached_content_before_volatile_content() {
    let mut slots = PromptSlots::with_identity(HARN_PROMPT);
    assert!(slots.add(PromptSlot::StablePlugin, "stable").is_ok());
    assert!(slots.add(PromptSlot::DynamicPlugin, "dynamic").is_ok());
    let Ok(current_time) = "2026-09-29T14:58:00Z".parse::<Timestamp>() else {
        panic!("test timestamp must be valid");
    };
    let prompt = match PromptBuilder::new(
        PromptContext {
            user_text: "hello",
            system_note: "session",
            current_time,
        },
        slots,
    )
    .build_with_rules(super::rules::RuleBlocks {
        stable: None,
        matched: None,
        choice: None,
    }) {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };

    let clock = clock_line(current_time, &TimeZone::system());
    assert_eq!(prompt.cached, [HARN_PROMPT, "stable", "session"]);
    assert_eq!(prompt.volatile, ["dynamic", clock.as_str()]);
}

#[test]
fn a_client_prompt_follows_the_agent_identity() {
    let mut slots = PromptSlots::with_identity(HARN_PROMPT);
    let client = "Prefer small diffs.";
    assert!(slots.add(PromptSlot::StablePlugin, client).is_ok());
    let Ok(current_time) = "2026-09-29T14:58:00Z".parse::<Timestamp>() else {
        panic!("test timestamp must be valid");
    };
    let prompt = match PromptBuilder::new(
        PromptContext {
            user_text: "hello",
            system_note: "",
            current_time,
        },
        slots,
    )
    .build_with_rules(super::rules::RuleBlocks {
        stable: None,
        matched: None,
        choice: None,
    }) {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };
    let identity = prompt
        .cached
        .iter()
        .position(|block| *block == HARN_PROMPT)
        .unwrap_or_else(|| panic!("identity"));
    let extra = prompt
        .cached
        .iter()
        .position(|block| *block == client)
        .unwrap_or_else(|| panic!("client prompt"));
    assert!(identity < extra);
}

#[test]
fn contributions_are_bounded() {
    let mut slots = PromptSlots::with_identity(HARN_PROMPT);
    let oversized = "x".repeat(MAX_PROMPT_BYTES);
    assert_eq!(
        slots.add(PromptSlot::DynamicPlugin, &oversized),
        Err(PROMPT_TOO_LARGE)
    );
    assert_eq!(
        slots.add(PromptSlot::DynamicPlugin, "contains\0nul"),
        Err(PROMPT_TOO_LARGE)
    );
}

#[test]
fn core_context_stays_in_volatile_blocks() {
    let Ok(current_time) = "2026-09-29T14:58:00Z".parse::<Timestamp>() else {
        panic!("test timestamp must be valid");
    };
    let prompt = match PromptBuilder::new(
        PromptContext {
            user_text: "hello",
            system_note: "Session context.",
            current_time,
        },
        PromptSlots::with_identity(HARN_PROMPT),
    )
    .build_with_rules(super::rules::RuleBlocks {
        stable: None,
        matched: None,
        choice: None,
    }) {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };

    assert_eq!(prompt.cached, [HARN_PROMPT, "Session context."]);
    assert!(prompt.cached[0].contains("You are Harn, an agent."));
    assert!(prompt.cached[0].contains("Be direct with the user."));
    assert_eq!(
        prompt.volatile,
        [clock_line(current_time, &TimeZone::system())]
    );
}

#[test]
fn always_apply_rules_are_cached_and_path_rules_are_volatile() {
    let Ok(current_time) = "2026-09-29T14:58:00Z".parse::<Timestamp>() else {
        panic!("test timestamp must be valid");
    };
    let prompt = match PromptBuilder::new(
        PromptContext {
            user_text: "see @src/main.rs",
            system_note: "Session context.",
            current_time,
        },
        PromptSlots::with_identity(HARN_PROMPT),
    )
    .build_with_rules(super::rules::RuleBlocks {
        stable: Some("## Active rules\n\n### brief (style)\n\nBe brief.\n".to_string()),
        matched: Some("## Active rules\n\n### rust (general)\n\nUse Result.\n".to_string()),
        choice: None,
    }) {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };

    assert_eq!(prompt.cached.len(), 3);
    assert!(prompt.cached[1].contains("Be brief."));
    assert_eq!(prompt.cached[2], "Session context.");
    assert!(prompt.volatile[0].contains("Use Result."));
    assert!(prompt.volatile[1].contains("Current time:"));
    assert!(prompt.volatile[1].contains("machine clock now"));
    assert!(
        !prompt
            .cached
            .iter()
            .any(|block| block.contains("Use Result."))
    );
}
