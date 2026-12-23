//! Commit an implementer's worktree on the host without running repo code.
//!
//! A worker cannot write Git data, so Harn commits for it after it finishes.
//! The worker controls every file in the worktree, including `.gitattributes`.
//! Plumbing commands run no hooks. Attributes come from the empty tree, so no
//! filter driver runs, even in `git status`. Global and system Git config are
//! not read.
//! Only `refs/heads/harn/<task>` or the matching `refs/heads/mancer/<id>` moves.

use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use super::swarm::host_git;

const MAX_FILES: usize = 2_000;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MESSAGE_CHARS: usize = 200;

/// Commit every change in `worktree` on `branch` when all changes match `scope`.
///
/// Out-of-scope tracked changes are restored from `HEAD` and out-of-scope
/// untracked files/symlinks are removed using host Git plumbing (no hooks or
/// filters). No commit is created when any out-of-scope change is present.
///
/// `worktree` must be `<repo-parent>/.harn-wt-<repo-slug>-<task>` on `harn/<task>`,
/// or `<workspace>/.mancer/worktrees/<id>` on `mancer/<id>`.
/// Returns `false` when the worktree has no change.
pub(crate) fn commit_worktree(
    workspace: &Path,
    worktree: &Path,
    branch: &str,
    message: &str,
    scope: &[String],
) -> Result<bool, String> {
    let tree = task_worktree(workspace, worktree, branch)?;
    let empty = text(
        git(&tree).args(["hash-object", "-t", "tree", "/dev/null"]),
        None,
    )?;
    let cmd = || {
        let mut command = git(&tree);
        command.arg(format!("--attr-source={empty}"));
        command
    };
    if text(cmd().args(["symbolic-ref", "HEAD"]), None)? != format!("refs/heads/{branch}") {
        return Err("worktree is not on its task branch".to_string());
    }
    let old = text(cmd().args(["rev-parse", "--verify", "HEAD"]), None)?;
    let paths = changed_paths(cmd())?;
    if paths.is_empty() {
        return Ok(false);
    }
    let out_of_scope: Vec<String> = paths
        .iter()
        .filter(|path| !super::swarm::path_in_scope(path, scope))
        .cloned()
        .collect();
    if !out_of_scope.is_empty() {
        revert_out_of_scope(&tree, &cmd, &out_of_scope)?;
        let listed = summarize_paths(&out_of_scope);
        let allowed = if scope.is_empty() {
            ".".to_string()
        } else {
            scope.join(", ")
        };
        return Err(format!(
            "out-of-scope changes reverted to HEAD: {listed} (allowed scope: {allowed})"
        ));
    }
    let mut regular: Vec<(&str, &'static str)> = Vec::new();
    let mut links: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut removed: Vec<&str> = Vec::new();
    let mut bytes = 0u64;
    for path in &paths {
        let full = checked_path(&tree, path)?;
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                removed.push(path);
                continue;
            }
            Err(_) => return Err("a changed file cannot be read".to_string()),
        };
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(&full)
                .map_err(|_| "a changed symlink cannot be read".to_string())?;
            links.push((path, target.as_os_str().as_bytes().to_vec()));
        } else if kind.is_file() {
            bytes = bytes.saturating_add(meta.len());
            let mode = if meta.permissions().mode() & 0o111 == 0 {
                "100644"
            } else {
                "100755"
            };
            regular.push((path, mode));
        } else {
            return Err("only files and symlinks can be committed".to_string());
        }
    }
    if bytes > MAX_BYTES {
        return Err("the change is too large to commit".to_string());
    }
    let mut index = Vec::new();
    if !regular.is_empty() {
        let list: Vec<u8> = regular
            .iter()
            .flat_map(|(path, _)| path.bytes().chain(*b"\n"))
            .collect();
        let ids = text(
            cmd().args(["hash-object", "-w", "--no-filters", "--stdin-paths"]),
            Some(&list),
        )?;
        let ids: Vec<&str> = ids.lines().collect();
        if ids.len() != regular.len() {
            return Err("git hash-object failed".to_string());
        }
        for ((path, mode), id) in regular.iter().zip(ids) {
            index.extend(format!("{mode} {id}\t{path}\0").into_bytes());
        }
    }
    for (path, target) in &links {
        let id = text(
            cmd().args(["hash-object", "-w", "--no-filters", "--stdin"]),
            Some(target),
        )?;
        index.extend(format!("120000 {id}\t{path}\0").into_bytes());
    }
    if !index.is_empty() {
        text(
            cmd().args(["update-index", "--add", "-z", "--index-info"]),
            Some(&index),
        )?;
    }
    if !removed.is_empty() {
        let list: Vec<u8> = removed
            .iter()
            .flat_map(|path| path.bytes().chain([0]))
            .collect();
        text(
            cmd().args(["update-index", "--force-remove", "-z", "--stdin"]),
            Some(&list),
        )?;
    }
    let new_tree = text(cmd().arg("write-tree"), None)?;
    if new_tree == text(cmd().args(["rev-parse", "HEAD^{tree}"]), None)? {
        return Ok(false);
    }
    let message: String = message.chars().take(MAX_MESSAGE_CHARS).collect();
    let commit = text(
        cmd()
            .args(["commit-tree", "--no-gpg-sign", &new_tree, "-p", &old, "-m"])
            .arg(message),
        None,
    )?;
    text(
        cmd()
            .args(["update-ref", "-m", "harn: commit worktree"])
            .arg(format!("refs/heads/{branch}"))
            .args([&commit, &old]),
        None,
    )?;
    Ok(true)
}

fn task_worktree(workspace: &Path, worktree: &Path, branch: &str) -> Result<PathBuf, String> {
    let workspace = workspace
        .canonicalize()
        .map_err(|_| "workspace is missing".to_string())?;
    let tree = worktree
        .canonicalize()
        .map_err(|_| "worktree is missing".to_string())?;
    let task = tree.file_name().and_then(OsStr::to_str);
    let review_trees = workspace.join(".mancer").join("worktrees");
    if tree.parent() == Some(review_trees.as_path())
        && let Some(task) = task
        && super::swarm::safe_task(task)
        && branch == format!("mancer/{task}")
    {
        return Ok(tree);
    }
    let (parent, prefix) = super::swarm::worktree_prefix(&workspace)?;
    let Some(name) = task else {
        return Err("worktree is not a Harn task worktree".to_string());
    };
    let Some(task) = name.strip_prefix(&prefix) else {
        return Err("worktree is not a Harn task worktree".to_string());
    };
    if tree.parent() == Some(parent.as_path())
        && super::swarm::safe_task(task)
        && branch == format!("harn/{task}")
    {
        Ok(tree)
    } else {
        Err("worktree is not a Harn task worktree".to_string())
    }
}

/// Paths that differ from `HEAD`, including untracked files.
fn changed_paths(mut git: Command) -> Result<Vec<String>, String> {
    let output = run(
        git.args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ]),
        None,
    )?;
    let mut paths = Vec::new();
    for record in output.split(|byte| *byte == 0) {
        let Some(path) = record.get(3..) else {
            continue;
        };
        let path = std::str::from_utf8(path).map_err(|_| "a changed path is not UTF-8")?;
        if paths.len() >= MAX_FILES {
            return Err("the change has too many files to commit".to_string());
        }
        paths.push(path.to_string());
    }
    Ok(paths)
}

/// Revert out-of-scope paths in `tree` back to `HEAD` using Git plumbing only.
fn revert_out_of_scope(
    tree: &Path,
    cmd: &impl Fn() -> Command,
    out_of_scope: &[String],
) -> Result<(), String> {
    let mut index_restore = Vec::new();
    let mut index_remove = Vec::new();
    for path in out_of_scope {
        let full = checked_path_for_revert(tree, path)?;
        let entry = head_entry(cmd, path)?;
        match entry {
            Some((mode, oid)) => {
                restore_blob(cmd, &full, &mode, &oid)?;
                index_restore.extend(format!("{mode} {oid}\t{path}\0").into_bytes());
            }
            None => {
                remove_untracked(&full)?;
                index_remove.extend(path.bytes().chain([0]));
            }
        }
    }
    if !index_restore.is_empty() {
        text(
            cmd().args(["update-index", "--add", "-z", "--index-info"]),
            Some(&index_restore),
        )?;
    }
    if !index_remove.is_empty() {
        text(
            cmd().args(["update-index", "--force-remove", "-z", "--stdin"]),
            Some(&index_remove),
        )?;
    }
    Ok(())
}

fn head_entry(cmd: &impl Fn() -> Command, path: &str) -> Result<Option<(String, String)>, String> {
    let output = run(
        cmd()
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(["ls-tree", "-z", "HEAD", "--", path]),
        None,
    )?;
    for record in output.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(record).map_err(|_| "git ls-tree output is not UTF-8")?;
        let Some((meta, entry_path)) = line.split_once('\t') else {
            return Err("git ls-tree output is malformed".to_string());
        };
        if entry_path != path {
            continue;
        }
        let mut fields = meta.split_whitespace();
        let Some(mode) = fields.next() else {
            return Err("git ls-tree mode is missing".to_string());
        };
        let Some(kind) = fields.next() else {
            return Err("git ls-tree kind is missing".to_string());
        };
        let Some(oid) = fields.next() else {
            return Err("git ls-tree object id is missing".to_string());
        };
        if kind != "blob" {
            return Err(format!("cannot revert out-of-scope non-file entry: {path}"));
        }
        return Ok(Some((mode.to_string(), oid.to_string())));
    }
    Ok(None)
}

fn restore_blob(
    cmd: &impl Fn() -> Command,
    full: &Path,
    mode: &str,
    oid: &str,
) -> Result<(), String> {
    let bytes = run(cmd().args(["cat-file", "blob", oid]), None)?;
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| "cannot recreate parent directory for out-of-scope file".to_string())?;
    }
    match std::fs::symlink_metadata(full) {
        Ok(meta) if meta.file_type().is_dir() => {
            std::fs::remove_dir_all(full)
                .map_err(|_| "cannot remove out-of-scope directory".to_string())?;
        }
        Ok(_) => {
            std::fs::remove_file(full)
                .map_err(|_| "cannot remove out-of-scope file".to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("cannot inspect out-of-scope file".to_string()),
    }
    if mode == "120000" {
        std::os::unix::fs::symlink(OsStr::from_bytes(&bytes), full)
            .map_err(|_| "cannot restore out-of-scope symlink".to_string())?;
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(full)
        .map_err(|_| "cannot restore out-of-scope file".to_string())?;
    file.write_all(&bytes)
        .map_err(|_| "cannot write restored out-of-scope file".to_string())?;
    let perms = if mode == "100755" { 0o755 } else { 0o644 };
    std::fs::set_permissions(full, std::fs::Permissions::from_mode(perms))
        .map_err(|_| "cannot set permissions on restored out-of-scope file".to_string())?;
    Ok(())
}

fn remove_untracked(full: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(full) {
        Ok(meta) if meta.file_type().is_file() || meta.file_type().is_symlink() => {
            std::fs::remove_file(full)
                .map_err(|_| "cannot remove untracked out-of-scope file".to_string())
        }
        Ok(_) => Err("only files and symlinks can be removed as out-of-scope".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("cannot inspect untracked out-of-scope file".to_string()),
    }
}

fn checked_path_for_revert(tree: &Path, path: &str) -> Result<PathBuf, String> {
    let relative = Path::new(path);
    let plain = relative.components().all(|part| match part {
        Component::Normal(name) => name != ".git",
        _ => false,
    });
    if path.is_empty() || path.contains('\n') || path.ends_with('/') || !plain {
        return Err("an out-of-scope path cannot be reverted".to_string());
    }
    let mut current = tree.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err("an out-of-scope path goes through a symlink".to_string());
                }
                Ok(meta) if !meta.file_type().is_dir() => {
                    return Err("an out-of-scope parent path is not a directory".to_string());
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("an out-of-scope path cannot be inspected".to_string()),
            }
        }
    }
    Ok(tree.join(relative))
}

fn summarize_paths(paths: &[String]) -> String {
    const LIMIT: usize = 10;
    if paths.len() <= LIMIT {
        return paths.join(", ");
    }
    let head = paths[..LIMIT].join(", ");
    format!("{head}, ... (+{} more)", paths.len() - LIMIT)
}

/// `tree.join(path)`, refused when `path` leaves `tree` or names Git metadata.
fn checked_path(tree: &Path, path: &str) -> Result<PathBuf, String> {
    let relative = Path::new(path);
    let plain = relative.components().all(|part| match part {
        Component::Normal(name) => name != ".git",
        _ => false,
    });
    if path.is_empty() || path.contains('\n') || path.ends_with('/') || !plain {
        return Err("a changed path cannot be committed".to_string());
    }
    let full = tree.join(relative);
    let parent = full
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or_else(|| "a changed path cannot be committed".to_string())?;
    if Some(parent.as_path()) != full.parent() {
        return Err("a changed path goes through a symlink".to_string());
    }
    Ok(full)
}

fn git(tree: &Path) -> Command {
    let mut command = host_git(tree);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Harn")
        .env("GIT_AUTHOR_EMAIL", "harn@localhost")
        .env("GIT_COMMITTER_NAME", "Harn")
        .env("GIT_COMMITTER_EMAIL", "harn@localhost")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    command
}

fn text(command: &mut Command, stdin: Option<&[u8]>) -> Result<String, String> {
    let output = run(command, stdin)?;
    String::from_utf8(output)
        .map(|text| text.trim().to_string())
        .map_err(|_| "git output is not UTF-8".to_string())
}

/// Run `command` and return stdout. Stdin is written on its own thread, so a
/// large input cannot deadlock against a full stdout pipe.
fn run(command: &mut Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let mut args = command.get_args();
    let mut name = String::new();
    while let Some(arg) = args.next() {
        if arg == "-C" || arg == "-c" {
            args.next();
            continue;
        }
        if arg.to_string_lossy().starts_with("--") {
            continue;
        }
        name = arg.to_string_lossy().into_owned();
        break;
    }
    let failed = || format!("git {name} failed");
    let mut child = command
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| failed())?;
    let writer = match (stdin, child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => {
            let bytes = bytes.to_vec();
            Some(std::thread::spawn(move || pipe.write_all(&bytes)))
        }
        _ => None,
    };
    let output = child.wait_with_output().map_err(|_| failed())?;
    if let Some(writer) = writer {
        writer.join().map_err(|_| failed())?.map_err(|_| failed())?;
    }
    if !output.status.success() {
        return Err(super::swarm::git_error_message(&failed(), &output.stderr));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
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
        fs::write(root.join("drop.txt"), "gone\n")
            .unwrap_or_else(|error| panic!("drop: {error:?}"));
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
        fs::write(tree.join("note.txt"), "hello\n")
            .unwrap_or_else(|error| panic!("note: {error:?}"));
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
            fs::read_to_string(tree.join("allowed.txt"))
                .unwrap_or_else(|error| panic!("{error:?}")),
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
}
