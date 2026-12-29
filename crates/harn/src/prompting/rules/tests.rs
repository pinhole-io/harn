use super::*;

const BASE: &str = "You are Harn. Answer the user.";

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox/rules")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn write_rule(dir: &Path, name: &str, contents: &str) -> bool {
    std::fs::create_dir_all(dir).is_ok() && std::fs::write(dir.join(name), contents).is_ok()
}

#[test]
fn always_apply_joins_the_prompt() {
    let dir = scratch("always");
    let missing = scratch("always-missing");
    assert!(write_rule(
        &dir,
        "brief.md",
        "---\nid: brief\ncategory: style\nalwaysApply: true\n---\nBe brief.\n"
    ));
    let prompt = render(BASE, "hello", &missing, &dir);
    assert!(prompt.contains("### brief (style)"));
    assert!(prompt.contains("Be brief."));
    assert!(prompt.starts_with(BASE));
}

#[test]
fn a_rule_without_a_match_stays_out() {
    let dir = scratch("idle");
    let missing = scratch("idle-missing");
    assert!(write_rule(
        &dir,
        "rust.md",
        "---\nid: rust\npaths: [\"src/**/*.rs\"]\n---\nUse Result.\n"
    ));
    let prompt = render(BASE, "hello", &missing, &dir);
    assert_eq!(prompt, BASE);
}

#[test]
fn a_path_mention_attaches_the_rule() {
    let dir = scratch("paths");
    let missing = scratch("paths-missing");
    assert!(write_rule(
        &dir,
        "rust.md",
        "---\nid: rust\npaths: [\"src/**/*.rs\"]\n---\nUse Result.\n"
    ));
    let prompt = render(BASE, "see @src/main.rs please", &missing, &dir);
    assert!(prompt.contains("Use Result."));
    let email = render(BASE, "mail user@src/main.rs", &missing, &dir);
    assert_eq!(email, BASE);
}

#[test]
fn the_user_file_keeps_its_body() {
    let user = scratch("user-tier");
    let project = scratch("project-tier");
    assert!(write_rule(
        &user,
        "tone.md",
        "---\nid: tone\nalwaysApply: true\n---\nUser copy.\n"
    ));
    assert!(write_rule(
        &project,
        "tone.md",
        "---\nid: tone\nalwaysApply: true\n---\nProject copy.\n"
    ));
    let prompt = render(BASE, "hello", &user, &project);
    assert!(prompt.contains("User copy."));
    assert!(!prompt.contains("Project copy."));
}

#[test]
fn a_large_file_and_a_symlink_are_skipped() {
    let dir = scratch("skip");
    let missing = scratch("skip-missing");
    let mut huge = String::from("---\nid: huge\nalwaysApply: true\n---\n");
    huge.push_str(&"x".repeat((MAX_FILE_BYTES as usize) + 1));
    assert!(write_rule(&dir, "huge.md", &huge));
    assert!(write_rule(
        &dir,
        "kept.md",
        "---\nid: kept\nalwaysApply: true\n---\nKept.\n"
    ));
    let outside = scratch("skip-outside");
    assert!(write_rule(
        &outside,
        "secret.md",
        "---\nid: secret\nalwaysApply: true\n---\nSECRET_BODY\n"
    ));
    assert!(std::os::unix::fs::symlink(outside.join("secret.md"), dir.join("link.md")).is_ok());
    let prompt = render(BASE, "hello", &missing, &dir);
    assert!(prompt.contains("Kept."));
    assert!(!prompt.contains("SECRET_BODY"));
    assert!(!prompt.contains("xxx"));
}

#[test]
fn always_apply_is_stable_and_a_path_rule_is_matched() {
    let dir = scratch("split");
    let missing = scratch("split-missing");
    assert!(write_rule(
        &dir,
        "brief.md",
        "---\nid: brief\ncategory: style\nalwaysApply: true\n---\nBe brief.\n"
    ));
    assert!(write_rule(
        &dir,
        "rust.md",
        "---\nid: rust\npaths: [\"src/**/*.rs\"]\n---\nUse Result.\n"
    ));
    let blocks = blocks_for("see @src/main.rs please", &missing, &dir);
    let stable = blocks.stable.unwrap_or_else(|| panic!("stable rules"));
    let matched = blocks.matched.unwrap_or_else(|| panic!("matched rules"));
    assert!(stable.contains("Be brief."));
    assert!(!stable.contains("Use Result."));
    assert!(matched.contains("Use Result."));
    assert!(!matched.contains("Be brief."));
}

#[test]
fn a_cached_catalog_reloads_when_the_file_changes() {
    let dir = scratch("reload");
    let missing = scratch("reload-missing");
    assert!(write_rule(
        &dir,
        "brief.md",
        "---\nid: brief\nalwaysApply: true\n---\nOne.\n"
    ));
    let first = blocks_for("hello", &missing, &dir);
    assert!(
        first
            .stable
            .unwrap_or_else(|| panic!("first"))
            .contains("One.")
    );
    assert!(write_rule(
        &dir,
        "brief.md",
        "---\nid: brief\nalwaysApply: true\n---\nTwo lines now.\n"
    ));
    let second = blocks_for("hello", &missing, &dir);
    let stable = second.stable.unwrap_or_else(|| panic!("second"));
    assert!(stable.contains("Two lines now."));
    assert!(!stable.contains("One."));
}

#[test]
fn glob_matches_a_nested_rust_file() {
    assert!(path_matches("src/**/*.rs", "src/main.rs"));
    assert!(path_matches("src/**/*.rs", "src/a/b.rs"));
    assert!(!path_matches("*.md", "dir/notes.md"));
    assert!(path_matches("lib.rs", "src/lib.rs"));
}

#[test]
fn a_choice_rule_joins_the_choice_block() {
    let dir = scratch("choice");
    let missing = scratch("choice-missing");
    assert!(write_rule(
        &dir,
        "tone.md",
        "---\nid: tone\ndescription: Short answers.\n---\nUse few words.\n"
    ));
    assert!(write_rule(
        &dir,
        "brief.md",
        "---\nid: brief\nalwaysApply: true\n---\nBe brief.\n"
    ));
    let blocks = blocks_for("hello", &missing, &dir);
    let stable = blocks.stable.unwrap_or_else(|| panic!("always rule"));
    let choice = blocks.choice.unwrap_or_else(|| panic!("choice rule"));
    assert!(stable.contains("Be brief."));
    assert!(!stable.contains("Use few words."));
    assert!(!stable.contains("Short answers."));
    assert!(choice.contains("Follow a rule only when its description fits the request."));
    assert!(choice.contains("Short answers."));
    assert!(choice.contains("Use few words."));
    assert!(!choice.contains("Be brief."));
    assert!(blocks.matched.is_none());
}

#[test]
fn put_rejects_a_parent_path_and_a_symlink() {
    let dir = scratch("put-guard");
    let outside = scratch("put-outside");
    assert!(std::fs::create_dir_all(&outside).is_ok());
    let secret = outside.join("secret.txt");
    assert!(std::fs::write(&secret, "SECRET_BODY").is_ok());
    let rejected = put_in(&dir, "../secret", RuleMode::Always, "", &[], "nope");
    assert_eq!(rejected, Err(RuleWriteError::InvalidId));
    assert_eq!(
        std::fs::read_to_string(&secret).ok().as_deref(),
        Some("SECRET_BODY")
    );
    assert!(std::fs::create_dir_all(&dir).is_ok());
    assert!(std::os::unix::fs::symlink(&secret, dir.join("brief.md")).is_ok());
    let linked = put_in(&dir, "brief", RuleMode::Always, "", &[], "Be brief.");
    assert_eq!(linked, Err(RuleWriteError::Io));
    assert_eq!(
        std::fs::read_to_string(&secret).ok().as_deref(),
        Some("SECRET_BODY")
    );
}

#[test]
fn a_deleted_rule_leaves_the_list() {
    let dir = scratch("delete-rule");
    let missing = scratch("delete-missing");
    put_in(&dir, "brief", RuleMode::Always, "", &[], "Be brief.")
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    put_in(
        &dir,
        "tone",
        RuleMode::Choice,
        "Short answers.",
        &[],
        "Use few words.",
    )
    .unwrap_or_else(|error| panic!("save choice: {error:?}"));
    let saved = list_in(&dir, &missing).unwrap_or_else(|error| panic!("list: {error:?}"));
    assert_eq!(saved.len(), 2);
    assert!(saved.iter().all(|rule| rule.editable));
    let mode = std::fs::metadata(dir.join("brief.md"))
        .unwrap_or_else(|error| panic!("file: {error:?}"))
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    delete_in(&dir, "brief").unwrap_or_else(|error| panic!("delete: {error:?}"));
    let left = list_in(&dir, &missing).unwrap_or_else(|error| panic!("list again: {error:?}"));
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "tone");
    assert_eq!(left[0].mode, RuleMode::Choice);
    let blocks = blocks_for("hello", &missing, &dir);
    assert!(blocks.stable.is_none());
    assert!(
        blocks
            .choice
            .unwrap_or_else(|| panic!("choice"))
            .contains("Use few words.")
    );
}
