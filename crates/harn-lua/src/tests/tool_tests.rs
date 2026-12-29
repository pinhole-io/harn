use super::*;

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
