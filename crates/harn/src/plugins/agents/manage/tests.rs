use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{diff_text, list_rows, remove_task};
use crate::plugins::agents::commit::commit_worktree;
use crate::plugins::agents::swarm::{add_worktree, merge_branch};
use superglue::tools::Tool;

fn git(dir: &PathBuf, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap_or_else(|error| panic!("git: {error:?}"));
    assert!(status.success(), "{args:?}");
}

#[test]
fn the_worktree_schema_names_which_action_uses_each_field() {
    let coordinator =
        crate::plugins::agents::coordinator::AgentCoordinator::new(std::env::temp_dir());
    let tool = super::ManageWorktrees::new(coordinator, "aa".to_string());
    let spec = tool.spec();
    let description = spec.description.unwrap_or_default();
    assert!(description.contains("`base_ref` applies only to `diff`."));
    assert!(description.contains("`force` applies only to `remove` and `remove_group`."));
    let schema = spec.parameters_schema;
    let force = schema["properties"]["force"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(force.contains("Ignored by list, diff, and merge."));
}

#[test]
fn a_task_worktree_can_be_committed_diffed_merged_and_removed() {
    let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
    let sandbox = std::env::temp_dir().join(format!("harn-manage-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&sandbox);
    let root = sandbox.join("repo");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let root = root
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical: {error:?}"));
    git(&root, &["init", "-q", "-b", "dev"]);
    git(
        &root,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let tree = add_worktree(&root, "task1").unwrap_or_else(|error| panic!("worktree: {error:?}"));
    assert_eq!(tree.path.parent(), root.parent());
    fs::write(tree.path.join("note.txt"), "hello")
        .unwrap_or_else(|error| panic!("write: {error:?}"));
    let committed = commit_worktree(&root, &tree.path, &tree.branch, "harn sub-agent task1", &[])
        .unwrap_or_else(|error| panic!("commit: {error:?}"));
    assert!(committed);
    let listed = list_rows(&root).unwrap_or_else(|error| panic!("list: {error:?}"));
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].branch, "harn/task1");
    assert!(!listed[0].base_ref.is_empty());
    let diff =
        diff_text(&root, &tree.branch, None).unwrap_or_else(|error| panic!("diff: {error:?}"));
    assert!(diff.contains("note.txt"), "{diff}");
    merge_branch(&root, &tree.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).unwrap_or_else(|error| panic!("note: {error:?}")),
        "hello"
    );
    remove_task(&root, &tree.branch, false).unwrap_or_else(|error| panic!("remove: {error:?}"));
    assert!(!tree.path.exists());
    assert!(
        list_rows(&root)
            .unwrap_or_else(|error| panic!("list after remove: {error:?}"))
            .is_empty()
    );
    assert!(remove_task(&root, "main", false).is_err());
    assert!(remove_task(&root, "harn/../other", false).is_err());
    let _ = fs::remove_dir_all(&sandbox);
}

struct QuietCompleter;

impl crate::turns::Completer for QuietCompleter {
    fn complete<'a>(
        &'a self,
        _request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async {
            Ok(crate::turns::ModelReply {
                text: "ok".to_string(),
                usage: None,
            })
        })
    }
}

async fn manage_fixture(
    branch: &str,
) -> (
    PathBuf,
    PathBuf,
    std::sync::Arc<crate::plugins::agents::coordinator::AgentCoordinator>,
    String,
    super::ManageWorktrees,
    std::sync::Arc<crate::turns::ConversationManager>,
) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sandbox = std::env::temp_dir().join(format!(
        "harn-manage-merge-{}-{stamp}-{branch}",
        std::process::id()
    ));
    let repo = sandbox.join("repo");
    let sessions = sandbox.join("sessions");
    let _ = fs::remove_dir_all(&sandbox);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let repo = repo
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical: {error:?}"));
    git(&repo, &["init", "-q", "-b", branch]);
    git(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let coordinator = crate::plugins::agents::coordinator::AgentCoordinator::new(sessions.clone());
    coordinator
        .configure(
            crate::config::CoordinationMode::Orchestrate,
            crate::config::SwarmLimits::default(),
            repo.clone(),
        )
        .await;
    let initial = crate::plugins::sessions::Conversation::disk(&sessions, &repo.to_string_lossy());
    let manager = std::sync::Arc::new(
        crate::turns::ConversationManager::new(crate::turns::ConversationManagerConfig {
            root: sessions.clone(),
            cwd: repo.to_string_lossy().into_owned(),
            completer: std::sync::Arc::new(QuietCompleter),
            plugins: Vec::new(),
            model: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
            thinking: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
            initial: Some(std::sync::Arc::new(std::sync::Mutex::new(initial))),
            approval_policy: std::sync::Arc::new(
                crate::turns::ApprovalPolicy::allow_all(&repo).skipping_approvals(),
            ),
            agent_coordinator: Some(std::sync::Arc::clone(&coordinator)),
            max_tool_rounds: 4,
            tool_loop_rounds: 4,
            host_bins: harn_sandbox::HostBins::none(),
            shell_host: false,
            context_windows: crate::turns::ContextWindows::new(),
            coordination: crate::config::CoordinationMode::Orchestrate,
            swarm: crate::config::SwarmLimits::default(),
            delegate_client: false,
        })
        .await
        .unwrap_or_else(|error| panic!("manager: {error:?}")),
    );
    coordinator
        .set_manager(std::sync::Arc::downgrade(&manager))
        .await;
    let hub = manager
        .create_with_client(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
            Some(repo.clone()),
            crate::turns::ClientOffer::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("parent: {error:?}"));
    let parent = hub.conversation_id();
    let tool = super::ManageWorktrees::new(std::sync::Arc::clone(&coordinator), parent.clone());
    (sandbox, repo, coordinator, parent, tool, manager)
}

fn seed_open_task(
    sessions: &std::path::Path,
    parent: &str,
    task_id: &str,
    status: crate::plugins::agents::swarm::TaskStatus,
) {
    let brief = crate::plugins::agents::swarm::parse_brief(&serde_json::json!({
        "label": "Implement",
        "role": "implementer",
        "objective": "Change a file.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Diff",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = crate::plugins::agents::swarm::new_run("run-1".to_string(), "fix");
    let mut task = crate::plugins::agents::swarm::new_task(task_id.to_string(), brief);
    task.status = status;
    task.branch = format!("harn/{task_id}");
    run.tasks.push(task);
    let dir = crate::plugins::agents::swarm::run_dir(sessions, parent, "run-1");
    crate::plugins::agents::swarm::save_run(&dir, &run)
        .unwrap_or_else(|error| panic!("save: {error:?}"));
    crate::plugins::agents::swarm::set_open_run(sessions, parent, "run-1")
        .unwrap_or_else(|error| panic!("open: {error:?}"));
}

#[tokio::test]
async fn merge_returns_ok_false_for_an_unverified_branch() {
    let (sandbox, _repo, coordinator, parent, tool, _manager) = manage_fixture("dev").await;
    seed_open_task(
        &coordinator_root(&sandbox),
        &parent,
        "task-impl",
        crate::plugins::agents::swarm::TaskStatus::AwaitingVerify,
    );
    let merged = tool
        .call(serde_json::json!({"action": "merge", "branch": "harn/task-impl"}))
        .await
        .unwrap_or_else(|error| panic!("merge json: {error:?}"));
    assert_eq!(merged["ok"], false);
    assert!(
        merged["error"]
            .as_str()
            .unwrap_or("")
            .contains("not verified"),
        "{merged}"
    );
    let _ = coordinator;
    let _ = fs::remove_dir_all(&sandbox);
}

fn coordinator_root(sandbox: &std::path::Path) -> PathBuf {
    sandbox.join("sessions")
}

#[tokio::test]
async fn merge_returns_ok_false_when_git_merge_fails() {
    let (sandbox, _repo, _coordinator, parent, tool, _manager) = manage_fixture("dev").await;
    seed_open_task(
        &coordinator_root(&sandbox),
        &parent,
        "missing",
        crate::plugins::agents::swarm::TaskStatus::Verified,
    );
    let merged = tool
        .call(serde_json::json!({"action": "merge", "branch": "harn/missing"}))
        .await
        .unwrap_or_else(|error| panic!("failed merge stays data: {error:?}"));
    assert_eq!(merged["ok"], false);
    assert!(merged.get("error").is_some(), "{merged}");
    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn cleanup_merged_worktree_removes_clean_branch_and_keeps_dirty_one() {
    let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
    let sandbox =
        std::env::temp_dir().join(format!("harn-manage-clean-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&sandbox);
    let root = sandbox.join("repo");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let root = root
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical: {error:?}"));
    git(&root, &["init", "-q", "-b", "dev"]);
    git(
        &root,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let clean = add_worktree(&root, "clean1").unwrap_or_else(|error| panic!("clean wt: {error:?}"));
    fs::write(clean.path.join("a.txt"), "ok").unwrap_or_else(|error| panic!("write: {error:?}"));
    commit_worktree(&root, &clean.path, &clean.branch, "harn: clean", &[])
        .unwrap_or_else(|error| panic!("commit: {error:?}"));
    merge_branch(&root, &clean.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
    assert!(
        super::cleanup_merged_worktree(&root, &clean.branch)
            .unwrap_or_else(|error| panic!("cleanup: {error:?}"))
    );
    assert!(!clean.path.exists());
    assert!(!crate::plugins::agents::swarm::branch_exists(
        &root,
        &clean.branch
    ));
    assert!(crate::plugins::agents::swarm::read_base(&root, "clean1").is_empty());

    let dirty = add_worktree(&root, "dirty1").unwrap_or_else(|error| panic!("dirty wt: {error:?}"));
    fs::write(dirty.path.join("b.txt"), "saved").unwrap_or_else(|error| panic!("write: {error:?}"));
    commit_worktree(&root, &dirty.path, &dirty.branch, "harn: dirty", &[])
        .unwrap_or_else(|error| panic!("commit: {error:?}"));
    merge_branch(&root, &dirty.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));
    fs::write(dirty.path.join("uncommitted.txt"), "keep")
        .unwrap_or_else(|error| panic!("uncommitted: {error:?}"));
    assert!(
        !super::cleanup_merged_worktree(&root, &dirty.branch)
            .unwrap_or_else(|error| panic!("skip dirty: {error:?}"))
    );
    assert!(dirty.path.exists());
    assert!(crate::plugins::agents::swarm::branch_exists(
        &root,
        &dirty.branch
    ));

    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn remove_many_continues_past_missing_and_reports_errors() {
    let n = AtomicU64::new(1).fetch_add(1, Ordering::Relaxed);
    let sandbox = std::env::temp_dir().join(format!("harn-manage-many-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&sandbox);
    let root = sandbox.join("repo");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let root = root
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical: {error:?}"));
    git(&root, &["init", "-q", "-b", "dev"]);
    git(
        &root,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let merged = add_worktree(&root, "ok1").unwrap_or_else(|error| panic!("ok wt: {error:?}"));
    fs::write(merged.path.join("ok.txt"), "ok").unwrap_or_else(|error| panic!("write: {error:?}"));
    commit_worktree(&root, &merged.path, &merged.branch, "harn: ok", &[])
        .unwrap_or_else(|error| panic!("commit: {error:?}"));
    merge_branch(&root, &merged.branch).unwrap_or_else(|error| panic!("merge: {error:?}"));

    let report = super::remove_many(
        &root,
        &[
            "harn/never-existed".to_string(),
            "main".to_string(),
            merged.branch.clone(),
        ],
        false,
    )
    .unwrap_or_else(|error| panic!("report: {error:?}"));
    assert_eq!(report.skipped, vec!["harn/never-existed".to_string()]);
    assert_eq!(report.removed, vec![merged.branch]);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0]["branch"], "main");
    assert!(!merged.path.exists());
    let _ = fs::remove_dir_all(&sandbox);
}
