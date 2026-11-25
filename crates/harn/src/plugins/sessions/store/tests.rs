use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use super::format::{Body, StoredPending, encode_cwd};
use super::{
    AssistantDraft, ConversationOrigin, ConversationVisibility, MAX_SESSION_BYTES, SavedRole,
    Session, SessionError,
};

fn temp_root(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "harn-session-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    if let Err(err) = fs::create_dir_all(&path) {
        panic!("temp dir: {err}");
    }
    path
}

fn must<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("{what}: {err}"),
    }
}

fn some<T>(value: Option<T>, what: &str) -> T {
    match value {
        Some(value) => value,
        None => panic!("missing {what}"),
    }
}

fn assistant(text: &str) -> AssistantDraft {
    AssistantDraft {
        text: text.to_string(),
        model: "openai:test".to_string(),
        thinking: "none".to_string(),
        reasoning: String::new(),
        prompt_tokens: None,
        cached_tokens: None,
        command_id: String::new(),
    }
}

#[test]
fn utc_epoch_is_stable() {
    assert_eq!(super::format_utc(0, 0), "1970-01-01T00:00:00.000Z");
}

#[test]
fn cwd_encoding_matches_pi() {
    assert_eq!(encode_cwd("/home/nick/work"), "--home-nick-work--");
    assert_eq!(encode_cwd("C:\\work"), "--C--work--");
}

#[test]
fn round_trip_writes_a_private_file_and_continues_the_newest() {
    let root = temp_root("round");
    let mut older = Session::disk(&root, "/work");
    must(older.append_user("old"), "user");
    thread::sleep(Duration::from_millis(20));
    let mut newer = Session::disk(&root, "/work");
    let user = must(newer.append_user("new"), "user");
    must(newer.append_assistant(assistant("reply")), "assistant");
    let path = some(newer.path(), "path").to_path_buf();
    let mode = must(fs::metadata(&path), "meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let parent = some(path.parent(), "parent");
    let dir_mode = must(fs::metadata(parent), "dir").permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let text = must(fs::read_to_string(&path), "read");
    let mut lines = text.lines();
    let header = some(lines.next(), "header");
    assert!(header.contains("\"type\":\"session\""));
    assert!(header.contains("\"version\":3"));
    assert!(header.contains("\"cwd\":\"/work\""));
    let message = some(lines.next(), "message");
    assert!(message.contains("\"parentId\":null"));
    assert!(message.contains("\"role\":\"user\""));
    assert!(message.contains("\"text\":\"new\""));
    let loaded = Session::resume(&root, "/work");
    assert_eq!(loaded.id(), newer.id());
    assert_eq!(loaded.leaf_id(), newer.leaf_id());
    let projection = loaded.projection();
    assert_eq!(
        projection
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["new", "reply"]
    );
    assert_eq!(projection.messages[0].text, "new");
    assert!(loaded.entries().iter().any(|entry| entry.id == user));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn old_headers_load_as_user_conversations() {
    let root = temp_root("migration");
    let dir = root.join(encode_cwd("/work"));
    must(fs::create_dir_all(&dir), "dir");
    let path = dir.join("2000-01-01T00-00-00-000Z_old.jsonl");
    let mut file = must(File::create(&path), "file");
    must(
        file.write_all(
            br#"{"type":"session","version":1,"id":"old","timestamp":"2000-01-01T00:00:00.000Z","cwd":"/work"}
"#,
        ),
        "header",
    );
    let loaded = Session::load_by_id(&root, "/work", "old");
    let loaded = some(loaded, "old conversation");
    assert_eq!(loaded.visibility(), ConversationVisibility::User);
    assert_eq!(loaded.origin(), ConversationOrigin::User);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dispatcher_origin_survives_persistence() {
    let root = temp_root("dispatcher-origin");
    let mut session = Session::disk_with_origin(
        &root,
        "/work",
        ConversationVisibility::User,
        ConversationOrigin::Dispatcher,
    );
    must(session.persist_header(), "persist header");
    let id = session.id().to_string();
    let loaded = some(
        Session::load_by_id(&root, "/work", &id),
        "dispatcher conversation",
    );
    assert_eq!(loaded.origin(), ConversationOrigin::Dispatcher);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn internal_conversations_are_marked_in_the_snapshot() {
    let root = temp_root("internal");
    let session = Session::disk_with_visibility(&root, "/work", ConversationVisibility::Internal);
    assert_eq!(session.visibility(), ConversationVisibility::Internal);
    assert_eq!(
        session.snapshot().visibility,
        harn_protocol::v1::ConversationVisibility::Internal as i32
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn conversation_summary_has_normalized_bounded_preview_and_activity() {
    let mut session = Session::memory("/work");
    let empty = session.snapshot();
    assert_eq!(empty.updated_at, empty.created_at);
    thread::sleep(Duration::from_millis(2));
    let text = format!("  first\n\n{}  ", "word ".repeat(200));
    must(session.append_user(&text), "user");
    let snapshot = session.snapshot();
    assert!(snapshot.preview.starts_with("first word word"));
    assert!(snapshot.preview.chars().count() <= 160);
    assert_ne!(snapshot.updated_at, snapshot.created_at);
}

#[test]
fn skill_invoke_keeps_slash_line_for_clients_and_body_for_the_model() {
    let root = temp_root("skill-display");
    let mut session = Session::disk(&root, "/work");
    let display = "/story about a dog";
    let body = "# Pirate Story\n\nTell the story.\n\nabout a dog";
    must(
        session.append_user_with_model_text(display, body, "cmd-1"),
        "skill user",
    );
    let projection = session.projection();
    assert_eq!(projection.messages.len(), 1);
    assert_eq!(projection.messages[0].text, body);
    let snapshot = session.snapshot();
    let user = some(snapshot.entries.first(), "entry");
    match &user.body {
        Some(harn_protocol::v1::session_entry::Body::User(entry)) => {
            assert_eq!(entry.text, display);
        }
        other => panic!("unexpected body: {other:?}"),
    }
    assert_eq!(session.preview(), display);
    let path = some(session.path(), "path").to_path_buf();
    let text = must(fs::read_to_string(&path), "read");
    assert!(text.contains("\"text\":\"/story about a dog\""));
    assert!(text.contains("\"modelText\":"));
    assert!(text.contains("Pirate Story"));
    let loaded = Session::resume(&root, "/work");
    assert_eq!(loaded.projection().messages[0].text, body);
    let loaded_snap = loaded.snapshot();
    let loaded_user = some(loaded_snap.entries.first(), "loaded entry");
    match &loaded_user.body {
        Some(harn_protocol::v1::session_entry::Body::User(entry)) => {
            assert_eq!(entry.text, display);
        }
        other => panic!("unexpected body: {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_bad_header_starts_a_fresh_session_and_leaves_the_file() {
    let root = temp_root("bad");
    let dir = root.join(encode_cwd("/work"));
    must(fs::create_dir_all(&dir), "dir");
    let path = dir.join("2000-01-01T00-00-00-000Z_bad.jsonl");
    let mut file = must(File::create(&path), "file");
    must(writeln!(file, "not-json"), "write");
    let loaded = Session::resume(&root, "/work");
    assert!(loaded.entries().is_empty());
    assert!(loaded.path().is_none());
    assert!(path.is_file());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn store_rejects_unsafe_conversation_ids() {
    let root = temp_root("unsafe-id");
    assert!(Session::load_by_id(&root, "/work", "").is_none());
    assert!(Session::load_by_id(&root, "/work", "a/../../b").is_none());
    assert!(Session::load_by_id(&root, "/work", "a\\b").is_none());
    assert!(Session::load_by_id(&root, "/work", "bad\0id").is_none());
    assert!(Session::load_by_id(&root, "/work", &"a".repeat(129)).is_none());
    assert!(matches!(Session::delete_any(&root, "../x"), Ok(false)));

    let dir = root.join(encode_cwd("/work"));
    must(fs::create_dir_all(&dir), "dir");
    let path = dir.join("2000-01-01T00-00-00-000Z_ok.jsonl");
    let mut file = must(File::create(&path), "file");
    must(
        writeln!(
            file,
            r#"{{"type":"session","version":3,"id":"../evil","timestamp":"2000-01-01T00:00:00.000Z","cwd":"/work"}}"#
        ),
        "header",
    );
    assert!(Session::load_by_id(&root, "/work", "ok").is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn finish_pending_rolls_back_when_a_later_entry_cannot_fit() {
    let root = temp_root("finish-pending");
    let mut session = Session::disk(&root, "/work");
    let pending = StoredPending {
        command_id: "cmd-1".to_string(),
        mode: "queue".to_string(),
        target_command_id: String::new(),
        text: "later".to_string(),
        images: Vec::new(),
    };
    must(session.append_pending(pending.clone()), "pending one");
    must(session.append_pending(pending), "pending two");
    session.testing_set_bytes(MAX_SESSION_BYTES);
    assert!(matches!(
        session.finish_pending("cmd-1", false),
        Err(SessionError::TooLarge)
    ));
    assert_eq!(session.pending_records().len(), 2);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn list_file_is_private_and_leaves_no_temp_file() {
    let root = temp_root("list-atomic");
    let mut session = Session::disk(&root, "/work");
    must(session.append_user("hello"), "user");
    let list = root
        .join(encode_cwd("/work"))
        .join(format!("{}.list", session.id()));
    let mode = must(fs::metadata(&list), "list meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let dir = some(list.parent(), "list dir");
    let entries = must(fs::read_dir(dir), "dir");
    for entry in entries.flatten() {
        assert!(
            !entry.file_name().to_string_lossy().ends_with(".tmp"),
            "temp list file remains"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tree_navigation_before_a_user_entry_and_a_full_file_does_not_move_it() {
    let mut session = Session::memory("/work");
    let first = must(session.append_user("one"), "user");
    must(session.append_assistant(assistant("a")), "assistant");
    must(session.append_user("two"), "user");
    let leaf = some(session.leaf_id(), "leaf").to_string();
    must(session.branch_to(&first, None), "branch");
    must(session.append_user("other"), "user");
    let projection = session.projection();
    assert_eq!(
        projection
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["other"]
    );
    assert!(projection.system_note.is_empty());
    let current = some(session.leaf_id(), "leaf").to_string();
    session.testing_set_bytes(MAX_SESSION_BYTES);
    let err = match session.branch_to(&first, None) {
        Ok(()) => panic!("expected a full file"),
        Err(err) => err,
    };
    assert!(matches!(err, SessionError::TooLarge));
    assert_eq!(session.leaf_id(), Some(current.as_str()));
    assert_ne!(session.leaf_id(), Some(leaf.as_str()));
}

#[test]
fn tree_navigation_before_a_user_entry_keeps_the_prompt_out_of_the_active_path() {
    let mut session = Session::memory("/work");
    must(session.append_user("one"), "user");
    must(
        session.append_assistant(assistant("first reply")),
        "assistant",
    );
    let second = must(session.append_user("two"), "user");
    must(
        session.append_assistant(assistant("second reply")),
        "assistant",
    );

    must(session.branch_to(&second, None), "branch");

    assert_eq!(session.projection().messages.len(), 2);
    assert_eq!(
        session
            .projection()
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["one", "first reply"]
    );
    assert!(
        session.entries().iter().any(
            |entry| matches!(entry.body, Body::Branch { ref summary, .. } if summary.is_empty())
        )
    );
}

#[test]
fn tree_navigation_to_an_assistant_keeps_the_conversation_visible() {
    let mut session = Session::memory("/work");
    must(session.append_user("one"), "user");
    let assistant_id = must(
        session.append_assistant(assistant("first reply")),
        "assistant",
    );
    must(session.append_user("two"), "user");
    must(
        session.append_assistant(assistant("second reply")),
        "assistant",
    );

    must(session.branch_to(&assistant_id, None), "tree navigation");

    assert_eq!(
        session
            .projection()
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["one", "first reply"]
    );
}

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
        session.append_tool(super::ToolDraft {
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
