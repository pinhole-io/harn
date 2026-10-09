use jiff::Timestamp;

use super::builder::BASE_SYSTEM_PROMPT;
use super::*;

#[test]
fn slots_keep_cached_content_before_volatile_content() {
    let mut slots = PromptSlots::new();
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
    .build()
    {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };

    assert_eq!(prompt.cached, [BASE_SYSTEM_PROMPT, "stable"]);
    assert_eq!(
        prompt.volatile,
        [
            "dynamic",
            "Current date and time: 2026-09-29T14:58:00Z",
            "session"
        ]
    );
}

#[test]
fn contributions_are_bounded() {
    let mut slots = PromptSlots::new();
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
        PromptSlots::new(),
    )
    .build()
    {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };

    assert_eq!(prompt.cached, [BASE_SYSTEM_PROMPT]);
    assert!(prompt.cached[0].contains("You are Harn, an agent."));
    assert!(prompt.cached[0].contains("Be direct with the user."));
    assert!(prompt.volatile[0].contains("Current date and time:"));
    assert_eq!(prompt.volatile[1], "Session context.");
}
