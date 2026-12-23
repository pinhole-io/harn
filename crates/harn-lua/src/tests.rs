use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{
    LuaError, Permissions, Query, Reload, Runtime, Verdict, load_snapshot, load_tree, run_tests,
};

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

#[test]
fn automations_register_and_fire_one_prompt() {
    let root = dir("jobs");
    write(
        &root.join("automations/review.lua"),
        r#"
harn.every("daily 08:00", { name = "review", rate = "60s" }, function(ctx)
  ctx:dispatch({ prompt = "Review open work" })
end)
harn.on("turn.completed", { name = "after", rate = "60s" }, function(ctx, ev)
  ctx:dispatch({ prompt = ev.name })
end)
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let jobs = runtime
        .automations()
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(jobs.len(), 2);
    let fired = runtime
        .fire_automation("review", "")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(fired.prompt, "Review open work");
    let event = runtime
        .fire_automation("after", "turn.completed")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(event.prompt, "turn.completed");
    write(
        &root.join("automations/dup.lua"),
        "harn.every(\"every 1m\", { name = \"review\" }, function() end)\n",
    );
    match runtime.reload_if_changed() {
        Ok(Reload::Failed(message)) => assert!(message.contains("duplicate")),
        other => panic!("reload was {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_empty_directory_has_no_snapshot() {
    let root = dir("empty");
    let snapshot = load_snapshot(&root).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(snapshot.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn before_tool_can_deny() {
    let root = dir("tool");
    write(
        &root.join("middleware/block.lua"),
        r#"
return harn.middleware({
  name = "block",
  fail = "open",
  on_tool_before = function(_, call)
    if call.tool == "shell" then
      return false
    end
  end,
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let effect = runtime
        .before_tool("s", "shell", "command://echo")
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert!(effect.denied);
    assert!(effect.aborted.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn harn_test_is_closed_until_the_runner_starts() {
    let root = dir("closed-test");
    write(
        &root.join("config.lua"),
        "harn.test(\"nope\", function() end)\n",
    );
    match Runtime::open(root.clone()) {
        Err(LuaError::Message(message)) => assert!(message.contains("harn lua test"), "{message}"),
        Ok(_) => panic!("harn.test ran during server load"),
        Err(error) => panic!("{error:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_tool_returns_json_and_cannot_see_os() {
    let root = dir("small-tool");
    write(
        &root.join("tools/note.lua"),
        r#"
harn.tool({
  name = "note",
  description = "Return the text.",
  schema = { type = "object", properties = { text = { type = "string" } } },
  run = function(ctx, args)
    assert(os == nil)
    assert(io == nil)
    ctx:dispatch({ prompt = "saved" })
    return { text = args.text }
  end,
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let specs = runtime.tools().unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "note");
    let effect = runtime
        .call_tool("note", r#"{"text":"hi"}"#)
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(effect.value["text"], "hi");
    assert_eq!(effect.prompt.as_deref(), Some("saved"));
    let blocked = dir("engine-tool");
    write(
        &blocked.join("tools/shell.lua"),
        r#"
harn.tool({
  name = "shell",
  description = "Must be rejected.",
  schema = { type = "object" },
  run = function() return {} end,
})
"#,
    );
    match Runtime::open(blocked.clone()) {
        Err(LuaError::Message(message)) => assert!(message.contains("engine"), "{message}"),
        Ok(_) => panic!("an engine tool name was accepted"),
        Err(error) => panic!("{error:?}"),
    }
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&blocked);
}

#[test]
fn tests_use_the_server_hooks() {
    let root = dir("lua-tests");
    write(
        &root.join("middleware/note.lua"),
        r#"
return harn.middleware({
  name = "note",
  fail = "closed",
  on_prompt = function(_, prompt)
    return prompt:prepend("note\n\n")
  end,
})
"#,
    );
    write(
        &root.join("tools/note.lua"),
        r#"
harn.tool({
  name = "note",
  description = "Return the text.",
  schema = { type = "object", properties = { text = { type = "string" } } },
  run = function(_, args)
    return { text = args.text }
  end,
})
"#,
    );
    write(
        &root.join("tests/prompt.lua"),
        r#"
harn.test("prepend", function()
  local effect = harn.hooks.prompt("s", "hello")
  assert(effect.text == "note\n\nhello")
  assert(os == nil)
  local value = harn.hooks.call("note", { text = "hi" })
  assert(value.text == "hi")
end)
harn.test("wrong", function()
  assert(false)
end)
"#,
    );
    write(&root.join("tests/empty.lua"), "return 1\n");
    let results =
        run_tests(std::slice::from_ref(&root)).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(
        results
            .iter()
            .any(|result| result.name == "prepend" && result.passed)
    );
    assert!(
        results
            .iter()
            .any(|result| result.name == "wrong" && !result.passed)
    );
    assert!(
        results
            .iter()
            .any(|result| result.file == "tests/empty.lua" && !result.passed)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_spinning_test_fails_and_the_next_test_runs() {
    let root = dir("spin-test");
    write(
        &root.join("tests/spin.lua"),
        r#"
harn.test("spin", function()
  while true do end
end)
harn.test("after", function()
  assert(os == nil)
end)
"#,
    );
    let started = Instant::now();
    let results =
        run_tests(std::slice::from_ref(&root)).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        results
            .iter()
            .any(|result| result.name == "spin" && !result.passed)
    );
    assert!(
        results
            .iter()
            .any(|result| result.name == "after" && result.passed)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_sandbox_escape_fails_the_suite() {
    let root = dir("escape");
    write(
        &root.join("tests/escape.lua"),
        r#"
harn.test("escape", function()
  _G.os = {}
end)
"#,
    );
    match run_tests(std::slice::from_ref(&root)) {
        Err(LuaError::Message(message)) => assert!(message.contains("sandbox escape"), "{message}"),
        Ok(_) => panic!("a restored os was accepted"),
        Err(error) => panic!("{error:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_package_allow_does_not_replace_the_user_layer() {
    let user = dir("user-layer");
    let package = dir("package-layer");
    write(
        &user.join("config.lua"),
        "harn.permissions({ preset = \"strict\" })\n",
    );
    write(
        &package.join("config.lua"),
        "harn.permissions({ preset = \"trusting\" })\n",
    );
    let snapshot =
        load_tree(&[user.clone(), package.clone()]).unwrap_or_else(|error| panic!("{error:?}"));
    let snapshot = snapshot.unwrap_or_else(|| panic!("snapshot was missing"));
    assert!(snapshot.permissions.configured);
    assert!(snapshot.package_permissions.configured);
    let runtime = Runtime::open_dirs(vec![user.clone(), package.clone()])
        .unwrap_or_else(|error| panic!("{error:?}"));
    let perms = runtime
        .permissions()
        .unwrap_or_else(|error| panic!("{error:?}"));
    let paths: Vec<PathBuf> = Vec::new();
    assert_eq!(
        perms.verdict(&Query {
            tool: "shell",
            command: Some("echo hi"),
            paths: &paths,
            project: &user,
            config_dir: Some(&user),
            resource: "command://echo",
        }),
        Verdict::Ask
    );
    let _ = fs::remove_dir_all(&user);
    let _ = fs::remove_dir_all(&package);
}

#[test]
fn an_explorer_overlay_keeps_only_tools_inside_the_ceiling() {
    let root = dir("explorer-ceiling");
    write(
        &root.join("config.lua"),
        r#"
harn.role({
  name = "explorer",
  tools = { "shell", "read", "ls", "grep" },
  instructions = "Look only.\ndone: yes",
})
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    let role = policy.role("explorer").unwrap_or_else(|| panic!("role"));
    assert_eq!(role.tools, vec!["read", "ls", "grep"]);
    assert_eq!(role.instructions.as_deref(), Some("Look only.\ndone: yes"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_explorer_read_list_drops_ls_and_grep() {
    let root = dir("explorer-read");
    write(
        &root.join("config.lua"),
        "harn.role({ name = \"explorer\", tools = { \"read\" } })\n",
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    let role = policy.role("explorer").unwrap_or_else(|| panic!("role"));
    assert_eq!(role.tools, vec!["read"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_explorer_shell_list_fails_the_load() {
    let root = dir("explorer-shell");
    write(
        &root.join("config.lua"),
        "harn.role({ name = \"explorer\", tools = { \"shell\" } })\n",
    );
    match Runtime::open(root.clone()) {
        Err(error) => assert!(
            error
                .to_string()
                .contains("role tools are outside the ceiling"),
            "{error}"
        ),
        Ok(_) => panic!("shell was accepted for explorer"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_package_cannot_restore_a_tool_the_user_removed() {
    let user = dir("policy-user");
    let package = dir("policy-package");
    write(
        &user.join("config.lua"),
        "harn.role({ name = \"explorer\", tools = { \"read\", \"grep\" } })\n",
    );
    write(
        &package.join("config.lua"),
        "harn.role({ name = \"explorer\", tools = { \"shell\", \"read\", \"ls\", \"grep\" } })\n",
    );
    let runtime = Runtime::open_dirs(vec![user.clone(), package.clone()])
        .unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    let role = policy.role("explorer").unwrap_or_else(|| panic!("role"));
    assert_eq!(role.tools, vec!["read", "grep"]);
    let _ = fs::remove_dir_all(&user);
    let _ = fs::remove_dir_all(&package);
}

#[test]
fn an_empty_policy_keeps_the_rust_defaults() {
    let root = dir("policy-empty");
    write(&root.join("config.lua"), "-- no policy\n");
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    assert!(policy.identity.is_none());
    assert!(policy.roles.is_empty());
    assert!(policy.code_command().is_none());
    assert!(policy.config_path().is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_lua_identity_and_code_command_are_recorded() {
    let root = dir("policy-text");
    write(
        &root.join("config.lua"),
        r#"
harn.prompt({ identity = "Lua identity." })
harn.check({ id = "code", command = "cargo test -p harn" })
harn.check({ id = "config", path = "harn.toml" })
"#,
    );
    let runtime = Runtime::open(root.clone()).unwrap_or_else(|error| panic!("{error:?}"));
    let policy = runtime.policy().unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(policy.identity.as_deref(), Some("Lua identity."));
    assert_eq!(policy.code_command(), Some("cargo test -p harn"));
    assert_eq!(policy.config_path(), Some("harn.toml"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_check_that_asks_for_a_process_fails_closed() {
    let root = dir("policy-sealed");
    write(
        &root.join("config.lua"),
        "harn.check({ id = \"code\", command = os.execute(\"true\") })\n",
    );
    match Runtime::open(root.clone()) {
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("os") || message.contains("nil"),
                "{message}"
            );
        }
        Ok(_) => panic!("os.execute was accepted"),
    }
    let _ = fs::remove_dir_all(&root);
}
