use super::*;

#[test]
fn worktree_merge_stays_off_the_protected_branches() {
    let sandbox = std::env::temp_dir().join(format!("harn-wt-{}", unix_now()));
    let root = sandbox.join("repo");
    let _ = fs::remove_dir_all(&sandbox);
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-b", "dev"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.email=test@example.com",
        "-c",
        "user.name=test",
        "commit",
        "--allow-empty",
        "-m",
        "base",
    ]);
    for hook in ["post-checkout", "post-merge"] {
        let path = root.join(".git/hooks").join(hook);
        fs::write(
            &path,
            format!("#!/bin/sh\ntouch \"{}/ran-{hook}\"\n", root.display()),
        )
        .unwrap_or_else(|error| panic!("hook: {error:?}"));
        let mut mode = fs::metadata(&path)
            .unwrap_or_else(|error| panic!("hook meta: {error:?}"))
            .permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
        fs::set_permissions(&path, mode).unwrap_or_else(|error| panic!("hook mode: {error:?}"));
    }
    let tree = add_worktree(&root, "task1").unwrap_or_else(|error| panic!("worktree: {error:?}"));
    assert_eq!(
        tree.path.parent(),
        Some(
            sandbox
                .canonicalize()
                .unwrap_or_else(|error| panic!("sandbox: {error:?}"))
                .as_path()
        )
    );
    assert!(!root.join(".harn").exists());
    fs::write(tree.path.join("note.txt"), "hello")
        .unwrap_or_else(|error| panic!("write: {error:?}"));
    let commit = Command::new("git")
        .arg("-C")
        .arg(&tree.path)
        .args([
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "add",
            "note.txt",
        ])
        .status()
        .unwrap_or_else(|error| panic!("add: {error:?}"));
    assert!(commit.success());
    let commit = Command::new("git")
        .arg("-C")
        .arg(&tree.path)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-m",
            "note",
        ])
        .status()
        .unwrap_or_else(|error| panic!("commit: {error:?}"));
    assert!(commit.success());
    merge_branch(&root, &tree.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).unwrap_or_else(|error| panic!("note: {error:?}")),
        "hello"
    );
    assert!(!root.join("ran-post-checkout").exists());
    assert!(!root.join("ran-post-merge").exists());
    let switched = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["checkout", "-b", "main"])
        .status()
        .unwrap_or_else(|error| panic!("branch: {error:?}"));
    assert!(switched.success());
    let refused = merge_branch(&root, &tree.branch);
    assert!(refused.is_err(), "{refused:?}");
    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn worktree_add_refuses_a_directory_inside_another_repo() {
    let root = std::env::temp_dir().join(format!("harn-wt-inner-{}", unix_now()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-b", "dev"]);
    let inner = root.join("scratch");
    fs::create_dir_all(&inner).unwrap_or_else(|error| panic!("inner: {error:?}"));
    let added = add_worktree(&inner, "task1");
    assert!(matches!(added, Err(ref message) if message.contains("not a git root")));
    assert!(!inner.join(".harn").exists());
    let has_wt = fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("read root: {error:?}"))
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().starts_with(".harn-wt-"));
    assert!(!has_wt);
    let listed = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap_or_else(|error| panic!("list: {error:?}"));
    let text = String::from_utf8_lossy(&listed.stdout);
    assert!(!text.contains("task1"), "{text}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn worktree_add_reports_a_repository_with_no_commits() {
    let root = std::env::temp_dir().join(format!("harn-wt-unborn-{}", unix_now()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let status = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["init", "-b", "dev"])
        .status()
        .unwrap_or_else(|error| panic!("git: {error:?}"));
    assert!(status.success());
    let added = add_worktree(&root, "task1");
    assert_eq!(added.err().as_deref(), Some("repository has no commits"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sibling_worktree_resolves_relative_sibling_and_rejects_traversal() {
    let sandbox = std::env::temp_dir().join(format!("harn-wt-sibling-{}", unix_now()));
    let repo = sandbox.join("jig");
    let sibling = sandbox.join("superglue");
    let _ = fs::remove_dir_all(&sandbox);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::create_dir_all(&sibling).unwrap_or_else(|error| panic!("sibling: {error:?}"));
    fs::write(
        sibling.join("Cargo.toml"),
        "[package]\nname = \"superglue\"\n",
    )
    .unwrap_or_else(|error| panic!("sibling cargo: {error:?}"));
    let status = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["init", "-q", "-b", "dev"])
        .status()
        .unwrap_or_else(|error| panic!("init: {error:?}"));
    assert!(status.success());
    let status = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ])
        .status()
        .unwrap_or_else(|error| panic!("commit: {error:?}"));
    assert!(status.success());

    let tree = add_worktree(&repo, "t1").unwrap_or_else(|error| panic!("worktree: {error:?}"));
    let via_relative = tree.path.join("../superglue/Cargo.toml").canonicalize();
    assert_eq!(
        via_relative.unwrap_or_else(|error| panic!("relative sibling: {error:?}")),
        sibling
            .join("Cargo.toml")
            .canonicalize()
            .unwrap_or_else(|error| panic!("canon: {error:?}"))
    );
    assert!(!repo.join(".harn").exists());
    assert!(!read_base(&repo, "t1").is_empty());
    assert!(add_worktree(&repo, "../superglue").is_err());
    assert!(worktree_path(&repo, "../superglue").is_err());
    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn a_review_scope_uses_the_existing_worktree() {
    let root = std::env::temp_dir().join(format!(
        "harn-review-place-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("root: {error:?}"));
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Harn Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Harn Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success());
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "base",
    ]);
    let tree = root.join(".mancer").join("worktrees").join("review1");
    let status = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["worktree", "add", "-b", "mancer/review1"])
        .arg(&tree)
        .arg("HEAD")
        .status()
        .unwrap_or_else(|error| panic!("worktree: {error:?}"));
    assert!(status.success());
    let scope = vec![".mancer/worktrees/review1/note.txt".to_string()];
    let placed = child_place(
        &root,
        Role::Implementer,
        &scope,
        &WorktreeMode::Isolated,
        "",
        "",
        "task1",
    );
    assert_eq!(placed.branch, "mancer/review1");
    assert!(!placed.needs_worktree);
    assert_eq!(
        PathBuf::from(&placed.worktree)
            .canonicalize()
            .unwrap_or_else(|error| panic!("tree: {error:?}")),
        tree.canonicalize()
            .unwrap_or_else(|error| panic!("review: {error:?}"))
    );
    let shared = child_place(
        &root,
        Role::Implementer,
        &["src/lib.rs".to_string()],
        &WorktreeMode::Shared,
        "",
        "",
        "task2",
    );
    assert!(!shared.needs_worktree);
    assert!(shared.worktree.is_empty());
    assert!(shared.branch.is_empty());
    assert!(shared.worktree_key.is_none());

    let isolated = child_place(
        &root,
        Role::Implementer,
        &["src/lib.rs".to_string()],
        &WorktreeMode::Isolated,
        "",
        "",
        "task3",
    );
    assert!(isolated.needs_worktree);
    assert_eq!(isolated.worktree_key.as_deref(), Some("task3"));

    let named = child_place(
        &root,
        Role::Implementer,
        &["src/lib.rs".to_string()],
        &WorktreeMode::Named("auth".to_string()),
        "",
        "",
        "task4",
    );
    assert!(named.needs_worktree);
    assert_eq!(named.worktree_key.as_deref(), Some("auth"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn branch_diff_context_shows_the_merged_change_on_a_later_worktree() {
    let sandbox = std::env::temp_dir().join(format!("harn-diff-merged-{}", unix_now()));
    let repo = sandbox.join("repo");
    let _ = fs::remove_dir_all(&sandbox);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    let git = |dir: &Path, args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    };
    git(&repo, &["init", "-q", "-b", "dev"]);
    fs::write(repo.join("lib.rs"), "pub fn one() -> i32 { 1 }\n")
        .unwrap_or_else(|error| panic!("write: {error:?}"));
    git(&repo, &["add", "lib.rs"]);
    git(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );

    let first =
        add_worktree(&repo, "t1").unwrap_or_else(|error| panic!("first worktree: {error:?}"));
    fs::write(first.path.join("lib.rs"), "pub fn one() -> i32 { 2 }\n")
        .unwrap_or_else(|error| panic!("edit: {error:?}"));
    git(&first.path, &["add", "lib.rs"]);
    git(
        &first.path,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-q",
            "-m",
            "change",
        ],
    );
    merge_branch(&repo, &first.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));

    let later =
        add_worktree(&repo, "t2").unwrap_or_else(|error| panic!("later worktree: {error:?}"));
    let rev = branch_diff_context(&repo, &later.branch, Role::Reviewer);
    assert!(rev.contains("Branch diff excerpt."), "{rev}");
    assert!(rev.contains("+pub fn one() -> i32 { 2 }"), "{rev}");

    let _ = fs::remove_dir_all(&sandbox);
}
