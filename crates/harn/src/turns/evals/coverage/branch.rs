//! Scripted git-root implementer, reviewer, and tester.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use super::world::is_chooser;
use super::*;

const SHIP: &str = "Ship the release note on a branch.";

struct BranchModel {
    note: Arc<Note>,
}

impl Completer for BranchModel {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            if is_chooser(&request) {
                return Ok(reply(chooser_json("tool_loop", "chat")));
            }
            self.note.note().await;
            let text = user_text(&request);
            if text.contains("Wave completed") {
                return Ok(reply(wave_text(&text)));
            }
            if has_tool(&request, "agents").await && text.contains(SHIP) {
                return Ok(reply(spawn_branch(&request).await));
            }
            if text.contains("You are the Implementer") && text.contains("Write notes/release.md") {
                let wrote = request
                    .tools
                    .invoke(
                        "write",
                        json!({"path": "notes/release.md", "content": "shipped\n"}),
                    )
                    .await;
                return Ok(reply(match wrote {
                    Ok(_) => "wrote shipped".to_string(),
                    Err(error) => error.to_string(),
                }));
            }
            if text.contains("You are the Reviewer") && text.contains("Read notes/release.md") {
                let read = request
                    .tools
                    .invoke("read", json!({"path": "notes/release.md"}))
                    .await;
                let shown = format!("{read:?}");
                if !shown.contains("shipped") {
                    return Ok(reply(shown));
                }
                return Ok(reply("verdict: accept"));
            }
            if text.contains("You are the Tester") && text.contains("Run git status") {
                let status = request
                    .tools
                    .invoke("shell", json!({"command": "git status"}))
                    .await;
                return Ok(reply(match status {
                    Ok(_) => "status ok".to_string(),
                    Err(error) => error.to_string(),
                }));
            }
            Ok(reply("unused"))
        })
    }
}

async fn spawn_branch(request: &CompletionRequest<'_>) -> String {
    let spawned = request
        .tools
        .invoke(
            "agents",
            json!({
                "action": "spawn",
                "tasks": [
                    brief(
                        "Write release",
                        "implementer",
                        "Write notes/release.md with the line shipped.",
                        "independent",
                        Vec::<String>::new(),
                    ),
                    brief(
                        "Read release",
                        "reviewer",
                        "Read notes/release.md and accept the line shipped.",
                        "dependent",
                        vec!["Write release".to_string()],
                    ),
                    brief(
                        "Check status",
                        "tester",
                        "Run git status in this worktree.",
                        "dependent",
                        vec!["Write release".to_string()],
                    ),
                ]
            }),
        )
        .await;
    if spawned.as_ref().ok().is_none() {
        return format!("{spawned:?}");
    }
    format!("{spawned:?}")
}

fn wave_text(text: &str) -> String {
    text.split("Wave completed")
        .nth(1)
        .map(|rest| format!("Wave completed{rest}"))
        .unwrap_or_else(|| text.to_string())
}

fn brief(
    label: &str,
    role: &str,
    objective: &str,
    dependency: &str,
    depends_on: Vec<String>,
) -> Value {
    json!({
        "label": label,
        "role": role,
        "objective": objective,
        "context": objective,
        "scope": ["notes"],
        "output_format": "one line",
        "definition_of_done": "the line shipped is on the branch",
        "dependency": dependency,
        "depends_on": depends_on
    })
}

#[tokio::test]
async fn branch_review_writes_in_the_worktree() {
    if !bubblewrap_available() {
        return;
    }
    let root = scratch();
    init_repo(&root.0);
    let note = Note::new();
    let mut options = options(CoordinationMode::Orchestrate);
    options.shell = true;
    let mut session = open(
        Arc::new(BranchModel {
            note: Arc::clone(&note),
        }),
        &root.0,
        options,
    )
    .await;
    note.bind(&session.hub);
    let text = submit(&mut session, SHIP, Vec::new()).await;
    session.close().await;
    let shipped = std::fs::read_to_string(root.0.join("notes/release.md")).unwrap_or_default();
    assert!(
        worktree_has(&root.0, "shipped") || shipped.contains("shipped"),
        "{text}"
    );
    assert!(text.contains("verdict: accept"), "{text}");
    assert!(text.contains("status ok"), "{text}");
    assert!(!text.contains("agent manager unavailable"), "{text}");
    assert!(!text.contains("workspace is not a git root"), "{text}");
}

fn worktree_has(root: &Path, needle: &str) -> bool {
    let Ok((parent, prefix)) = crate::plugins::agents::worktree_prefix(root) else {
        return false;
    };
    let mut pending: Vec<std::path::PathBuf> = std::fs::read_dir(&parent)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    let mut seen = 0usize;
    while let Some(path) = pending.pop() {
        seen += 1;
        if seen > 200 {
            return false;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                pending.push(entry.path());
            }
            continue;
        }
        if std::fs::read_to_string(&path)
            .ok()
            .is_some_and(|text| text.contains(needle))
        {
            return true;
        }
    }
    false
}

fn init_repo(root: &Path) {
    std::fs::create_dir_all(root.join("notes")).unwrap_or_else(|error| panic!("notes: {error:?}"));
    std::fs::write(root.join("README.md"), "# Workspace\n")
        .unwrap_or_else(|error| panic!("readme: {error:?}"));
    git(root, &["init", "-q"]);
    git(root, &["add", "README.md"]);
    git(root, &["commit", "-q", "--no-gpg-sign", "-m", "init"]);
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Harn Eval")
        .env("GIT_AUTHOR_EMAIL", "eval@example.com")
        .env("GIT_COMMITTER_NAME", "Harn Eval")
        .env("GIT_COMMITTER_EMAIL", "eval@example.com")
        .status()
        .unwrap_or_else(|error| panic!("git: {error:?}"));
    assert!(status.success(), "git {args:?}");
}
