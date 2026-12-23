//! Read-only Git mounts for a Harn task worktree.
//!
//! Harn creates a task worktree at `<repo-parent>/.harn-wt-<repo-slug>-<task>`.
//! Its Git data lives in `<repo>/.git`, outside the writable root, so
//! `git status` fails in the sandbox without these mounts.
//!
//! The mounts come from the canonical working directory only. The command can
//! rewrite the `.git` file inside the worktree, so that file never selects a
//! mount. `config` and `hooks` stay hidden. Every mount is read-only, so the
//! command cannot move a branch or write an object in the host repo.

use std::path::{Path, PathBuf};

/// Read-only roots that let Git read `cwd` as a worktree.
///
/// Empty unless `cwd` is `<repo-parent>/.harn-wt-<repo-slug>-<task>` and every
/// mounted path is a real file or directory under `<repo>/.git`. A symlink
/// anywhere in a mounted path mounts nothing. `cwd` must be canonical.
pub(crate) fn git_mounts(cwd: &Path) -> Vec<PathBuf> {
    let Some(cwd_name) = cwd.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let Some(rest) = cwd_name.strip_prefix(".harn-wt-") else {
        return Vec::new();
    };
    let Some(parent) = cwd.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let repo = entry.path();
        if !real_dir(&repo) {
            continue;
        }
        let Ok(canon_repo) = repo.canonicalize() else {
            continue;
        };
        let slug = repo_slug(&canon_repo);
        let Some(task) = rest.strip_prefix(&format!("{slug}-")) else {
            continue;
        };
        if !safe_task(task) {
            continue;
        }
        let git = canon_repo.join(".git");
        if !real_dir(&git) || !real_dir(&git.join("worktrees")) {
            continue;
        }
        let Some(admin_dir) = worktree_admin_dir(&git, cwd, cwd_name) else {
            continue;
        };
        let wanted = [
            (git.join("objects"), true),
            (git.join("refs"), true),
            (git.join("HEAD"), true),
            (git.join("packed-refs"), false),
            (admin_dir, true),
        ];
        let mut mounts = Vec::with_capacity(wanted.len());
        for (path, required) in wanted {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if !meta.file_type().is_symlink() => mounts.push(path),
                Err(_) if !required => {}
                _ => return Vec::new(),
            }
        }
        return mounts;
    }
    Vec::new()
}

fn repo_slug(canonical_repo: &Path) -> String {
    let raw_name = canonical_repo
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo");
    let sanitized: String = raw_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(|ch| ch == '_' || ch == '-');
    let stem: String = if trimmed.is_empty() {
        "repo".to_string()
    } else {
        trimmed.chars().take(24).collect()
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical_repo.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{stem}-{:08x}", (hash as u32))
}

fn safe_task(task: &str) -> bool {
    !task.is_empty()
        && task
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn worktree_admin_dir(git: &Path, cwd: &Path, cwd_name: &str) -> Option<PathBuf> {
    let worktrees_dir = git.join("worktrees");
    let dash_name = cwd_name
        .strip_prefix('.')
        .map(|rest| format!("-{rest}"))
        .unwrap_or_else(|| cwd_name.to_string());
    let candidate = worktrees_dir.join(&dash_name);
    if std::fs::symlink_metadata(&candidate).is_ok() {
        return Some(candidate);
    }
    let expected_gitdir = cwd.join(".git");
    let entries = std::fs::read_dir(&worktrees_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let gitdir = path.join("gitdir");
        let Ok(gitdir_meta) = std::fs::symlink_metadata(&gitdir) else {
            continue;
        };
        if gitdir_meta.file_type().is_symlink() {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&gitdir)
            && Path::new(raw.trim()) == expected_gitdir
        {
            return Some(path);
        }
    }
    None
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

    /// A repo with one commit and a sibling task worktree.
    fn repo_with_worktree() -> (TempDir, PathBuf, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox")
            .join(format!("harn-worktree-test-{}-{n}", std::process::id()));
        let root = sandbox.join("repo");
        must(std::fs::create_dir_all(&root), "repo dir");
        let sandbox = must(sandbox.canonicalize(), "canonical sandbox");
        let root = must(root.canonicalize(), "canonical repo");
        let dir = TempDir(sandbox.clone());
        git(&root, &["init", "-q", "-b", "dev"]);
        git(
            &root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let worktree = sandbox.join(format!(".harn-wt-{}-t1", super::repo_slug(&root)));
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "harn/t1",
                &worktree.display().to_string(),
            ],
        );
        (dir, root, worktree)
    }

    #[test]
    fn a_task_worktree_mounts_git_data_without_config_or_hooks() {
        let (_dir, repo, worktree) = repo_with_worktree();
        let git = repo.join(".git");
        let mounts = git_mounts(&worktree);
        assert!(mounts.contains(&git.join("objects")));
        assert!(mounts.contains(&git.join("refs")));
        assert!(mounts.contains(&git.join("HEAD")));
        let wt_name = worktree
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        assert!(!wt_name.is_empty());
        let admin_name = format!("-{}", wt_name.trim_start_matches('.'));
        assert!(mounts.contains(&git.join("worktrees").join(admin_name)));
        assert!(mounts.iter().all(|path| path.starts_with(&git)));
        assert!(
            !mounts
                .iter()
                .any(|path| path.ends_with("config") || path.ends_with("hooks") || path == &git)
        );
    }

    #[test]
    fn a_rewritten_dot_git_file_does_not_move_the_mounts() {
        let (_dir, _repo, worktree) = repo_with_worktree();
        let before = git_mounts(&worktree);
        must(
            std::fs::write(worktree.join(".git"), "gitdir: /etc\n"),
            "rewrite .git",
        );
        assert_eq!(git_mounts(&worktree), before);
    }

    #[test]
    fn a_symlinked_task_gitdir_mounts_nothing() {
        let (_dir, repo, worktree) = repo_with_worktree();
        let wt_name = worktree
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        assert!(!wt_name.is_empty());
        let admin_name = format!("-{}", wt_name.trim_start_matches('.'));
        let task = repo.join(".git/worktrees").join(admin_name);
        must(std::fs::remove_dir_all(&task), "remove task gitdir");
        must(std::os::unix::fs::symlink("/etc", &task), "symlink");
        assert!(git_mounts(&worktree).is_empty());
    }

    #[test]
    fn a_path_outside_a_task_worktree_mounts_nothing() {
        let (dir, repo, _worktree) = repo_with_worktree();
        assert!(git_mounts(&repo).is_empty());
        assert!(git_mounts(&dir.0).is_empty());
    }

    #[tokio::test]
    async fn the_repo_shell_cannot_plant_a_hook_or_change_git_config() {
        if !sandy::CommandSandbox::is_available(&sandy::WorkspaceBubblewrapSandbox) {
            return;
        }
        let (_dir, repo, _worktree) = repo_with_worktree();
        let config = must(std::fs::read_to_string(repo.join(".git/config")), "config");
        let bins = crate::HostBins::none();
        let hook = must(
            crate::shell(&repo, "printf x > .git/hooks/post-merge", &bins).await,
            "hook",
        );
        assert_ne!(hook.exit_code, 0);
        let edit = must(
            crate::shell(&repo, "printf x >> .git/config", &bins).await,
            "config edit",
        );
        assert_ne!(edit.exit_code, 0);
        assert!(!repo.join(".git/hooks/post-merge").exists());
        assert_eq!(
            must(std::fs::read_to_string(repo.join(".git/config")), "config"),
            config
        );
        let status = must(
            crate::shell(&repo, "git status --short", &bins).await,
            "status",
        );
        assert_eq!(status.exit_code, 0, "{}", status.stderr);
    }

    #[tokio::test]
    async fn git_reads_a_task_worktree_and_cannot_write_the_repo() {
        if !sandy::CommandSandbox::is_available(&sandy::WorkspaceBubblewrapSandbox) {
            return;
        }
        let (_dir, _repo, worktree) = repo_with_worktree();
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
