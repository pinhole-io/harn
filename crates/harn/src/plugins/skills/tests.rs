use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::json;
use superglue::tools::Tool;
use tokio::sync::Mutex;

use super::plugin::SkillTool;
use crate::prompting::PathOverride;

fn path_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox/skill-tool")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("scratch: {error:?}"));
    dir
}

#[tokio::test]
async fn upsert_list_get_and_delete_round_trip() {
    let _lock = path_lock().lock().await;
    let root = scratch("round-trip");
    let home = root.join("home");
    let workspace = root.join("work");
    std::fs::create_dir_all(&home).unwrap_or_else(|error| panic!("home: {error:?}"));
    std::fs::create_dir_all(&workspace).unwrap_or_else(|error| panic!("workspace: {error:?}"));
    let _paths = PathOverride::set(&home, &workspace);
    let tool = SkillTool;

    let saved = tool
        .call(json!({
            "action": "upsert",
            "id": "debug",
            "tier": "project",
            "description": "Local debug",
            "body": "Trace the bug."
        }))
        .await
        .unwrap_or_else(|error| panic!("upsert: {error:?}"));
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["id"], "debug");
    assert_eq!(saved["tier"], "project");

    let listed = tool
        .call(json!({ "action": "list" }))
        .await
        .unwrap_or_else(|error| panic!("list: {error:?}"));
    let skills = listed["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("skills array"));
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["id"], "debug");
    assert_eq!(skills[0]["description"], "Local debug");
    assert_eq!(skills[0]["tier"], "project");
    assert!(skills[0].get("body").is_none());

    let detail = tool
        .call(json!({ "action": "get", "id": "debug" }))
        .await
        .unwrap_or_else(|error| panic!("get: {error:?}"));
    assert_eq!(detail["body"], "Trace the bug.");
    assert_eq!(detail["tier"], "project");

    let deleted = tool
        .call(json!({
            "action": "delete",
            "id": "debug",
            "tier": "project"
        }))
        .await
        .unwrap_or_else(|error| panic!("delete: {error:?}"));
    assert_eq!(deleted["ok"], true);

    let err = tool
        .call(json!({ "action": "get", "id": "debug" }))
        .await
        .err()
        .unwrap_or_else(|| panic!("missing after delete"));
    assert!(err.to_string().contains("skill not found"));
}

#[tokio::test]
async fn upsert_without_tier_and_delete_without_id_fail() {
    let tool = SkillTool;
    let missing_tier = tool
        .call(json!({
            "action": "upsert",
            "id": "debug",
            "body": "Body."
        }))
        .await
        .err()
        .unwrap_or_else(|| panic!("tier required"));
    assert!(missing_tier.to_string().contains("tier is required"));

    let missing_id = tool
        .call(json!({
            "action": "delete",
            "tier": "user"
        }))
        .await
        .err()
        .unwrap_or_else(|| panic!("id required"));
    assert!(missing_id.to_string().contains("id is required"));
}

#[tokio::test]
async fn catalog_note_lists_upserted_skill() {
    let _lock = path_lock().lock().await;
    let root = scratch("catalog-note");
    let home = root.join("home");
    let workspace = root.join("work");
    std::fs::create_dir_all(&home).unwrap_or_else(|error| panic!("home: {error:?}"));
    std::fs::create_dir_all(&workspace).unwrap_or_else(|error| panic!("workspace: {error:?}"));
    let _paths = PathOverride::set(&home, &workspace);
    let tool = SkillTool;
    tool.call(json!({
        "action": "upsert",
        "id": "pirate-story",
        "tier": "project",
        "description": "Talk like a pirate",
        "body": "Reply as a pirate."
    }))
    .await
    .unwrap_or_else(|error| panic!("upsert: {error:?}"));
    let note = super::plugin::catalog_note();
    assert!(note.contains("pirate-story"));
    assert!(note.contains("project"));
    assert!(note.contains("Talk like a pirate"));
}
