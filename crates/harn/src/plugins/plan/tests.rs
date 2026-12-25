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
    let note = blocks
        .volatile
        .iter()
        .find(|block| block.contains("Saved plans in the registry:"))
        .map(String::as_str)
        .unwrap_or("");
    assert!(
        note.contains(&plan_id),
        "catalog omitted the committed plan: {note}"
    );
    let claim = format!("I've created a new plan.\n\n**Plan `{plan_id}`**");
    assert!(plugin.correct_reply(&claim).await.is_none());
}

#[tokio::test]
async fn plan_plugin_updates_and_deletes() {
    let plugin = Plans::new(persist_path());
    let tool = Arc::clone(&plugin.tool_registrations()[0].tool);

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

    let updated = match tool
        .call(json!({
            "action": "update",
            "plan_id": plan_id,
            "title": "Harn plan revised"
        }))
        .await
    {
        Ok(value) => value,
        Err(error) => panic!("update: {error}"),
    };
    assert_eq!(
        updated.get("plan_id").and_then(|value| value.as_str()),
        Some(plan_id.as_str())
    );

    let got = match tool
        .call(json!({ "action": "get", "plan_id": plan_id }))
        .await
    {
        Ok(value) => value,
        Err(error) => panic!("get: {error}"),
    };
    assert_eq!(
        got.get("title").and_then(|value| value.as_str()),
        Some("Harn plan revised")
    );

    match tool
        .call(json!({ "action": "delete", "plan_id": plan_id }))
        .await
    {
        Ok(_) => {}
        Err(error) => panic!("delete: {error}"),
    }

    let listed = match tool.call(json!({ "action": "list" })).await {
        Ok(value) => value,
        Err(error) => panic!("list: {error}"),
    };
    assert_eq!(
        listed.get("count").and_then(|value| value.as_u64()),
        Some(0)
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
            .any(|block| block.contains("Do not invent a plan id")),
        "stable prompt missing plan guidance: {:?}",
        blocks.cached
    );
    assert!(
        blocks.cached.iter().any(|block| {
            block.contains("`update`")
                && block.contains("`delete`")
                && block.contains("until `update_task` and `set_status` return")
                && block.contains("Each task title is the short to-do label")
                && block.contains("Write overview as the full plan document in markdown")
        }),
        "stable prompt missing update/delete guidance: {:?}",
        blocks.cached
    );
    assert!(
        blocks
            .volatile
            .iter()
            .any(|block| block.contains("Saved plans in the registry:") && block.contains("(none)")),
        "dynamic prompt missing the registry: {:?}",
        blocks.volatile
    );
}

#[test]
fn unknown_plan_claim_is_reported() {
    let known = std::collections::HashSet::from(["8AE1SY8Q".to_string()]);
    let missing = super::plugin::unknown_plan_claims(
        "I've created a new plan for the follow-up.\n\n**Plan `K3M9P2QX`** — close the hole",
        &known,
    );
    assert_eq!(missing, vec!["K3M9P2QX".to_string()]);
    let listed = super::plugin::unknown_plan_claims("Saved plan 8AE1SY8Q is done.", &known);
    assert!(listed.is_empty());
    let denied = super::plugin::unknown_plan_claims(
        "Plan `K3M9P2QX` does not exist in the registry.",
        &known,
    );
    assert!(denied.is_empty(), "{denied:?}");
    let word = super::plugin::unknown_plan_claims(
        "`coding` (code graph, plan graph, merge, verify), `dispatcher`, `plan`",
        &known,
    );
    assert!(word.is_empty(), "{word:?}");
}

#[test]
fn completed_claim_must_match_the_registry() {
    let mut statuses = std::collections::HashMap::new();
    statuses.insert("0G38WPRQ".to_string(), "active");
    let false_claim = "\
## Plan executed — all 10 tasks complete

Plan `0G38WPRQ` is saved and marked **completed**. Changes are on disk but **uncommitted**.";
    assert_eq!(
        super::plugin::false_completion_claims(false_claim, &statuses),
        vec![("0G38WPRQ".to_string(), "active")]
    );
    let honest = "\
Plan `0G38WPRQ` still shows **active** in the registry — it should be **completed**. \
I have not called `set_status` this turn.";
    assert!(
        super::plugin::false_completion_claims(honest, &statuses).is_empty(),
        "an honest registry mismatch must stay quiet"
    );
    statuses.insert("0G38WPRQ".to_string(), "completed");
    assert!(super::plugin::false_completion_claims(false_claim, &statuses).is_empty());
}

#[test]
fn lowercase_english_words_and_planned_do_not_trigger_plan_check() {
    let known = std::collections::HashSet::new();
    let review_prose = "...independently checking the planned work. This could allow work to be accepted without genuine human approval...";
    assert!(
        super::plugin::unknown_plan_claims(review_prose, &known).is_empty(),
        "lowercase 'accepted' after 'planned' must not match as a plan id"
    );
    let same_sentence_lowercase = "The plan was accepted by the reviewer.";
    assert!(
        super::plugin::unknown_plan_claims(same_sentence_lowercase, &known).is_empty(),
        "lowercase 'accepted' in the same sentence must not match as a plan id"
    );
    let planned_before_upper = "This planned feature is ACCEPTED.";
    assert!(
        super::plugin::unknown_plan_claims(planned_before_upper, &known).is_empty(),
        "'planned' is not the whole word 'plan'"
    );
    let invented = "I created a new plan.\n\n**Plan `K3M9P2QX`**";
    assert_eq!(
        super::plugin::unknown_plan_claims(invented, &known),
        vec!["K3M9P2QX".to_string()]
    );
}

#[tokio::test]
async fn child_runtime_skips_plan_reply_correction() {
    let plugin = Plans::new(persist_path());
    let child_ctx = crate::turns::RuntimePluginContext {
        parent_id: "child".to_string(),
        primary_conversation: false,
        tool_state: Arc::new(crate::turns::RuntimeToolState::new(
            Arc::new(std::sync::Mutex::new(String::new())),
            Arc::new(std::sync::Mutex::new(String::new())),
        )),
        client: Arc::new(crate::turns::ClientSession::inactive(Arc::new(
            crate::turns::ClientBroker::new(),
        ))),
        workspace: std::env::temp_dir(),
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        input: Arc::new(crate::plugins::user_input::InputBroker::new()),
        owns_session: false,
    };
    let Ok(crate::turns::StartedRuntime::Replace(child_plugin)) =
        plugin.start_runtime(&child_ctx).await
    else {
        panic!("expected Replace for child runtime");
    };
    assert!(
        child_plugin
            .correct_reply("Created plan `K3M9P2QX`.")
            .await
            .is_none()
    );
}
