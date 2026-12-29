use super::*;

#[test]
fn add_worktree_with_deps_merges_multiple_branches_and_handles_conflicts() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-wt-deps-{stamp}"));
    let repo = root.join("repo");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    let repo = repo
        .canonicalize()
        .unwrap_or_else(|error| panic!("repo: {error:?}"));
    let git = |dir: &Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    };
    git(&repo, &["init", "-q", "-b", "dev"]);
    git(&repo, &["config", "user.name", "Harn Test"]);
    git(&repo, &["config", "user.email", "harn@example.com"]);
    fs::write(repo.join("base.txt"), "base\n").unwrap_or_else(|error| panic!("write: {error:?}"));
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "base"],
    );

    let a = add_worktree(&repo, "dep-a").unwrap_or_else(|error| panic!("dep-a: {error:?}"));
    fs::write(a.path.join("a.txt"), "from a\n")
        .unwrap_or_else(|error| panic!("write a: {error:?}"));
    git(&a.path, &["add", "."]);
    git(
        &a.path,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "add a"],
    );

    let b = add_worktree(&repo, "dep-b").unwrap_or_else(|error| panic!("dep-b: {error:?}"));
    fs::write(b.path.join("b.txt"), "from b\n")
        .unwrap_or_else(|error| panic!("write b: {error:?}"));
    git(&b.path, &["add", "."]);
    git(
        &b.path,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "add b"],
    );

    let c = add_worktree_with_deps(&repo, "dep-c", &[a.branch.clone(), b.branch.clone()])
        .unwrap_or_else(|error| panic!("dep-c: {error:?}"));
    assert!(c.path.join("a.txt").exists());
    assert!(c.path.join("b.txt").exists());
    assert!(!a.path.join("b.txt").exists());
    assert!(!b.path.join("a.txt").exists());

    let seeded_head = head_sha(&c.path).unwrap_or_else(|error| panic!("seeded head: {error:?}"));
    assert_eq!(read_base(&repo, "dep-c"), seeded_head);

    fs::write(c.path.join("c.txt"), "from c\n")
        .unwrap_or_else(|error| panic!("write c: {error:?}"));
    git(&c.path, &["add", "."]);
    git(
        &c.path,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "add c"],
    );
    assert_eq!(worktree_diff_base(&repo, &c.branch), seeded_head);
    let ctx = branch_diff_context(&repo, &c.branch, Role::Reviewer);
    assert!(ctx.contains("c.txt"), "{ctx}");
    assert!(!ctx.contains("a.txt"), "{ctx}");
    assert!(!ctx.contains("b.txt"), "{ctx}");

    let conf_a = add_worktree(&repo, "conf-a").unwrap_or_else(|error| panic!("conf-a: {error:?}"));
    fs::write(conf_a.path.join("base.txt"), "from conf-a\n")
        .unwrap_or_else(|error| panic!("write conf-a: {error:?}"));
    git(&conf_a.path, &["add", "."]);
    git(
        &conf_a.path,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "conf-a"],
    );

    let conf_b = add_worktree(&repo, "conf-b").unwrap_or_else(|error| panic!("conf-b: {error:?}"));
    fs::write(conf_b.path.join("base.txt"), "from conf-b\n")
        .unwrap_or_else(|error| panic!("write conf-b: {error:?}"));
    git(&conf_b.path, &["add", "."]);
    git(
        &conf_b.path,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "conf-b"],
    );

    let err = match add_worktree_with_deps(
        &repo,
        "conf-c",
        &[conf_a.branch.clone(), conf_b.branch.clone()],
    ) {
        Ok(_) => panic!("expected conflict"),
        Err(err) => err,
    };
    assert!(err.contains("conflict"), "{err}");
    assert!(!branch_exists(&repo, "harn/conf-c"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn parse_brief_parses_worktree_modes_and_rejects_unsafe_slugs() {
    let base = |wt: Option<&str>| {
        let mut val = serde_json::json!({
            "label": "Impl",
            "role": "implementer",
            "objective": "Edit file.",
        "context": "Use the known task facts.",
            "scope": ["src"],
            "output_format": "summary",
            "definition_of_done": "tests pass",
        });
        if let Some(w) = wt {
            val["worktree"] = serde_json::json!(w);
        }
        parse_brief(&val)
    };
    assert_eq!(
        base(None)
            .unwrap_or_else(|error| panic!("omitted: {error:?}"))
            .worktree,
        WorktreeMode::Shared
    );
    assert_eq!(
        base(Some(""))
            .unwrap_or_else(|error| panic!("empty: {error:?}"))
            .worktree,
        WorktreeMode::Shared
    );
    assert_eq!(
        base(Some("shared"))
            .unwrap_or_else(|error| panic!("shared: {error:?}"))
            .worktree,
        WorktreeMode::Shared
    );
    assert_eq!(
        base(Some("isolated"))
            .unwrap_or_else(|error| panic!("isolated: {error:?}"))
            .worktree,
        WorktreeMode::Isolated
    );
    assert_eq!(
        base(Some("auth-flow"))
            .unwrap_or_else(|error| panic!("named: {error:?}"))
            .worktree,
        WorktreeMode::Named("auth-flow".to_string())
    );
    assert!(base(Some("../escape")).is_err());
    assert!(base(Some("main")).is_err());
    assert!(base(Some("master")).is_err());
}
