//! Bubblewrap sandbox adapter implementing [`porque::ideas::IdeaTester`].

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use harn_sandbox::{HostBins, ProcessStatus, SandboxError, SandboxType, start_background};
use porque::ideas::{IdeaError, IdeaTestCase, IdeaTestOutcome, IdeaTester, TestFile};
use uuid::Uuid;

const MAX_FILES: usize = 64;
const MAX_TOTAL_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_SNIPPET_CHARS: usize = 8 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 300;
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Runs generated code tests against a baseline inside a fail-closed Bubblewrap
/// sandbox (`harn_sandbox::start_background`) in an isolated temporary directory.
#[derive(Debug, Clone, Default)]
pub struct BubblewrapIdeaTester;

impl BubblewrapIdeaTester {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    #[must_use]
    pub fn is_sandbox_available(&self) -> bool {
        SandboxType::Bubblewrap.is_available()
    }
}

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn create() -> Result<Self, IdeaError> {
        let path = std::env::temp_dir().join(format!("harn-idea-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path)
            .map_err(|err| IdeaError::Tester(format!("create temp dir: {err}")))?;
        Ok(Self { path })
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn validate_relative_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("file path must be non-empty without NUL bytes".to_string());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("file path must be relative: {raw}"));
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("file path escapes temporary workspace: {raw}"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("file path has no normal components: {raw}"));
    }
    Ok(clean)
}

fn write_test_files(root: &Path, files: &[TestFile]) -> Result<(), String> {
    if files.len() > MAX_FILES {
        return Err(format!("too many test files (max {MAX_FILES})"));
    }
    let mut total_bytes = 0usize;
    for file in files {
        total_bytes = total_bytes.saturating_add(file.content.len());
        if total_bytes > MAX_TOTAL_BYTES {
            return Err(format!("test file payload exceeds {MAX_TOTAL_BYTES} bytes"));
        }
        let rel = validate_relative_path(&file.path)?;
        let target = root.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| format!("create parent dir: {err}"))?;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            return Err(format!("refusing to write through symlink: {}", file.path));
        }
        std::fs::write(&target, file.content.as_bytes())
            .map_err(|err| format!("write {}: {err}", file.path))?;
    }
    Ok(())
}

fn validate_command(label: &str, command: &str) -> Result<(), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} command is empty"));
    }
    if trimmed.len() > MAX_COMMAND_BYTES || trimmed.contains('\0') {
        return Err(format!("{label} command is invalid"));
    }
    Ok(())
}

struct CommandRun {
    exit_code: Option<i32>,
    timed_out: bool,
    formatted_output: String,
}

async fn run_sandboxed(
    cwd: &Path,
    command: &str,
    timeout_secs: u64,
) -> Result<CommandRun, SandboxError> {
    let process = start_background(cwd, command, &HostBins::none()).await?;
    let bounded_secs = if timeout_secs == 0 {
        DEFAULT_TIMEOUT_SECS
    } else {
        timeout_secs.clamp(5, MAX_TIMEOUT_SECS)
    };
    let deadline = Instant::now() + Duration::from_secs(bounded_secs);

    let (snapshot, timed_out) = loop {
        let snapshot = process.snapshot();
        if matches!(
            snapshot.status,
            ProcessStatus::Exited | ProcessStatus::Stopped
        ) {
            break (snapshot, false);
        }
        if Instant::now() >= deadline {
            let stopped = process.stop().await;
            break (stopped, true);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    };

    let formatted_output = format_output(
        &snapshot.stdout,
        &snapshot.stderr,
        snapshot.exit_code,
        timed_out,
    );
    Ok(CommandRun {
        exit_code: snapshot.exit_code,
        timed_out,
        formatted_output,
    })
}

fn format_output(stdout: &str, stderr: &str, exit_code: Option<i32>, timed_out: bool) -> String {
    let mut out = format!("exit_code={exit_code:?} timed_out={timed_out}\n");
    if !stdout.trim().is_empty() {
        out.push_str("stdout:\n");
        out.push_str(&truncate_chars(stdout.trim(), MAX_OUTPUT_SNIPPET_CHARS));
        out.push('\n');
    }
    if !stderr.trim().is_empty() {
        out.push_str("stderr:\n");
        out.push_str(&truncate_chars(stderr.trim(), MAX_OUTPUT_SNIPPET_CHARS));
        out.push('\n');
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}\n...[truncated]")
}

#[async_trait]
impl IdeaTester for BubblewrapIdeaTester {
    async fn run_test(&self, test: &IdeaTestCase) -> Result<IdeaTestOutcome, IdeaError> {
        let test_t0 = Instant::now();
        if !self.is_sandbox_available() {
            tracing::warn!("bubblewrap sandbox unavailable for idea test");
            return Ok(IdeaTestOutcome::SandboxUnavailable {
                reason: "bubblewrap (bwrap) is not available on this host".to_string(),
            });
        }

        if let Err(reason) = validate_command("baseline", &test.baseline_command) {
            return Ok(IdeaTestOutcome::FailedAutomaticTest {
                baseline_output: String::new(),
                idea_output: String::new(),
                summary: reason,
            });
        }
        if let Err(reason) = validate_command("idea", &test.idea_command) {
            return Ok(IdeaTestOutcome::FailedAutomaticTest {
                baseline_output: String::new(),
                idea_output: String::new(),
                summary: reason,
            });
        }

        tracing::info!(
            claim = %test.claim,
            files = test.files.len(),
            timeout_secs = test.timeout_secs,
            "bubblewrap idea test starting"
        );
        let workspace = TempWorkspace::create()?;
        if let Err(reason) = write_test_files(&workspace.path, &test.files) {
            return Ok(IdeaTestOutcome::FailedAutomaticTest {
                baseline_output: String::new(),
                idea_output: String::new(),
                summary: reason,
            });
        }

        let baseline =
            match run_sandboxed(&workspace.path, &test.baseline_command, test.timeout_secs).await {
                Ok(run) => run,
                Err(SandboxError::Unavailable) => {
                    return Ok(IdeaTestOutcome::SandboxUnavailable {
                        reason: "bubblewrap (bwrap) is not available".to_string(),
                    });
                }
                Err(err) => {
                    return Ok(IdeaTestOutcome::FailedAutomaticTest {
                        baseline_output: format!("sandbox rejected baseline: {err}"),
                        idea_output: String::new(),
                        summary: format!("baseline failed to start: {err}"),
                    });
                }
            };

        let idea = match run_sandboxed(&workspace.path, &test.idea_command, test.timeout_secs).await
        {
            Ok(run) => run,
            Err(SandboxError::Unavailable) => {
                return Ok(IdeaTestOutcome::SandboxUnavailable {
                    reason: "bubblewrap (bwrap) is not available".to_string(),
                });
            }
            Err(err) => {
                return Ok(IdeaTestOutcome::FailedAutomaticTest {
                    baseline_output: baseline.formatted_output,
                    idea_output: format!("sandbox rejected idea: {err}"),
                    summary: format!("idea failed to start: {err}"),
                });
            }
        };

        tracing::info!(
            elapsed_ms = test_t0.elapsed().as_millis(),
            baseline_exit = ?baseline.exit_code,
            baseline_timed_out = baseline.timed_out,
            idea_exit = ?idea.exit_code,
            idea_timed_out = idea.timed_out,
            "bubblewrap idea test finished"
        );

        if baseline.timed_out {
            return Ok(IdeaTestOutcome::FailedAutomaticTest {
                baseline_output: baseline.formatted_output,
                idea_output: idea.formatted_output,
                summary: "baseline command timed out".to_string(),
            });
        }
        if idea.timed_out {
            return Ok(IdeaTestOutcome::FailedAutomaticTest {
                baseline_output: baseline.formatted_output,
                idea_output: idea.formatted_output,
                summary: "idea command timed out".to_string(),
            });
        }
        if idea.exit_code == Some(0) {
            return Ok(IdeaTestOutcome::PassedAutomaticTest {
                baseline_output: baseline.formatted_output,
                idea_output: idea.formatted_output,
                summary: format!(
                    "passed automatic test (baseline exit={:?}, idea exit=0)",
                    baseline.exit_code
                ),
            });
        }

        Ok(IdeaTestOutcome::FailedAutomaticTest {
            baseline_output: baseline.formatted_output,
            idea_output: idea.formatted_output,
            summary: format!(
                "idea command failed (baseline exit={:?}, idea exit={:?})",
                baseline.exit_code, idea.exit_code
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_absolute_paths() {
        assert!(validate_relative_path("../escape.py").is_err());
        assert!(validate_relative_path("a/../../escape.py").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path("").is_err());
        assert!(validate_relative_path("a\0b.py").is_err());

        let Ok(clean) = validate_relative_path("src/test_idea.py") else {
            panic!("valid relative path");
        };
        assert_eq!(clean, PathBuf::from("src/test_idea.py"));
    }

    #[tokio::test]
    async fn run_test_returns_sandbox_unavailable_or_runs_in_bubblewrap() {
        let tester = BubblewrapIdeaTester::new();
        let test = IdeaTestCase {
            claim: "sort stability check".to_string(),
            mechanism: "compare baseline vs idea output".to_string(),
            files: vec![TestFile {
                path: "check.sh".to_string(),
                content: "echo ok\n".to_string(),
            }],
            baseline_command: "sh check.sh".to_string(),
            idea_command: "sh check.sh".to_string(),
            timeout_secs: 15,
        };
        let Ok(outcome) = tester.run_test(&test).await else {
            panic!("tester should not error");
        };
        if tester.is_sandbox_available() {
            match outcome {
                IdeaTestOutcome::PassedAutomaticTest {
                    baseline_output,
                    idea_output,
                    ..
                } => {
                    assert!(baseline_output.contains("ok"));
                    assert!(idea_output.contains("ok"));
                }
                IdeaTestOutcome::FailedAutomaticTest { summary, .. } => {
                    // Inside restricted container user-namespace sandboxes, bwrap may fail to start.
                    assert!(
                        summary.contains("failed to start"),
                        "unexpected failure: {summary}"
                    );
                }
                IdeaTestOutcome::SandboxUnavailable { .. } => {}
            }
        } else {
            assert!(matches!(
                outcome,
                IdeaTestOutcome::SandboxUnavailable { .. }
            ));
        }
    }

    #[tokio::test]
    async fn failing_idea_command_reports_failed_automatic_test() {
        let tester = BubblewrapIdeaTester::new();
        if !tester.is_sandbox_available() {
            return;
        }
        let test = IdeaTestCase {
            claim: "failing idea check".to_string(),
            mechanism: "idea exits 1".to_string(),
            files: vec![TestFile {
                path: "fail.sh".to_string(),
                content: "echo boom >&2\nexit 1\n".to_string(),
            }],
            baseline_command: "echo baseline".to_string(),
            idea_command: "sh fail.sh".to_string(),
            timeout_secs: 15,
        };
        let Ok(outcome) = tester.run_test(&test).await else {
            panic!("tester should not error");
        };
        match outcome {
            IdeaTestOutcome::FailedAutomaticTest { idea_output, .. } => {
                assert!(
                    idea_output.contains("exit_code=Some(1)") || idea_output.contains("failed")
                );
            }
            IdeaTestOutcome::SandboxUnavailable { .. } => {}
            IdeaTestOutcome::PassedAutomaticTest { .. } => {
                panic!("expected failed automatic test when idea exited 1");
            }
        }
    }
}
