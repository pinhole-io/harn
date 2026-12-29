use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{
    LuaError, Permissions, Query, Reload, Runtime, Verdict, load_snapshot, load_tree, run_tests,
};

mod server_tests;
mod tool_tests;

fn dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "harn-lua-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error:?}"));
    path
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error:?}"));
    }
    fs::write(path, text).unwrap_or_else(|error| panic!("{error:?}"));
}

#[test]
fn loadfile_is_nil_and_string_rep_is_capped() {
    let root = dir("seal");
    write(
        &root.join("config.lua"),
        r#"
assert(loadfile == nil)
assert(load == nil)
assert(dofile == nil)
assert(os == nil)
assert(io == nil)
local ok = pcall(function() string.rep("x", 10001) end)
assert(ok == false)
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let overlay = runtime.config().unwrap_or_else(|error| panic!("{error:?}"));
    assert!(overlay.model.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_open_loop_keeps_the_prompt_and_the_next_call_still_runs() {
    let root = dir("loop");
    write(
        &root.join("config.lua"),
        "harn.permissions({ preset = \"strict\" })\n",
    );
    write(
        &root.join("middleware/spin.lua"),
        r#"
return harn.middleware({
  name = "spin",
  fail = "open",
  on_prompt = function()
    coroutine.wrap(function()
      while true do end
    end)()
  end,
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let started = Instant::now();
    let effect = runtime
        .prepare_prompt("s", "first")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(effect.aborted.is_none());
    assert!(!effect.notes.is_empty());
    assert_eq!(effect.text, "first");
    let next = runtime
        .prepare_prompt("s", "second")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(next.text, "second");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_closed_hook_aborts_the_prompt() {
    let root = dir("closed");
    write(
        &root.join("middleware/stop.lua"),
        r#"
return harn.middleware({
  name = "stop",
  fail = "closed",
  on_prompt = function()
    error("stop this turn")
  end,
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let effect = runtime
        .prepare_prompt("s", "keep")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(effect.text, "keep");
    assert!(
        effect
            .aborted
            .as_deref()
            .is_some_and(|message| message.contains("stop"))
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn middleware_can_prepend_context() {
    let root = dir("prompt");
    write(
        &root.join("middleware/note.lua"),
        r#"
return harn.middleware({
  name = "note",
  fail = "closed",
  on_prompt = function(ctx, prompt)
    harn.kv.set("last", prompt.text)
    harn.log("saw " .. ctx.session)
    return prompt:prepend("note\n\n")
  end,
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let effect = runtime
        .prepare_prompt("s", "hello")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert!(effect.changed);
    assert_eq!(effect.text, "note\n\nhello");
    assert!(effect.aborted.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_broken_reload_keeps_the_previous_middleware() {
    let root = dir("reload");
    let path = root.join("middleware/note.lua");
    write(
        &path,
        r#"
return harn.middleware({
  name = "note",
  fail = "open",
  on_prompt = function(_, prompt)
    return prompt:prepend("ok ")
  end,
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    write(
        &root.join("middleware/bad.lua"),
        "return harn.middleware({\n",
    );
    match runtime.reload_if_changed() {
        Ok(Reload::Failed(message)) if !message.is_empty() => {}
        other => panic!("reload was {other:?}"),
    }
    let effect = runtime
        .prepare_prompt("s", "text")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(effect.text, "ok text");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_large_file_is_rejected() {
    let root = dir("large");
    let mut body = String::from("-- ");
    body.push_str(&"x".repeat(64 * 1024));
    write(&root.join("config.lua"), &body);
    match Runtime::open(root.clone()) {
        Err(LuaError::Message(message)) => assert!(message.contains("64 KiB")),
        Ok(_) => panic!("a large file was accepted"),
        Err(error) => panic!("{error:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn config_and_permissions_load_from_config_lua() {
    let root = dir("config");
    write(
        &root.join("config.lua"),
        r#"
harn.config({
  model = "openai:from-lua",
  thinking = "low",
  shell_host = false,
})
harn.permissions({
  preset = "balanced",
  fallback = "deny",
  rules = {
    { tool = "shell", command = "git status", decide = "allow" },
  },
})
"#,
    );
    let snapshot = load_snapshot(&root)
        .unwrap_or_else(|error| panic!("{error:?}"))
        .unwrap_or_else(|| panic!("missing snapshot"));
    assert_eq!(snapshot.overlay.model.as_deref(), Some("openai:from-lua"));
    assert_eq!(snapshot.overlay.thinking.as_deref(), Some("low"));
    assert!(snapshot.permissions.configured);
    let perms =
        Permissions::compile(&snapshot.permissions).unwrap_or_else(|error| panic!("{error:?}"));
    let project = root.clone();
    let verdict = perms.verdict(&Query {
        tool: "shell",
        command: Some("git status"),
        paths: &[],
        project: &project,
        config_dir: Some(&root),
        resource: "command://git status",
    });
    assert_eq!(verdict, Verdict::Allow);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_role_that_drops_the_done_phrase_fails_the_load() {
    let root = dir("done-phrase");
    write(
        &root.join("behavior/roles.lua"),
        r#"
harn.role({
  name = "explorer",
  tools = { "read", "ls", "grep" },
  instructions = "Read the named paths.",
})
"#,
    );
    match Runtime::open(root.clone()) {
        Err(LuaError::Message(message)) => {
            assert!(message.contains("explorer instructions omit done: yes"));
            assert!(!message.contains("Read the named paths"));
        }
        Ok(_) => panic!("explorer instructions dropped the done line"),
        Err(error) => panic!("{error:?}"),
    }
    write(
        &root.join("behavior/roles.lua"),
        r#"
harn.role({
  name = "reviewer",
  tools = { "read", "ls", "grep" },
  instructions = "End with verdict: accept.",
})
"#,
    );
    match Runtime::open(root.clone()) {
        Err(LuaError::Message(message)) => {
            assert!(message.contains("reviewer instructions omit the verdict line"));
            assert!(!message.contains("End with"));
        }
        Ok(_) => panic!("reviewer instructions dropped the reject line"),
        Err(error) => panic!("{error:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn generic_instructions_do_not_need_a_done_line() {
    let root = dir("generic-role");
    write(
        &root.join("behavior/roles.lua"),
        r#"
harn.role({
  name = "generic",
  tools = { "read" },
  instructions = "Finish the assigned task.",
})
harn.role({
  name = "reviewer",
  tools = { "read", "ls", "grep" },
  instructions = "End with one line: verdict: accept or verdict: reject.",
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    let Some(generic) = policy.role("generic") else {
        panic!("generic role");
    };
    assert_eq!(
        generic.instructions.as_deref(),
        Some("Finish the assigned task.")
    );
    let Some(reviewer) = policy.role("reviewer") else {
        panic!("reviewer role");
    };
    assert!(
        reviewer
            .instructions
            .as_deref()
            .is_some_and(|text| text.contains("verdict: accept"))
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_bad_note_keeps_the_previous_append() {
    let root = dir("note");
    write(
        &root.join("config.lua"),
        "harn.note({ text = \"Use explorer for docs.\" })\n",
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(policy.note.as_deref(), Some("Use explorer for docs."));
    write(&root.join("config.lua"), "harn.note({ text = \"\" })\n");
    match runtime.reload_if_changed() {
        Ok(Reload::Failed(message)) => {
            assert!(message.contains("note text is invalid"));
            assert!(!message.contains("Use explorer for docs."));
        }
        other => panic!("reload was {other:?}"),
    }
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(policy.note.as_deref(), Some("Use explorer for docs."));
    write(
        &root.join("behavior/roles.lua"),
        "harn.note({ text = \"hidden append\" })\n",
    );
    match runtime.reload_if_changed() {
        Ok(Reload::Failed(message)) => {
            assert!(message.contains("authority call is not a behavior edit"));
        }
        other => panic!("reload was {other:?}"),
    }
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(policy.note.as_deref(), Some("Use explorer for docs."));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unknown_config_keys_fail_the_load() {
    let root = dir("unknown");
    write(
        &root.join("config.lua"),
        "harn.config({ token = \"secret\" })\n",
    );
    match Runtime::open(root.clone()) {
        Err(LuaError::Message(message)) => assert!(message.contains("unknown config key")),
        Ok(_) => panic!("an unknown key was accepted"),
        Err(error) => panic!("{error:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}
