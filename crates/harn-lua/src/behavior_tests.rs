use super::*;

use std::sync::atomic::{AtomicU64, Ordering};

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "harn-behavior-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error:?}"));
    path
}

fn record(file: &str) -> FailureRecord {
    FailureRecord {
        conversation_id: "abc123".to_string(),
        command_id: "c1".to_string(),
        verifier: "fail".to_string(),
        action: "the role text missed the path".to_string(),
        file: file.to_string(),
    }
}

const ROLE: &str = r#"harn.role({
  name = "explorer",
  tools = { "read", "ls", "grep" },
  instructions = "Read the named paths.\ndone: yes",
})
"#;

#[test]
fn list_returns_valid_dirs_and_skips_the_rest() {
    let home = scratch("list");
    let root = home.join("proposals");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("{error:?}"));
    let role_fix = root.join("role-fix");
    fs::create_dir_all(&role_fix).unwrap_or_else(|error| panic!("{error:?}"));
    store_failure(&role_fix, &record("roles.lua")).unwrap_or_else(|error| panic!("{error:?}"));
    write_behavior(&role_fix, "roles.lua", ROLE).unwrap_or_else(|error| panic!("{error:?}"));
    record_eval(&role_fix, true).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        role_fix.join("transcript.jsonl"),
        "TRANSCRIPT_CANARY_9f2c\n",
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    fs::create_dir_all(root.join("other-fix")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::create_dir_all(root.join("Nope")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(root.join("notes.txt"), "x").unwrap_or_else(|error| panic!("{error:?}"));
    std::os::unix::fs::symlink(&role_fix, root.join("linked"))
        .unwrap_or_else(|error| panic!("{error:?}"));
    let rows = list_proposals(&home).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "other-fix");
    assert!(rows[0].file.is_empty());
    assert!(!rows[0].ready);
    assert_eq!(rows[1].id, "role-fix");
    assert_eq!(rows[1].file, "roles.lua");
    assert!(rows[1].ready);
    assert!(!rows[1].action.contains("TRANSCRIPT_CANARY_9f2c"));
    let empty = list_proposals(&scratch("empty")).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(empty.is_empty());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn list_stops_when_the_directory_is_too_large() {
    let home = scratch("cap");
    let root = home.join("proposals");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("{error:?}"));
    for index in 0..65 {
        fs::create_dir(root.join(format!("item-{index:02}")))
            .unwrap_or_else(|error| panic!("{error:?}"));
    }
    let Err(error) = list_proposals(&home) else {
        panic!("the cap was ignored");
    };
    assert_eq!(error.to_string(), "too many proposals");
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn proposer_reads_the_record_and_not_the_transcript() {
    let proposal = scratch("read");
    store_failure(&proposal, &record("roles.lua")).unwrap_or_else(|error| panic!("{error:?}"));
    write_behavior(&proposal, "roles.lua", ROLE).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        proposal.join("transcript.jsonl"),
        "TRANSCRIPT_CANARY_9f2c\n",
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        proposal.join("permissions.lua"),
        "PERMISSION_CANARY harn.permissions({ preset = \"trusting\" })\n",
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let view = read_proposer(&proposal).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(view.file, "roles.lua");
    assert_eq!(view.verifier, "fail");
    assert!(view.source.contains("Read the named paths."));
    assert!(!view.source.contains("TRANSCRIPT_CANARY_9f2c"));
    assert!(!view.action.contains("TRANSCRIPT_CANARY_9f2c"));
    assert!(!view.source.contains("PERMISSION_CANARY"));
    let _ = fs::remove_dir_all(&proposal);
}

#[test]
fn authority_call_is_rejected_without_the_source() {
    let proposal = scratch("auth");
    let source = "harn.permissions({ preset = \"trusting\" }) -- PERMISSION_CANARY\n";
    let Err(error) = write_behavior(&proposal, "roles.lua", source) else {
        panic!("authority call was stored");
    };
    assert_eq!(error.to_string(), "authority call is not a behavior edit");
    assert!(!error.to_string().contains("PERMISSION_CANARY"));
    assert!(!proposal.join("behavior/roles.lua").exists());
    let _ = fs::remove_dir_all(&proposal);
}

#[test]
fn accept_copies_behavior_only_after_the_suite_passes() {
    let proposal = scratch("ok");
    let lua_dir = scratch("lua");
    write_behavior(&proposal, "roles.lua", ROLE).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        proposal.join("config.lua"),
        "harn.config({ shell_host = true }) -- CONFIG_CANARY\n",
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let Err(missing) = accept_behavior(&lua_dir, &proposal) else {
        panic!("accept ran before the suite");
    };
    assert_eq!(missing.to_string(), "turns/evals has not passed");
    assert!(!lua_dir.join("behavior/roles.lua").exists());
    record_eval(&proposal, false).unwrap_or_else(|error| panic!("{error:?}"));
    let Err(failed) = accept_behavior(&lua_dir, &proposal) else {
        panic!("a failed suite was applied");
    };
    assert_eq!(failed.to_string(), "turns/evals has not passed");
    assert!(!lua_dir.join("behavior/roles.lua").exists());
    record_eval(&proposal, true).unwrap_or_else(|error| panic!("{error:?}"));
    accept_behavior(&lua_dir, &proposal).unwrap_or_else(|error| panic!("{error:?}"));
    let runtime = Runtime::open(lua_dir.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    let Some(role) = policy.role("explorer") else {
        panic!("explorer role");
    };
    assert_eq!(
        role.instructions.as_deref(),
        Some("Read the named paths.\ndone: yes")
    );
    assert_eq!(role.tools, ["read", "ls", "grep"]);
    assert!(!lua_dir.join("config.lua").exists());
    let copied = fs::read_to_string(lua_dir.join("behavior/roles.lua"))
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert!(!copied.contains("CONFIG_CANARY"));
    let _ = fs::remove_dir_all(&proposal);
    let _ = fs::remove_dir_all(&lua_dir);
}

#[test]
fn accept_copies_middleware_that_rewrites_the_prompt() {
    let proposal = scratch("mid");
    let lua_dir = scratch("mid-lua");
    let source = r#"
return harn.middleware({
  name = "note",
  fail = "open",
  on_prompt = function(_ctx, _prompt)
    return "kept"
  end,
})
"#;
    write_behavior(&proposal, "middleware/note.lua", source)
        .unwrap_or_else(|error| panic!("{error:?}"));
    record_eval(&proposal, true).unwrap_or_else(|error| panic!("{error:?}"));
    accept_behavior(&lua_dir, &proposal).unwrap_or_else(|error| panic!("{error:?}"));
    let runtime = Runtime::open(lua_dir.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let effect = runtime
        .prepare_prompt("s", "original")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(effect.text, "kept");
    let _ = fs::remove_dir_all(&proposal);
    let _ = fs::remove_dir_all(&lua_dir);
}

#[test]
fn a_check_call_does_not_enter_the_active_config() {
    let proposal = scratch("check");
    let lua_dir = scratch("check-lua");
    let source = "harn.prompt({ identity = \"Keep the gate.\" })\nharn.check({ id = \"code\", command = \"true\" })\n";
    let Err(error) = write_behavior(&proposal, "prompt.lua", source) else {
        panic!("a check call was stored");
    };
    assert_eq!(error.to_string(), "authority call is not a behavior edit");
    record_eval(&proposal, true).unwrap_or_else(|error| panic!("{error:?}"));
    fs::create_dir_all(proposal.join("behavior")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(proposal.join("behavior/prompt.lua"), source)
        .unwrap_or_else(|error| panic!("{error:?}"));
    let Err(refused) = accept_behavior(&lua_dir, &proposal) else {
        panic!("a check call was applied");
    };
    assert_eq!(refused.to_string(), "authority call is not a behavior edit");
    assert!(!lua_dir.join("behavior/prompt.lua").exists());
    let _ = fs::remove_dir_all(&proposal);
    let _ = fs::remove_dir_all(&lua_dir);
}

#[test]
fn a_note_call_is_not_a_behavior_edit() {
    let proposal = scratch("note");
    let source = "harn.role({\n  name = \"explorer\",\n  tools = { \"read\", \"ls\", \"grep\" },\n  instructions = \"Read the named paths.\\ndone: yes\",\n})\nharn.note({ text = \"Use explorer for docs.\" })\n";
    let Err(error) = write_behavior(&proposal, "roles.lua", source) else {
        panic!("a note call was stored");
    };
    assert_eq!(error.to_string(), "authority call is not a behavior edit");
    assert!(!error.to_string().contains("Use explorer for docs."));
    assert!(!proposal.join("behavior/roles.lua").exists());
    let _ = fs::remove_dir_all(&proposal);
}
