use std::sync::{Arc, RwLock};

use super::identity_text;
use crate::plugins::agents::AgentCoordinator;
use crate::plugins::coding::{EXPLORER, HARN};

#[test]
fn a_lua_identity_replaces_the_primary_prompt() {
    let policy = Arc::new(RwLock::new(harn_lua::PolicySpec {
        identity: Some("Lua identity.".to_string()),
        ..harn_lua::PolicySpec::default()
    }));
    let agents = AgentCoordinator::with_policy(std::path::PathBuf::from("."), policy);
    assert_eq!(identity_text(&HARN, Some(&agents)), "Lua identity.");
    assert_eq!(identity_text(&EXPLORER, Some(&agents)), EXPLORER.prompt);
}
