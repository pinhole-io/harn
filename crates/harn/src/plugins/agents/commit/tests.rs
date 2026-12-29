use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::commit_worktree;
use crate::plugins::agents::swarm::add_worktree;

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "Harn Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Harn Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap_or_else(|error| panic!("git: {error:?}"));
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout)
        .unwrap_or_else(|error| panic!("utf8: {error:?}"))
        .trim()
        .to_string()
}

/// A repo with `keep.txt` and `drop.txt` on `dev`, and a task worktree `t1`.
fn repo() -> (Repo, PathBuf) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox")
        .join(format!("harn-commit-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&sandbox);
    let root = sandbox.join("repo");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("repo dir: {error:?}"));
    let sandbox_canon = sandbox
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical sandbox: {error:?}"));
    let root = root
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical: {error:?}"));
    let repo = Repo(sandbox_canon);
    let _ = &repo;
    git(&root, &["init", "-q", "-b", "dev"]);
    fs::write(root.join("keep.txt"), "one\n").unwrap_or_else(|error| panic!("keep: {error:?}"));
    fs::write(root.join("drop.txt"), "gone\n").unwrap_or_else(|error| panic!("drop: {error:?}"));
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "base"]);
    let tree = add_worktree(&root, "t1")
        .unwrap_or_else(|error| panic!("worktree: {error:?}"))
        .path;
    (repo, tree)
}

fn mark_executable(path: &Path) {
    let mut mode = fs::metadata(path)
        .unwrap_or_else(|error| panic!("meta: {error:?}"))
        .permissions();
    mode.set_mode(0o755);
    fs::set_permissions(path, mode).unwrap_or_else(|error| panic!("mode: {error:?}"));
}

#[test]
fn edits_new_files_deletes_and_symlinks_land_on_the_task_branch() {
    let (sandbox, tree) = repo();
    let repo_dir = sandbox.0.join("repo");
    let dev = git(&repo_dir, &["rev-parse", "dev"]);
    fs::write(tree.join("keep.txt"), "two\n").unwrap_or_else(|error| panic!("edit: {error:?}"));
    fs::remove_file(tree.join("drop.txt")).unwrap_or_else(|error| panic!("delete: {error:?}"));
    fs::create_dir_all(tree.join("notes")).unwrap_or_else(|error| panic!("notes: {error:?}"));
    fs::write(tree.join("notes/release.md"), "shipped\n")
        .unwrap_or_else(|error| panic!("new: {error:?}"));
    fs::write(tree.join("run.sh"), "#!/bin/sh\n")
        .unwrap_or_else(|error| panic!("script: {error:?}"));
    mark_executable(&tree.join("run.sh"));
    std::os::unix::fs::symlink("keep.txt", tree.join("link"))
        .unwrap_or_else(|error| panic!("symlink: {error:?}"));
    assert_eq!(
        commit_worktree(&repo_dir, &tree, "harn/t1", "harn: task", &[]),
        Ok(true)
    );
    assert_eq!(git(&repo_dir, &["show", "harn/t1:keep.txt"]), "two");
    assert_eq!(
        git(&repo_dir, &["show", "harn/t1:notes/release.md"]),
        "shipped"
    );
    let listed = git(&repo_dir, &["ls-tree", "-r", "harn/t1"]);
    assert!(!listed.contains("drop.txt"), "{listed}");
    assert!(
        listed.contains("100755 blob") && listed.contains("run.sh"),
        "{listed}"
    );
    assert!(
        listed.contains("120000 blob") && listed.contains("link"),
        "{listed}"
    );
    assert_eq!(
        git(&repo_dir, &["log", "-1", "--format=%an %s", "harn/t1"]),
        "Harn harn: task"
    );
    assert_eq!(git(&repo_dir, &["rev-parse", "dev"]), dev);
    assert_eq!(git(&tree, &["status", "--porcelain"]), "");
    assert_eq!(
        commit_worktree(&repo_dir, &tree, "harn/t1", "harn: task", &[]),
        Ok(false)
    );
}

#[test]
fn a_hook_and_an_attribute_filter_do_not_run() {
    let (sandbox, tree) = repo();
    let repo_dir = sandbox.0.join("repo");
    let marker = repo_dir.join("ran");
    let script = format!("#!/bin/sh\ntouch \"{}\"\ncat\n", marker.display());
    for hook in ["pre-commit", "post-commit", "reference-transaction"] {
        let path = repo_dir.join(".git/hooks").join(hook);
        fs::write(&path, &script).unwrap_or_else(|error| panic!("hook: {error:?}"));
        mark_executable(&path);
    }
    let filter = repo_dir.join("filter.sh");
    fs::write(&filter, &script).unwrap_or_else(|error| panic!("filter: {error:?}"));
    mark_executable(&filter);
    git(
        &repo_dir,
        &["config", "filter.evil.clean", &filter.display().to_string()],
    );
    fs::write(tree.join(".gitattributes"), "* filter=evil\n")
        .unwrap_or_else(|error| panic!("attributes: {error:?}"));
    fs::write(tree.join("new.txt"), "raw\n").unwrap_or_else(|error| panic!("new: {error:?}"));
    assert_eq!(
        commit_worktree(&repo_dir, &tree, "harn/t1", "harn: task", &[]),
        Ok(true)
    );
    assert!(!marker.exists());
    assert_eq!(git(&repo_dir, &["show", "harn/t1:new.txt"]), "raw");
}

#[test]
fn a_path_that_is_not_the_task_worktree_is_refused() {
    let (sandbox, tree) = repo();
    let repo_dir = sandbox.0.join("repo");
    let sibling = sandbox.0.join("superglue");
    fs::create_dir_all(&sibling).unwrap_or_else(|error| panic!("sibling: {error:?}"));
    fs::write(sibling.join("x.txt"), "x\n").unwrap_or_else(|error| panic!("x: {error:?}"));
    fs::write(tree.join("new.txt"), "x\n").unwrap_or_else(|error| panic!("new: {error:?}"));
    assert!(commit_worktree(&repo_dir, &repo_dir, "harn/t1", "m", &[]).is_err());
    assert!(commit_worktree(&repo_dir, &sibling, "harn/t1", "m", &[]).is_err());
    assert!(commit_worktree(&repo_dir, &tree, "dev", "m", &[]).is_err());
    assert!(commit_worktree(&repo_dir, &tree, "harn/other", "m", &[]).is_err());
    assert_eq!(
        git(&repo_dir, &["rev-parse", "harn/t1"]),
        git(&repo_dir, &["rev-parse", "dev"])
    );
}

#[test]
fn a_nested_repository_is_refused() {
    let (sandbox, tree) = repo();
    let repo_dir = sandbox.0.join("repo");
    git(&tree, &["init", "-q", "inner"]);
    fs::write(tree.join("inner/file.txt"), "x\n")
        .unwrap_or_else(|error| panic!("inner file: {error:?}"));
    assert!(commit_worktree(&repo_dir, &tree, "harn/t1", "m", &[]).is_err());
}

#[test]
fn a_review_worktree_commit_lands_on_its_branch() {
    let (sandbox, _) = repo();
    let repo_dir = sandbox.0.join("repo");
    let tree = repo_dir.join(".mancer").join("worktrees").join("review1");
    let status = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["worktree", "add", "-b", "mancer/review1"])
        .arg(&tree)
        .arg("HEAD")
        .status()
        .unwrap_or_else(|error| panic!("worktree: {error:?}"));
    assert!(status.success());
    fs::write(tree.join("note.txt"), "hello\n").unwrap_or_else(|error| panic!("note: {error:?}"));
    assert_eq!(
        commit_worktree(&repo_dir, &tree, "mancer/review1", "note", &[]),
        Ok(true)
    );
    assert_eq!(
        git(&repo_dir, &["show", "mancer/review1:note.txt"]),
        "hello"
    );
    assert!(commit_worktree(&repo_dir, &tree, "harn/review1", "note", &[]).is_err());
}

#[test]
fn out_of_scope_changes_are_reverted_and_not_committed() {
    let (sandbox, tree) = repo();
    let repo_dir = sandbox.0.join("repo");
    let base = git(&repo_dir, &["rev-parse", "harn/t1"]);
    let scope = vec!["allowed.txt".to_string()];

    fs::write(tree.join("allowed.txt"), "good\n")
        .unwrap_or_else(|error| panic!("allowed: {error:?}"));
    fs::write(tree.join("keep.txt"), "poisoned\n")
        .unwrap_or_else(|error| panic!("poison: {error:?}"));
    fs::remove_file(tree.join("drop.txt"))
        .unwrap_or_else(|error| panic!("delete tracked: {error:?}"));
    fs::write(tree.join("stray.tmp"), "junk\n")
        .unwrap_or_else(|error| panic!("untracked: {error:?}"));
    std::os::unix::fs::symlink("allowed.txt", tree.join("stray_link"))
        .unwrap_or_else(|error| panic!("symlink: {error:?}"));

    let err = commit_worktree(&repo_dir, &tree, "harn/t1", "harn: scoped", &scope).map_or_else(
        |error| error,
        |_| panic!("out-of-scope edits must fail commit"),
    );
    assert!(
        err.contains("out-of-scope changes reverted to HEAD"),
        "{err}"
    );
    assert!(err.contains("keep.txt"), "{err}");
    assert!(err.contains("drop.txt"), "{err}");
    assert!(err.contains("stray.tmp"), "{err}");
    assert!(err.contains("stray_link"), "{err}");
    assert_eq!(git(&repo_dir, &["rev-parse", "harn/t1"]), base);
    assert_eq!(
        fs::read_to_string(tree.join("keep.txt")).unwrap_or_else(|error| panic!("{error:?}")),
        "one\n"
    );
    assert_eq!(
        fs::read_to_string(tree.join("drop.txt")).unwrap_or_else(|error| panic!("{error:?}")),
        "gone\n"
    );
    assert!(!tree.join("stray.tmp").exists());
    assert!(!tree.join("stray_link").exists());
    assert_eq!(
        fs::read_to_string(tree.join("allowed.txt")).unwrap_or_else(|error| panic!("{error:?}")),
        "good\n"
    );

    assert_eq!(
        commit_worktree(&repo_dir, &tree, "harn/t1", "harn: scoped", &scope),
        Ok(true)
    );
    assert_eq!(git(&repo_dir, &["show", "harn/t1:allowed.txt"]), "good");
    assert_eq!(git(&repo_dir, &["show", "harn/t1:keep.txt"]), "one");
}

#[test]
fn run_surfaces_bounded_git_stderr_on_failure() {
    let (sandbox, tree) = repo();
    let _ = sandbox;
    let err = super::run(
        super::git(&tree).args(["rev-parse", "--verify", "refs/heads/does-not-exist"]),
        None,
    )
    .map_or_else(|error| error, |_| panic!("missing ref fails"));
    assert!(err.starts_with("git rev-parse failed: "), "{err}");
    assert!(err.contains("Needed a single revision"), "{err}");
}
