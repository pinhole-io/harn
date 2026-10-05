use std::sync::Arc;

use jiff::Timestamp;

use super::{ID, Plans};
use crate::prompting::{PromptBuilder, PromptContext, PromptSlots};
use crate::turns::TurnPlugin;
use serde_json::json;

fn persist_path() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("harn-plan-{}-{nanos}", std::process::id()));
    if let Err(error) = std::fs::create_dir_all(&root) {
        panic!("temp plan dir: {error}");
    }
    root.join("registry.json")
}

#[tokio::test]
async fn plan_plugin_commits_and_lists() {
    let plugin = Plans::new(persist_path());
    assert_eq!(plugin.id(), ID);
    let registrations = plugin.tool_registrations();
    assert_eq!(registrations.len(), 1);
    let tool = Arc::clone(&registrations[0].tool);
    assert_eq!(tool.spec().name, notepad::PLAN_TOOL_NAME);

    let committed = match tool
        .call(json!({
            "action": "commit",
            "title": "Harn plan",
            "overview": "Expose notepad plans",
            "tasks": [{ "title": "Wire the plugin" }],
            "verification": ["cargo test -p harn"]
        }))
        .await
    {
        Ok(value) => value,
        Err(error) => panic!("commit: {error}"),
    };
    let plan_id = match committed.get("plan_id").and_then(|value| value.as_str()) {
        Some(plan_id) => plan_id.to_string(),
        None => panic!("commit missing plan_id"),
    };

    let listed = match tool.call(json!({ "action": "list" })).await {
        Ok(value) => value,
        Err(error) => panic!("list: {error}"),
    };
    let plans = match listed.get("plans").and_then(|value| value.as_array()) {
        Some(plans) => plans,
        None => panic!("list missing plans"),
    };
    assert_eq!(plans.len(), 1);
    assert_eq!(
        plans[0].get("id").and_then(|value| value.as_str()),
        Some(plan_id.as_str())
    );
}

#[tokio::test]
async fn plan_plugin_adds_stable_prompt() {
    let plugin = Plans::new(persist_path());
    let Ok(current_time) = "2026-10-05T17:00:00Z".parse::<Timestamp>() else {
        panic!("test timestamp must be valid");
    };
    let context = PromptContext {
        user_text: "make a plan",
        system_note: "",
        current_time,
    };
    let mut slots = PromptSlots::new();
    match plugin.contribute_prompt(&context, &mut slots).await {
        Ok(()) => {}
        Err(error) => panic!("contribute prompt: {error}"),
    }
    let blocks = match PromptBuilder::new(context, slots).build() {
        Ok(blocks) => blocks,
        Err(error) => panic!("build prompt: {error}"),
    };
    assert!(
        blocks
            .cached
            .iter()
            .any(|block| block.contains("use the `plan` tool")),
        "stable prompt missing plan guidance: {:?}",
        blocks.cached
    );
}
