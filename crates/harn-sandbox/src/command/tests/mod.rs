use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

mod command_tests;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir() -> TempDir {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/harn-sandbox")
        .join(format!("harn-command-{}-{n}", std::process::id()));
    match std::fs::create_dir_all(&path) {
        Ok(()) => TempDir(path),
        Err(err) => panic!("temp dir: {err}"),
    }
}

fn refused(cwd: &Path, command: &str) {
    match check_command(cwd, command) {
        Ok(()) => panic!("allowed {command}"),
        Err(err) => assert_eq!(err.to_string(), "destructive command", "{command}"),
    }
}

fn refused_opaque(cwd: &Path, command: &str) {
    match check_command(cwd, command) {
        Ok(()) => panic!("allowed {command}"),
        Err(err) => assert_eq!(err.to_string(), "opaque command"),
    }
}

#[test]
fn refuses_an_unquoted_expansion_as_opaque() {
    let dir = temp_dir();
    refused_opaque(&dir.0, "echo $HOME");
    refused_opaque(&dir.0, "ps aux | grep `whoami`");
    refused_opaque(&dir.0, "echo $(pwd)");
}

fn allowed(cwd: &Path, command: &str) {
    match check_command(cwd, command) {
        Ok(()) => {}
        Err(err) => panic!("refused {command}: {err}"),
    }
}

#[test]
fn an_unclosed_quote_inside_a_substitution_does_not_panic() {
    let dir = temp_dir();
    let _ = check_command(&dir.0, "$('a");
    let _ = needs_destructive_ask(&dir.0, "$('a");
    let _ = single_command("$('a");
}

#[test]
fn refuses_a_wipe_of_root_or_the_workspace() {
    let dir = temp_dir();
    let cwd = &dir.0;
    refused(cwd, "rm -rf /");
    refused(cwd, "rm -rf --no-preserve-root /");
    refused(cwd, "rm -rf /*");
    refused(cwd, "rm -rf .");
    refused(cwd, "rm -rf *");
    refused(cwd, "rm -rf ..");
    refused(cwd, "/bin/rm -rf /");
    refused(cwd, "busybox rm -rf /");
    refused(cwd, "find / -delete");
    refused(cwd, "find . -delete");
    refused(cwd, "find -delete");
    refused(cwd, "cd / && rm -rf tmp");
    refused_opaque(cwd, "echo $(rm -rf /)");
    refused(cwd, "sh -c 'rm -rf /'");
    refused(cwd, "eval 'rm -rf /'");
    refused(cwd, "rm /etc/passwd");
    refused(cwd, "dd of=/dev/sda");
    refused(cwd, "mkfs.ext4 /dev/sda");
}

#[test]
fn allows_a_delete_inside_the_workspace() {
    let dir = temp_dir();
    let cwd = &dir.0;
    allowed(cwd, "echo hello");
    allowed(cwd, "echo 'rm -rf /'");
    allowed(cwd, "rm file.txt");
    allowed(cwd, "rm -rf subdir");
    allowed(cwd, "find subdir -name '*.o' -delete");
    allowed(cwd, "cargo test");
}

#[test]
fn destructive_ask_covers_wider_host_commands() {
    let dir = temp_dir();
    let cwd = &dir.0;
    assert!(!needs_destructive_ask(cwd, "docker ps"));
    assert!(!needs_destructive_ask(cwd, "docker version"));
    assert!(!needs_destructive_ask(cwd, "ls"));
    assert!(!needs_destructive_ask(cwd, "cat file.txt"));
    assert!(!needs_destructive_ask(cwd, "cd /tmp"));
    assert!(!needs_destructive_ask(cwd, "echo hi > file.txt"));
    assert!(!needs_destructive_ask(cwd, "cargo build"));
    assert!(needs_destructive_ask(cwd, "docker rm alpine"));
    assert!(needs_destructive_ask(cwd, "docker compose up -d"));
    assert!(needs_destructive_ask(cwd, "rm file.txt"));
    assert!(needs_destructive_ask(cwd, "echo hi > /tmp/out"));
    assert!(needs_destructive_ask(cwd, "sudo ls"));
    assert!(needs_destructive_ask(cwd, "git reset --hard"));
    assert!(needs_destructive_ask(cwd, "git clean -fd"));
    assert!(needs_destructive_ask(cwd, "python -c 'print(1)'"));
    assert!(needs_destructive_ask(cwd, "cp file.txt /tmp/file.txt"));
}

proptest::proptest! {
    #[test]
    fn command_checks_accept_arbitrary_text(command in "\\PC{0,80}") {
        let dir = temp_dir();
        let cwd = dir.0.as_path();
        let _ = check_command(cwd, &command);
        let _ = command_pushes(&command);
        let _ = needs_destructive_ask(cwd, &command);
    }

    #[test]
    fn a_root_or_outside_delete_is_refused_in_any_segment(
        prefix in proptest::sample::select(&["", "echo hi; ", "true && ", "false || "]),
        target in proptest::sample::select(&["/", "/etc/passwd", "..", "../outside"]),
        nested in proptest::prelude::any::<bool>(),
    ) {
        let dir = temp_dir();
        let command = if nested {
            format!("sh -c 'rm -rf {target}'")
        } else {
            format!("{prefix}rm -rf {target}")
        };
        match check_command(&dir.0, &command) {
            Ok(()) => panic!("allowed {command}"),
            Err(SandboxError::DestructiveCommand) => {}
            Err(err) => panic!("refused {command}: {err}"),
        }
    }

    #[test]
    fn quoting_the_delete_target_does_not_lift_a_refusal(
        target in proptest::sample::select(&["/", "/etc/passwd", ".."]),
    ) {
        let dir = temp_dir();
        let command = format!("rm -rf '{target}'");
        match check_command(&dir.0, &command) {
            Ok(()) => panic!("allowed {command}"),
            Err(SandboxError::DestructiveCommand) => {}
            Err(err) => panic!("refused {command}: {err}"),
        }
    }

    #[test]
    fn git_push_is_found_with_or_without_global_options(
        option in proptest::sample::select(&[
            "",
            "-C repo ",
            "-c alias.p=push ",
            "--git-dir .git ",
            "--work-tree . ",
            "--namespace n ",
        ]),
    ) {
        let push = format!("git {option}push");
        let push_args = format!("git {option}push origin main");
        let status = format!("git {option}status");
        proptest::prop_assert!(command_pushes(&push));
        proptest::prop_assert!(command_pushes(&push_args));
        proptest::prop_assert!(!command_pushes(&status));
    }
}

fn canonical(path: &Path) -> PathBuf {
    match path.canonicalize() {
        Ok(path) => path,
        Err(err) => panic!("canonical: {err}"),
    }
}

fn nest_shell(inner: &str, depth: usize) -> String {
    let mut command = inner.to_string();
    for _ in 0..depth {
        let quoted = command.replace('\'', "'\\''");
        command = format!("sh -c '{quoted}'");
    }
    command
}

#[test]
fn nested_and_opaque_git_push_follow_the_parser() {
    assert!(command_pushes("echo \"$(git push)\""));
    assert!(command_pushes("echo \"`git push`\""));
    assert!(!command_pushes("git push $(true)"));
    assert!(!command_pushes("echo \"$(git status)\""));
    assert!(!command_pushes("sh -c 'git push'"));
    assert!(command_pushes("git -C repo push"));
    assert!(command_pushes("git --git-dir .git push origin"));
}

#[test]
fn nested_wipes_stop_at_the_depth_limit() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    refused(&cwd, &nest_shell("rm -rf /", 8));
    refused(&cwd, &nest_shell("rm -rf /", 9));
    allowed(&cwd, &nest_shell("echo hello", 8));
    refused(&cwd, &nest_shell("echo hello", 9));
    assert!(!needs_destructive_ask(&cwd, &nest_shell("echo hello", 8)));
    assert!(needs_destructive_ask(&cwd, &nest_shell("echo hello", 9)));
    refused_opaque(&cwd, "echo $(rm -rf /)");
    refused(&cwd, "echo \"$(rm -rf /)\"");
    refused(&cwd, "sh -c \"rm -rf /\"");
    refused(&cwd, "bash -lc 'rm -rf /'");
    allowed(&cwd, "sh -c 'echo hello'");
    refused(&cwd, "env FOO=1 rm -rf /");
    refused(&cwd, "env -u HOME rm -rf /");
    refused(&cwd, "command rm -rf /");
    refused(&cwd, "timeout 1 rm -rf /");
    refused(&cwd, "FOO=bar rm -rf /");
    refused(&cwd, "_foo=1 rm -rf /");
    allowed(&cwd, "1FOO=bar echo hi");
}

#[test]
fn workspace_file_stays_on_a_regular_file_inside_cwd() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    let file = cwd.join("note.txt");
    std::fs::write(&file, b"ok").unwrap_or_else(|err| panic!("write: {err}"));
    std::fs::create_dir_all(cwd.join("sub")).unwrap_or_else(|err| panic!("dir: {err}"));
    match workspace_file(&cwd, "note.txt") {
        Some(path) => assert_eq!(path, file),
        None => panic!("workspace file was rejected"),
    }
    assert!(workspace_file(&cwd, "").is_none());
    assert!(workspace_file(&cwd, "-note.txt").is_none());
    assert!(workspace_file(&cwd, "note\n.txt").is_none());
    assert!(workspace_file(&cwd, "note*.txt").is_none());
    assert!(workspace_file(&cwd, ".").is_none());
    assert!(workspace_file(&cwd, "sub").is_none());
    assert!(workspace_file(&cwd, "/etc/passwd").is_none());
    let outside = std::env::temp_dir().join(format!("harn-ws-out-{}", std::process::id()));
    std::fs::write(&outside, b"no").unwrap_or_else(|err| panic!("outside: {err}"));
    std::os::unix::fs::symlink(&outside, cwd.join("link"))
        .unwrap_or_else(|err| panic!("symlink: {err}"));
    assert!(workspace_file(&cwd, "link").is_none());
    let _ = std::fs::remove_file(&outside);
}

#[test]
fn quoted_dollars_are_not_opaque() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    allowed(&cwd, "echo \"$HOME\"");
    allowed(&cwd, "echo \"hello \\\"world\\\"\"");
    refused_opaque(&cwd, "echo $HOME");
    refused_opaque(&cwd, "echo `pwd`");
    refused_opaque(&cwd, "echo (pwd)");
}

#[test]
fn destructive_ask_covers_each_host_program() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    std::fs::write(cwd.join("note.txt"), b"ok").unwrap_or_else(|err| panic!("write: {err}"));
    assert!(needs_destructive_ask(&cwd, "mkfs /dev/sda"));
    assert!(needs_destructive_ask(&cwd, "mkfs.ext4 /dev/sda"));
    assert!(needs_destructive_ask(&cwd, "reboot"));
    assert!(needs_destructive_ask(&cwd, "eval echo hi"));
    assert!(needs_destructive_ask(&cwd, "find . -delete"));
    assert!(!needs_destructive_ask(&cwd, "find . -name '*.o'"));
    assert!(needs_destructive_ask(&cwd, "find . -exec rm file"));
    assert!(!needs_destructive_ask(&cwd, "find . -exec echo file"));
    assert!(needs_destructive_ask(&cwd, "git -C repo status"));
    assert!(needs_destructive_ask(&cwd, "git -c alias.x=y status"));
    assert!(needs_destructive_ask(&cwd, "git --git-dir .git status"));
    assert!(needs_destructive_ask(&cwd, "git clean -fd"));
    assert!(needs_destructive_ask(&cwd, "git reset --hard"));
    assert!(!needs_destructive_ask(&cwd, "git reset --soft"));
    assert!(!needs_destructive_ask(&cwd, "git status"));
    assert!(!needs_destructive_ask(&cwd, "docker compose ps"));
    assert!(needs_destructive_ask(&cwd, "docker compose up"));
    assert!(needs_destructive_ask(&cwd, "docker rm alpine"));
    assert!(!needs_destructive_ask(&cwd, "tee note.txt"));
    assert!(needs_destructive_ask(&cwd, "tee /tmp/out"));
    assert!(!needs_destructive_ask(&cwd, "dd of=note.txt"));
    assert!(needs_destructive_ask(&cwd, "dd of=/tmp/out"));
    assert!(!needs_destructive_ask(&cwd, "chmod 644 note.txt"));
    assert!(needs_destructive_ask(&cwd, "chmod 644 /tmp/out"));
    assert!(!needs_destructive_ask(&cwd, "cp note.txt copy.txt"));
    assert!(needs_destructive_ask(&cwd, "cp note.txt /tmp/copy.txt"));
    assert!(needs_destructive_ask(&cwd, "echo hi > /tmp/out"));
    assert!(!needs_destructive_ask(&cwd, "echo hi > note.txt"));
    assert!(needs_destructive_ask(&cwd, "echo \"$(rm note.txt)\""));
    assert!(needs_destructive_ask(&cwd, "sh -c 'rm note.txt'"));
    assert!(!needs_destructive_ask(&cwd, "sh -c 'echo hello'"));
    assert!(needs_destructive_ask(&cwd, "sh -c"));
    refused(&cwd, "popd");
    refused(&cwd, "cd /tmp");
    allowed(&cwd, "cd sub");
    refused(&cwd, "shred /etc/passwd");
    refused(&cwd, "unlink /etc/passwd");
    refused(&cwd, "find . -exec rm file");
    refused(&cwd, "dd of=/tmp/out");
    allowed(&cwd, "dd of=note.txt");
    refused(&cwd, "rm -- /etc/passwd");
    allowed(&cwd, "rm -- note.txt");
    refused(&cwd, "rm ~/secret");
    refused(&cwd, "rm //");
    refused(&cwd, "rm /*");
    allowed(&cwd, "echo \"hello world\"");
    allowed(&cwd, "echo hello\\ world");
    assert!(command_pushes("echo \"$(git push)\""));
}

fn nest_subst(inner: &str, depth: usize) -> String {
    let mut command = inner.to_string();
    for _ in 0..depth {
        let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
        command = format!("echo \"$({escaped})\"");
    }
    command
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

fn parsed_eq(input: &str, commands: &[&[&str]], nested: &[&str]) {
    let parsed = parse(input);
    let expect_commands: Vec<Vec<String>> = commands
        .iter()
        .map(|command| command.iter().map(|word| (*word).to_string()).collect())
        .collect();
    let expect_nested: Vec<String> = nested.iter().map(|item| (*item).to_string()).collect();
    assert_eq!(parsed.commands, expect_commands, "{input}");
    assert_eq!(parsed.nested, expect_nested, "{input}");
}
