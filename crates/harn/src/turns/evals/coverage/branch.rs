//! Scripted git-root implementer, reviewer, and tester.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use super::super::live::projects::{base_has, branch_has};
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
                    Ok(_) => "status ok\nverdict: accept".to_string(),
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
        "worktree": "release",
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
    assert!(branch_has(&root.0, "notes/release.md", "shipped"), "{text}");
    assert!(base_has(&root.0, "README.md", "# Workspace"), "{text}");
    assert!(!base_has(&root.0, "notes/release.md", "shipped"), "{text}");
    assert!(
        super::super::live::swarm_runs(&root.0)
            .iter()
            .any(|run| run.status == crate::plugins::agents::RunStatus::Done),
        "swarm run is not done\n{text}"
    );
    assert!(text.contains("verdict: accept"), "{text}");
    assert!(text.contains("status ok"), "{text}");
    assert!(!text.contains("agent manager unavailable"), "{text}");
    assert!(!text.contains("workspace is not a git root"), "{text}");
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
