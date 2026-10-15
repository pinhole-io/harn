use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde_json::json;
use superglue::tools::Tool;

use super::plugin::SkillTool;

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox/skill-tool")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

struct EnvGuard {
    home: Option<String>,
    workspace: Option<String>,
}

impl EnvGuard {
    fn set(home: &std::path::Path, workspace: &std::path::Path) -> Self {
        let guard = Self {
            home: std::env::var("HARN_HOME").ok(),
            workspace: std::env::var("HARN_WORKSPACE").ok(),
        };
        // SAFETY: tests hold `env_lock` for the full call.
        unsafe {
            std::env::set_var("HARN_HOME", home);
            std::env::set_var("HARN_WORKSPACE", workspace);
        }
        guard
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: tests hold `env_lock` for the full call.
        unsafe {
            match &self.home {
                Some(value) => std::env::set_var("HARN_HOME", value),
                None => std::env::remove_var("HARN_HOME"),
            }
            match &self.workspace {
                Some(value) => std::env::set_var("HARN_WORKSPACE", value),
                None => std::env::remove_var("HARN_WORKSPACE"),
            }
        }
    }
}

#[tokio::test]
async fn upsert_list_get_and_delete_round_trip() {
    let _lock = env_lock().lock().expect("env lock");
    let root = scratch("round-trip");
    let home = root.join("home");
    let workspace = root.join("work");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let _env = EnvGuard::set(&home, &workspace);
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
        .expect("upsert");
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["id"], "debug");
    assert_eq!(saved["tier"], "project");

    let listed = tool.call(json!({ "action": "list" })).await.expect("list");
    let skills = listed["skills"].as_array().expect("skills array");
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["id"], "debug");
    assert_eq!(skills[0]["description"], "Local debug");
    assert_eq!(skills[0]["tier"], "project");
    assert!(skills[0].get("body").is_none());

    let detail = tool
        .call(json!({ "action": "get", "id": "debug" }))
        .await
        .expect("get");
    assert_eq!(detail["body"], "Trace the bug.");
    assert_eq!(detail["tier"], "project");

    let deleted = tool
        .call(json!({
            "action": "delete",
            "id": "debug",
            "tier": "project"
        }))
        .await
        .expect("delete");
    assert_eq!(deleted["ok"], true);

    let err = tool
        .call(json!({ "action": "get", "id": "debug" }))
        .await
        .expect_err("missing after delete");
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
        .expect_err("tier required");
    assert!(missing_tier.to_string().contains("tier is required"));

    let missing_id = tool
        .call(json!({
            "action": "delete",
            "tier": "user"
        }))
        .await
        .expect_err("id required");
    assert!(missing_id.to_string().contains("id is required"));
}

#[tokio::test]
async fn catalog_note_lists_upserted_skill() {
    let _lock = env_lock().lock().expect("env lock");
    let root = scratch("catalog-note");
    let home = root.join("home");
    let workspace = root.join("work");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let _env = EnvGuard::set(&home, &workspace);
    let tool = SkillTool;
    tool.call(json!({
        "action": "upsert",
        "id": "pirate-story",
        "tier": "project",
        "description": "Talk like a pirate",
        "body": "Reply as a pirate."
    }))
    .await
    .expect("upsert");
    let note = super::plugin::catalog_note();
    assert!(note.contains("pirate-story"));
    assert!(note.contains("project"));
    assert!(note.contains("Talk like a pirate"));
}
