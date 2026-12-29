use super::*;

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
