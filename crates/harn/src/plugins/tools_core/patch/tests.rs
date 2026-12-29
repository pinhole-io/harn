use super::*;

#[test]
fn parses_update_add_and_delete() {
    let document = "\
*** Begin Patch
*** Update File: src/a.rs
@@
 fn a() {
-    old();
+    new();
 }
*** Add File: src/b.rs
+hello
*** Delete File: src/c.rs
*** End Patch
";
    let ops = match parse(document) {
        Ok(ops) => ops,
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(ops.len(), 3);
    match &ops[0] {
        Op::Update { path, hunks } => {
            assert_eq!(path, "src/a.rs");
            assert_eq!(hunks.len(), 1);
            assert_eq!(hunks[0].change_context, None);
            assert_eq!(hunks[0].old_lines, vec!["fn a() {", "    old();", "}"]);
            assert_eq!(hunks[0].new_lines, vec!["fn a() {", "    new();", "}"]);
        }
        _ => panic!("update"),
    }
    match &ops[1] {
        Op::Add { path, lines } => {
            assert_eq!(path, "src/b.rs");
            assert_eq!(lines, &["hello".to_string()]);
        }
        _ => panic!("add"),
    }
    match &ops[2] {
        Op::Delete { path } => assert_eq!(path, "src/c.rs"),
        _ => panic!("delete"),
    }
}

#[test]
fn parses_hunk_without_at_header() {
    let document = "\
*** Begin Patch
*** Update File: note.txt
 hello
-world
+there
*** End Patch
";
    let ops = parse(document).unwrap_or_else(|error| panic!("parse: {error:?}"));
    match &ops[0] {
        Op::Update { hunks, .. } => {
            assert_eq!(hunks[0].change_context, None);
            assert_eq!(hunks[0].old_lines, vec!["hello", "world"]);
            assert_eq!(hunks[0].new_lines, vec!["hello", "there"]);
        }
        _ => panic!("update"),
    }
}

#[test]
fn strips_unified_diff_at_range() {
    let document = "\
*** Begin Patch
*** Update File: note.txt
@@ -1,2 +1,2 @@
 hello
-world
+there
*** End Patch
";
    let ops = parse(document).unwrap_or_else(|error| panic!("parse: {error:?}"));
    match &ops[0] {
        Op::Update { hunks, .. } => {
            assert_eq!(hunks[0].change_context, None);
            assert_eq!(hunks[0].old_lines, vec!["hello", "world"]);
        }
        _ => panic!("update"),
    }
}

#[test]
fn at_header_seeks_then_replaces() {
    let hunk = Hunk {
        change_context: Some("class Foo".to_string()),
        old_lines: vec!["    a".to_string()],
        new_lines: vec!["    z".to_string()],
        is_end_of_file: false,
    };
    let out = apply_hunks("class Foo\n    a\n    b\n", &[hunk], "x.php")
        .unwrap_or_else(|error| panic!("apply: {error:?}"));
    assert_eq!(out, "class Foo\n    z\n    b\n");
}

#[test]
fn applies_exact_and_trailing_whitespace() {
    let hunk = Hunk {
        change_context: None,
        old_lines: vec!["alpha".to_string(), "beta".to_string()],
        new_lines: vec!["alpha".to_string(), "gamma".to_string()],
        is_end_of_file: false,
    };
    let exact = apply_hunks("alpha\nbeta\n", &[hunk], "note.txt")
        .unwrap_or_else(|error| panic!("exact: {error:?}"));
    assert_eq!(exact, "alpha\ngamma\n");

    let soft = Hunk {
        change_context: None,
        old_lines: vec!["alpha".to_string(), "beta".to_string()],
        new_lines: vec!["alpha".to_string(), "gamma".to_string()],
        is_end_of_file: false,
    };
    let trimmed = apply_hunks("alpha  \nbeta\t\n", &[soft], "note.txt")
        .unwrap_or_else(|error| panic!("trim: {error:?}"));
    assert_eq!(trimmed, "alpha\ngamma\n");
}

#[test]
fn replaces_first_match_when_repeated() {
    let hunk = Hunk {
        change_context: None,
        old_lines: vec!["a".to_string()],
        new_lines: vec!["b".to_string()],
        is_end_of_file: false,
    };
    let out = apply_hunks("a\nx\na\n", &[hunk], "note.txt")
        .unwrap_or_else(|error| panic!("first: {error:?}"));
    assert_eq!(out, "b\nx\na\n");
}

#[test]
fn trims_document_and_fences() {
    let document = "\
```text
*** Begin Patch
*** Update File: a.php
@@
-a
+b
*** End Patch
```
";
    let paths = header_paths(document).unwrap_or_else(|error| panic!("paths: {error:?}"));
    assert_eq!(paths, vec!["a.php".to_string()]);
}

#[test]
fn header_paths_list_files() {
    let paths =
        header_paths("*** Begin Patch\n*** Update File: a.php\n@@\n-a\n+b\n*** End Patch\n")
            .unwrap_or_else(|error| panic!("paths: {error:?}"));
    assert_eq!(paths, vec!["a.php".to_string()]);
}

#[test]
fn mismatch_error_includes_expected_preview() {
    let hunk = Hunk {
        change_context: None,
        old_lines: vec!["missing".to_string()],
        new_lines: vec!["x".to_string()],
        is_end_of_file: false,
    };
    let error =
        apply_hunks("a\n", &[hunk], "note.txt").map_or_else(|error| error, |_| panic!("miss"));
    assert!(
        error.contains("did not match; expected 'missing'"),
        "{error}"
    );
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("root: {error:?}"));
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn plan_rejects_a_duplicate_target() {
    let root = TempDir::new("harn-patch-dup");
    std::fs::write(root.0.join("note.txt"), "a\n")
        .unwrap_or_else(|error| panic!("fixture: {error:?}"));
    let document = "\
*** Begin Patch
*** Update File: note.txt
@@
-a
+b
*** Update File: ./note.txt
@@
-a
+c
*** End Patch
";
    let error = apply(
        &root.0,
        &serde_json::json!({ "patch": document }),
        harn_sandbox::SandboxType::Off,
    )
    .await
    .map_or_else(|error| error, |_| panic!("duplicate"));
    assert_eq!(error, "duplicate path");
    assert_eq!(
        std::fs::read_to_string(root.0.join("note.txt"))
            .unwrap_or_else(|error| panic!("read: {error:?}")),
        "a\n"
    );
}

#[tokio::test]
async fn apply_add_creates_missing_parent_directories() {
    let root = TempDir::new("harn-patch-add");
    let document = "\
*** Begin Patch
*** Add File: nested/dir/note.txt
+hello
*** End Patch
";
    let value = apply(
        &root.0,
        &serde_json::json!({ "patch": document }),
        harn_sandbox::SandboxType::Off,
    )
    .await
    .unwrap_or_else(|error| panic!("apply: {error:?}"));
    assert_eq!(value.get("ok").and_then(|ok| ok.as_bool()), Some(true));
    assert_eq!(
        std::fs::read_to_string(root.0.join("nested/dir/note.txt"))
            .unwrap_or_else(|error| panic!("read: {error:?}")),
        "hello\n"
    );
}

#[test]
fn write_host_rejects_a_parent_outside_the_workspace() {
    let root = TempDir::new("harn-patch-parent");
    let outside = TempDir::new("harn-patch-outside");
    let nested = root.0.join("nested/dir/note.txt");
    write_host(&root.0, &nested, "hello\n", true)
        .unwrap_or_else(|error| panic!("create: {error:?}"));
    assert_eq!(
        std::fs::read_to_string(&nested).unwrap_or_else(|error| panic!("read: {error:?}")),
        "hello\n"
    );

    let secret = outside.0.join("nested/secret.txt");
    let outside_error = write_host(&root.0, &secret, "nope\n", true)
        .map_or_else(|error| error, |_| panic!("outside"));
    assert_eq!(outside_error, "path rejected");
    assert!(!outside.0.join("nested").exists());

    let name = outside
        .0
        .file_name()
        .unwrap_or_else(|| panic!("name"))
        .to_os_string();
    let sneaky = root.0.join("..").join(name).join("made").join("file.txt");
    let escape_error = write_host(&root.0, &sneaky, "nope\n", true)
        .map_or_else(|error| error, |_| panic!("escape"));
    assert_eq!(escape_error, "path rejected");
    assert!(!outside.0.join("made").exists());
    assert!(!sneaky.exists());
}
