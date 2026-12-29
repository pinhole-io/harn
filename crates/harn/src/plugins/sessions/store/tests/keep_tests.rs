use super::*;

#[test]
fn fork_writes_a_new_file_and_records_the_parent() {
    let root = temp_root("fork");
    let mut session = Session::disk(&root, "/work");
    let first = must(session.append_user("one"), "user");
    must(session.append_assistant(assistant("a")), "assistant");
    must(session.append_user("two"), "user");
    let source = some(session.path(), "path").display().to_string();
    let old_id = session.id().to_string();
    must(session.fork(Some(&first)), "fork");
    assert_ne!(session.id(), old_id);
    assert_eq!(session.parent_session(), Some(source.as_str()));
    let projection = session.projection();
    assert_eq!(projection.messages.len(), 1);
    assert_eq!(projection.messages[0].text, "one");
    let path = some(session.path(), "fork path");
    assert!(path.is_file());
    let text = must(fs::read_to_string(path), "read");
    assert!(some(text.lines().next(), "header").contains("parentSession"));
    let loaded = Session::resume(&root, "/work");
    assert_eq!(loaded.id(), session.id());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn compaction_drops_older_messages_and_keeps_the_tail() {
    let mut session = Session::memory("/work");
    must(session.append_user("old"), "user");
    must(session.append_assistant(assistant("gone")), "assistant");
    let keep = must(session.append_user("keep"), "user");
    must(session.append_assistant(assistant("stay")), "assistant");
    must(
        session.append_compaction("talked about the old turn", Some(&keep), 40),
        "compact",
    );
    let projection = session.projection();
    assert_eq!(
        projection
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["keep", "stay"]
    );
    assert!(projection.system_note.contains("talked about the old turn"));
    assert!(
        !projection
            .messages
            .iter()
            .any(|message| message.text == "old" || message.text == "gone")
    );
}

#[test]
fn tool_entries_stay_out_of_the_model_projection() {
    let mut session = Session::memory("/work");
    must(session.append_user("look"), "user");
    must(
        session.append_tool(super::super::ToolDraft {
            name: "read".to_string(),
            phase: "result".to_string(),
            ok: true,
            error: String::new(),
            arguments: "{}".to_string(),
            command_id: String::new(),
            call_id: String::new(),
            result: String::new(),
        }),
        "tool",
    );
    must(session.append_assistant(assistant("done")), "assistant");
    let projection = session.projection();
    assert_eq!(projection.messages.len(), 2);
    assert!(
        session
            .entries()
            .iter()
            .any(|entry| { matches!(entry.body, Body::Tool { ref name, .. } if name == "read") })
    );
}

#[test]
fn the_latest_model_on_the_path_is_visible() {
    let mut session = Session::memory("/work");
    must(session.append_model("openai:one"), "model");
    must(session.append_user("hi"), "user");
    must(session.append_model("openai:two"), "model");
    let projection = session.projection();
    assert_eq!(projection.model.as_deref(), Some("openai:two"));
}

#[test]
fn a_long_tail_is_the_kept_cut() {
    let mut session = Session::memory("/work");
    must(session.append_user(&"a".repeat(100_000)), "old");
    must(
        session.append_assistant(assistant("old reply")),
        "assistant",
    );
    let keep = must(session.append_user("keep"), "user");
    let cut = must(session.plan_cut(), "cut");
    assert_eq!(cut.first_kept_id.as_deref(), Some(keep.as_str()));
    assert!(cut.older_text.contains("user: "));
    assert!(!cut.older_text.contains("keep"));
}

#[test]
fn tool_inflated_prompt_tokens_do_not_force_compact() {
    let mut session = Session::memory("/work");
    must(session.append_user("keep the plan"), "user");
    must(
        session.append_assistant(assistant("plan DY1E7F31 details")),
        "assistant",
    );
    must(session.append_user("stack is up"), "user");
    let mut fat = assistant("worked through tools");
    fat.prompt_tokens = Some(60_787);
    must(session.append_assistant(fat), "assistant");
    must(session.append_user("cont"), "user");
    let budget = crate::turns::ModelBudget {
        context_tokens: 64_000,
        output_reserve: 16_384,
    };
    assert!(
        !session.over_budget(budget),
        "in-turn tool prompt sizes must not mark a small projection over budget"
    );
    let projection = session.projection();
    assert!(
        projection
            .messages
            .iter()
            .any(|message| message.text.contains("plan DY1E7F31")),
        "history should still be in the model projection"
    );
}

#[test]
fn a_saved_leaf_keeps_the_turn_order() {
    let mut session = Session::memory("/work");
    must(session.append_model("openai:test"), "model");
    must(session.append_thinking("high"), "thinking");
    must(session.append_user("hello"), "user");
    let mut reply = assistant("there");
    reply.reasoning = "because".to_string();
    must(session.append_assistant(reply), "assistant");
    let lines = session.saved_lines();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].role, SavedRole::User);
    assert_eq!(lines[0].text, "hello");
    assert_eq!(lines[1].role, SavedRole::Thinking);
    assert_eq!(lines[1].text, "because");
    assert_eq!(lines[2].role, SavedRole::Assistant);
    assert_eq!(lines[2].text, "there");
    assert_eq!(session.saved_model(), "openai:test");
    assert_eq!(session.saved_thinking(), "high");
}

#[test]
fn short_visible_path_still_cuts_when_keep_window_covers_all() {
    let mut session = Session::memory("/work");
    must(session.append_user("first"), "user");
    must(session.append_assistant(assistant("one")), "assistant");
    let keep = must(session.append_user("second"), "user");
    must(session.append_assistant(assistant("two")), "assistant");
    let cut = must(session.plan_cut(), "cut");
    assert_eq!(cut.first_kept_id.as_deref(), Some(keep.as_str()));
    assert!(cut.older_text.contains("first"));
    assert!(!cut.older_text.contains("second"));
}
