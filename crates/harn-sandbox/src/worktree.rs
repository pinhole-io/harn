//! Read-only Git mounts for a Harn task worktree.
//!
//! Harn creates a task worktree at `<repo>/.harn/worktrees/<task>`. Its Git
//! data lives in `<repo>/.git`, outside the writable root, so `git status`
//! fails in the sandbox without these mounts.
//!
//! The mounts come from the canonical working directory only. The command can
//! rewrite the `.git` file inside the worktree, so that file never selects a
//! mount. `config` and `hooks` stay hidden. Every mount is read-only, so the
//! command cannot move a branch or write an object in the host repo.

use std::path::{Path, PathBuf};

/// Read-only roots that let Git read `cwd` as a worktree.
///
/// Empty unless `cwd` is `<repo>/.harn/worktrees/<task>` and every mounted
/// path is a real file or directory under `<repo>/.git`. A symlink anywhere in
/// a mounted path mounts nothing. `cwd` must be canonical.
pub(crate) fn git_mounts(cwd: &Path) -> Vec<PathBuf> {
    let Some(task) = cwd.file_name() else {
        return Vec::new();
    };
    let Some(worktrees) = cwd
        .parent()
        .filter(|path| path.file_name() == Some("worktrees".as_ref()))
    else {
        return Vec::new();
    };
    let Some(repo) = worktrees
        .parent()
        .filter(|path| path.file_name() == Some(".harn".as_ref()))
        .and_then(Path::parent)
    else {
        return Vec::new();
    };
    let git = repo.join(".git");
    if !real_dir(&git) || !real_dir(&git.join("worktrees")) {
        return Vec::new();
    }
    let wanted = [
        (git.join("objects"), true),
        (git.join("refs"), true),
        (git.join("HEAD"), true),
        (git.join("packed-refs"), false),
        (git.join("worktrees").join(task), true),
    ];
    let mut mounts = Vec::with_capacity(wanted.len());
    for (path, required) in wanted {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_symlink() => mounts.push(path),
            Err(_) if !required => {}
            _ => return Vec::new(),
        }
    }
    mounts
}

fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::git_mounts;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn must<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("{what}: {error}"),
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = must(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .env("GIT_AUTHOR_NAME", "Harn Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Harn Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status(),
            "git",
        );
        assert!(status.success(), "git {args:?}");
    }

    /// A repo with one commit and a task worktree at `.harn/worktrees/t1`.
    fn repo_with_worktree() -> (TempDir, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox")
            .join(format!("harn-worktree-test-{}-{n}", std::process::id()));
        must(std::fs::create_dir_all(&root), "repo dir");
        let root = must(root.canonicalize(), "canonical repo");
        let dir = TempDir(root.clone());
        git(&root, &["init", "-q", "-b", "dev"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "harn/t1",
                ".harn/worktrees/t1",
            ],
        );
        let worktree = root.join(".harn/worktrees/t1");
        (dir, worktree)
    }

    #[test]
    fn a_task_worktree_mounts_git_data_without_config_or_hooks() {
        let (dir, worktree) = repo_with_worktree();
        let git = dir.0.join(".git");
        let mounts = git_mounts(&worktree);
        assert!(mounts.contains(&git.join("objects")));
        assert!(mounts.contains(&git.join("refs")));
        assert!(mounts.contains(&git.join("HEAD")));
        assert!(mounts.contains(&git.join("worktrees/t1")));
        assert!(mounts.iter().all(|path| path.starts_with(&git)));
        assert!(
            !mounts
                .iter()
                .any(|path| path.ends_with("config") || path.ends_with("hooks") || path == &git)
        );
    }

    #[test]
    fn a_rewritten_dot_git_file_does_not_move_the_mounts() {
        let (_dir, worktree) = repo_with_worktree();
        let before = git_mounts(&worktree);
        must(
            std::fs::write(worktree.join(".git"), "gitdir: /etc\n"),
            "rewrite .git",
        );
        assert_eq!(git_mounts(&worktree), before);
    }

    #[test]
    fn a_symlinked_task_gitdir_mounts_nothing() {
        let (dir, worktree) = repo_with_worktree();
        let task = dir.0.join(".git/worktrees/t1");
        must(std::fs::remove_dir_all(&task), "remove task gitdir");
        must(std::os::unix::fs::symlink("/etc", &task), "symlink");
        assert!(git_mounts(&worktree).is_empty());
    }

    #[test]
    fn a_path_outside_a_task_worktree_mounts_nothing() {
        let (dir, worktree) = repo_with_worktree();
        assert!(git_mounts(&dir.0).is_empty());
        let Some(worktrees) = worktree.parent() else {
            panic!("worktrees dir");
        };
        assert!(git_mounts(worktrees).is_empty());
    }

    #[tokio::test]
    async fn the_repo_shell_cannot_plant_a_hook_or_change_git_config() {
        if !sandy::CommandSandbox::is_available(&sandy::WorkspaceBubblewrapSandbox) {
            return;
        }
        let (dir, _worktree) = repo_with_worktree();
        let config = must(std::fs::read_to_string(dir.0.join(".git/config")), "config");
        let bins = crate::HostBins::none();
        let hook = must(
            crate::shell(&dir.0, "printf x > .git/hooks/post-merge", &bins).await,
            "hook",
        );
        assert_ne!(hook.exit_code, 0);
        let edit = must(
            crate::shell(&dir.0, "printf x >> .git/config", &bins).await,
            "config edit",
        );
        assert_ne!(edit.exit_code, 0);
        assert!(!dir.0.join(".git/hooks/post-merge").exists());
        assert_eq!(
            must(std::fs::read_to_string(dir.0.join(".git/config")), "config"),
            config
        );
        let status = must(
            crate::shell(&dir.0, "git status --short", &bins).await,
            "status",
        );
        assert_eq!(status.exit_code, 0, "{}", status.stderr);
    }

    #[tokio::test]
    async fn git_reads_a_task_worktree_and_cannot_write_the_repo() {
        if !sandy::CommandSandbox::is_available(&sandy::WorkspaceBubblewrapSandbox) {
            return;
        }
        let (_dir, worktree) = repo_with_worktree();
        must(
            std::fs::write(worktree.join("note.md"), "shipped\n"),
            "note",
        );
        let bins = crate::HostBins::none();
        let status = must(
            crate::shell(&worktree, "git status --short --branch", &bins).await,
            "git status",
        );
        assert_eq!(status.exit_code, 0, "{}", status.stderr);
        assert!(status.stdout.contains("harn/t1"));
        let add = must(
            crate::shell(&worktree, "git add note.md", &bins).await,
            "git add",
        );
        assert_ne!(add.exit_code, 0);
    }
}
