use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir() -> TempDir {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = control_root().join(format!("harn-sandbox-test-{}-{n}", std::process::id()));
    match std::fs::create_dir_all(&path) {
        Ok(()) => TempDir(path),
        Err(err) => panic!("temp dir: {err}"),
    }
}

fn read_text(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => panic!("read: {err}"),
    }
}

#[test]
fn target_path_uses_a_canonical_parent() {
    let dir = temp_dir();
    let nested = dir.0.join("nested");
    if let Err(error) = std::fs::create_dir(&nested) {
        panic!("nested dir: {error}");
    }
    let normalized = match normalize_path(&nested.join("..").join("note.txt")) {
        Ok(path) => path,
        Err(error) => panic!("normalize: {error}"),
    };
    let parent = match dir.0.canonicalize() {
        Ok(path) => path,
        Err(error) => panic!("canonical parent: {error}"),
    };
    assert_eq!(normalized, parent.join("note.txt"));
}

#[tokio::test]
async fn write_creates_a_missing_parent() {
    if !crate::WorkspaceBubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    let file = dir.0.join("notes/release/checklist.md");
    if let Err(error) = write(&file, "one\n").await {
        panic!("write: {error}");
    }
    assert_eq!(read_text(&file), "one\n");
}

#[tokio::test]
async fn closed_gate_does_not_change_the_file() {
    let dir = temp_dir();
    let file = dir.0.join("note.txt");
    match std::fs::write(&file, "before") {
        Ok(()) => {}
        Err(err) => panic!("fixture: {err}"),
    }
    let err = match write_when(false, &file, "after", false).await {
        Ok(()) => panic!("write ran with the gate closed"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "sandbox unavailable");
    assert_eq!(read_text(&file), "before");
}

#[tokio::test]
async fn missing_bwrap_does_not_change_the_file() {
    if BubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    let file = dir.0.join("note.txt");
    match std::fs::write(&file, "before") {
        Ok(()) => {}
        Err(err) => panic!("fixture: {err}"),
    }
    let err = match write(&file, "after").await {
        Ok(()) => panic!("write ran without bwrap"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "sandbox unavailable");
    assert_eq!(read_text(&file), "before");
}

#[tokio::test]
async fn read_and_write_round_trip_when_bwrap_is_present() {
    if !BubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    let file = dir.0.join("note.txt");
    match write(&file, "after\n").await {
        Ok(()) => {}
        Err(err) => panic!("write: {err}"),
    }
    let window = match read(&file, 1, 200).await {
        Ok(window) => window,
        Err(err) => panic!("read: {err}"),
    };
    assert_eq!(window.text, "after\n");
    assert_eq!(window.start, 1);
    assert_eq!(window.lines, 1);
    assert_eq!(window.next, None);
    assert_eq!(read_text(&file), "after\n");
}

#[tokio::test]
async fn read_window_returns_a_slice_when_bwrap_is_present() {
    if !BubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    let file = dir.0.join("lines.txt");
    match write(&file, "one\ntwo\nthree\nfour\n").await {
        Ok(()) => {}
        Err(err) => panic!("write: {err}"),
    }
    let window = match read(&file, 2, 2).await {
        Ok(window) => window,
        Err(err) => panic!("read: {err}"),
    };
    assert_eq!(window.text, "two\nthree\n");
    assert_eq!(window.start, 2);
    assert_eq!(window.lines, 2);
    assert_eq!(window.next, Some(4));
}

#[tokio::test]
async fn grep_finds_matches_without_a_host_rg_binary() {
    let dir = temp_dir();
    let file = dir.0.join("note.txt");
    if let Err(err) = std::fs::write(&file, "alpha\nbeta alpha\ngamma\n") {
        panic!("fixture: {err}");
    }
    let result = match grep(&dir.0, "alpha", None).await {
        Ok(result) => result,
        Err(err) => panic!("grep: {err}"),
    };
    assert_eq!(result.matches.len(), 2);
    assert_eq!(result.matches[0].line, 1);
    assert_eq!(result.matches[0].text, "alpha");
    assert_eq!(result.matches[1].line, 2);
    assert!(!result.truncated);
}

#[tokio::test]
async fn grep_skips_a_symlink_that_leaves_the_root() {
    let dir = temp_dir();
    let outside = temp_dir();
    if let Err(err) = std::fs::write(dir.0.join("note.txt"), "needle-inside\n") {
        panic!("fixture: {err}");
    }
    if let Err(err) = std::fs::write(outside.0.join("secret.txt"), "needle-secret\n") {
        panic!("fixture: {err}");
    }
    if let Err(err) =
        std::os::unix::fs::symlink(outside.0.join("secret.txt"), dir.0.join("link.txt"))
    {
        panic!("symlink: {err}");
    }
    let result = match grep(&dir.0, "needle", None).await {
        Ok(result) => result,
        Err(err) => panic!("grep: {err}"),
    };
    assert_eq!(result.matches.len(), 1, "{result:?}");
    assert_eq!(result.matches[0].text, "needle-inside");
}

#[tokio::test]
async fn grep_glob_keeps_only_matching_files() {
    let dir = temp_dir();
    if let Err(err) = std::fs::write(dir.0.join("keep.txt"), "alpha\n") {
        panic!("fixture: {err}");
    }
    if let Err(err) = std::fs::write(dir.0.join("skip.rs"), "alpha\n") {
        panic!("fixture: {err}");
    }
    let result = match grep(&dir.0, "alpha", Some("*.txt")).await {
        Ok(result) => result,
        Err(err) => panic!("grep: {err}"),
    };
    assert_eq!(result.matches.len(), 1, "{result:?}");
    assert!(result.matches[0].path.ends_with("keep.txt"), "{result:?}");
}

#[tokio::test]
async fn grep_refuses_the_host_root() {
    let err = match grep(Path::new("/"), "alpha", None).await {
        Ok(_) => panic!("searched /"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "invalid path");
}

#[tokio::test]
async fn list_round_trip_when_bwrap_is_present() {
    if !WorkspaceBubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    if let Err(error) = std::fs::write(dir.0.join("note.txt"), "text") {
        panic!("fixture: {error}");
    }
    let listing = match list(&dir.0, 0).await {
        Ok(listing) => listing,
        Err(error) => panic!("list: {error}"),
    };
    let parent = match dir.0.canonicalize() {
        Ok(path) => path,
        Err(error) => panic!("canonical parent: {error}"),
    };
    assert!(
        listing
            .entries
            .iter()
            .any(|entry| entry.path == parent.join("note.txt") && !entry.is_dir)
    );
}

#[tokio::test]
async fn list_accepts_a_target_that_contains_the_control_directory() {
    if !WorkspaceBubblewrapSandbox.is_available() {
        return;
    }
    let target = control_root()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| panic!("control root has no parent"));
    if let Err(error) = std::fs::create_dir_all(&target) {
        panic!("target: {error}");
    }

    if let Err(error) = list(&target, 0).await {
        panic!("list: {error}");
    }
}

#[tokio::test]
async fn closed_gate_does_not_run_the_command() {
    let dir = temp_dir();
    let marker = dir.0.join("ran");
    let err = match shell_when(false, &dir.0, "touch ran", &HostBins::docker()).await {
        Ok(_) => panic!("shell ran with the gate closed"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "sandbox unavailable");
    assert!(!marker.exists());
}

#[tokio::test]
async fn missing_bwrap_does_not_run_the_command() {
    if BubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    let marker = dir.0.join("ran");
    let err = match shell(&dir.0, "touch ran", &HostBins::docker()).await {
        Ok(_) => panic!("shell ran without bwrap"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "sandbox unavailable");
    assert!(!marker.exists());
}

#[tokio::test]
async fn echo_round_trip_when_bwrap_is_present() {
    if !BubblewrapSandbox.is_available() {
        return;
    }
    let dir = temp_dir();
    let output = match shell(&dir.0, "echo hello", &HostBins::docker()).await {
        Ok(output) => output,
        Err(err) => panic!("shell: {err}"),
    };
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "hello\n");
    assert!(!output.truncated);
}

#[tokio::test]
async fn cargo_test_runs_inside_the_sandbox() {
    if !BubblewrapSandbox.is_available() {
        return;
    }
    if rustc_sysroot().is_none() {
        return;
    }
    let dir = temp_dir();
    std::fs::write(
        dir.0.join("Cargo.toml"),
        "[package]\nname = \"add\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap_or_else(|error| panic!("manifest: {error:?}"));
    std::fs::create_dir(dir.0.join("src")).unwrap_or_else(|error| panic!("src: {error:?}"));
    std::fs::write(
        dir.0.join("src/lib.rs"),
        "pub fn add(left: i32, right: i32) -> i32 { left + right }\n\
#[test]\nfn adds() { assert_eq!(add(1, -2), -1); }\n",
    )
    .unwrap_or_else(|error| panic!("lib: {error:?}"));
    let output = match shell(&dir.0, "cargo test --offline --quiet", &HostBins::none()).await {
        Ok(output) => output,
        Err(err) => panic!("shell: {err}"),
    };
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
}

#[tokio::test]
async fn shell_cannot_read_a_sibling_directory() {
    if !WorkspaceBubblewrapSandbox.is_available() {
        return;
    }
    let parent = temp_dir();
    let workspace = parent.0.join("workspace");
    let sibling = parent.0.join("sibling.txt");
    match std::fs::create_dir(&workspace) {
        Ok(()) => {}
        Err(error) => panic!("workspace: {error}"),
    }
    match std::fs::write(&sibling, "secret") {
        Ok(()) => {}
        Err(error) => panic!("sibling: {error}"),
    }
    let output = match shell(&workspace, "cat ../sibling.txt", &HostBins::docker()).await {
        Ok(output) => output,
        Err(error) => panic!("shell: {error}"),
    };
    assert_ne!(output.exit_code, 0);
    assert!(!output.stdout.contains("secret"));
}

#[tokio::test]
async fn destructive_command_does_not_run() {
    let dir = temp_dir();
    let marker = dir.0.join("kept.txt");
    match std::fs::write(&marker, "kept") {
        Ok(()) => {}
        Err(err) => panic!("fixture: {err}"),
    }
    let err = match shell(&dir.0, "rm -rf --no-preserve-root /", &HostBins::docker()).await {
        Ok(_) => panic!("destructive command ran"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "destructive command");
    assert_eq!(read_text(&marker), "kept");
}

#[tokio::test]
async fn refused_docker_does_not_need_bubblewrap() {
    let dir = temp_dir();
    let err = match shell_when(
        false,
        &dir.0,
        "docker run --privileged alpine",
        &HostBins::docker(),
    )
    .await
    {
        Ok(_) => panic!("privileged docker ran"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "docker command refused");
}

#[tokio::test]
async fn disabled_docker_stays_behind_the_sandbox_gate() {
    let dir = temp_dir();
    let err = match shell_when(false, &dir.0, "docker version", &HostBins::none()).await {
        Ok(_) => panic!("docker ran with the gate closed"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "sandbox unavailable");
}

#[tokio::test]
async fn docker_background_is_refused() {
    let dir = temp_dir();
    let err = match start_background(&dir.0, "docker version", &HostBins::docker()).await {
        Ok(_) => panic!("docker background started"),
        Err(err) => err,
    };
    assert_eq!(err.to_string(), "docker background is refused");
}
