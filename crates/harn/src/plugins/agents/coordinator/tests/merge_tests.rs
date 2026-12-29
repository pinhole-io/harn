use super::*;

#[tokio::test]
async fn orchestrate_graph_end_to_end_verifies_repairs_and_merges_without_chooser() {
    orchestrate_graph_e2e("dev").await;
}

#[tokio::test]
async fn merge_verified_auto_cleans_merged_worktree() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-merge-cleanup-{stamp}"));
    let repo = root.join("repo");
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let repo = repo
        .canonicalize()
        .unwrap_or_else(|error| panic!("repo: {error:?}"));
    for args in [
        vec!["init", "-q", "-b", "dev"],
        vec!["config", "user.name", "Harn Test"],
        vec!["config", "user.email", "harn@example.com"],
        vec![
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "base",
        ],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(&args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    }
    let tree =
        swarm::add_worktree(&repo, "cleanme").unwrap_or_else(|error| panic!("worktree: {error:?}"));
    fs::write(tree.path.join("done.txt"), "ok\n")
        .unwrap_or_else(|error| panic!("write: {error:?}"));
    super::super::super::commit::commit_worktree(
        &repo,
        &tree.path,
        &tree.branch,
        "harn: done",
        &[],
    )
    .unwrap_or_else(|error| panic!("commit: {error:?}"));

    let coordinator = AgentCoordinator::new(sessions.clone());
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits::default(),
            repo.clone(),
        )
        .await;
    let initial = crate::plugins::sessions::Conversation::disk(&sessions, &repo.to_string_lossy());
    let manager = Arc::new(
        ConversationManager::new(crate::turns::ConversationManagerConfig {
            root: sessions.clone(),
            cwd: repo.to_string_lossy().into_owned(),
            completer: Arc::new(QuietCompleter),
            plugins: Vec::new(),
            model: Arc::new(std::sync::Mutex::new(String::new())),
            thinking: Arc::new(std::sync::Mutex::new(String::new())),
            initial: Some(Arc::new(std::sync::Mutex::new(initial))),
            approval_policy: Arc::new(
                crate::turns::ApprovalPolicy::allow_all(&repo).skipping_approvals(),
            ),
            agent_coordinator: Some(Arc::clone(&coordinator)),
            max_tool_rounds: 4,
            tool_loop_rounds: 4,
            host_bins: harn_sandbox::HostBins::none(),
            shell_host: false,
            context_windows: crate::turns::ContextWindows::new(),
            coordination: CoordinationMode::Orchestrate,
            swarm: SwarmLimits::default(),
            delegate_client: false,
        })
        .await
        .unwrap_or_else(|error| panic!("manager: {error:?}")),
    );
    coordinator.set_manager(Arc::downgrade(&manager)).await;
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
    let dir = run_dir(&sessions, &parent, "run-1");
    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "implementer",
        "role": "implementer",
        "objective": "Fix it.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Diff",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run("run-1".to_string(), "fix");
    let mut task = new_task("cleanme".to_string(), brief);
    task.status = TaskStatus::Verified;
    task.worktree = tree.path.display().to_string();
    task.branch = tree.branch.clone();
    run.tasks.push(task);
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, &parent, "run-1").unwrap_or_else(|error| panic!("open: {error:?}"));

    coordinator
        .merge_verified(&parent, "run-1", &tree.branch)
        .await
        .unwrap_or_else(|error| panic!("merge: {error:?}"));
    assert!(!tree.path.exists());
    assert!(!swarm::branch_exists(&repo, &tree.branch));
    assert!(swarm::read_base(&repo, "cleanme").is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn named_worktree_shared_commit_and_single_merge() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-named-wt-{stamp}"));
    let repo = root.join("repo");
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(repo.join("src")).unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    fs::write(repo.join("src/a.rs"), "pub fn a() {}\n")
        .unwrap_or_else(|error| panic!("a: {error:?}"));
    fs::write(repo.join("src/b.rs"), "pub fn b() {}\n")
        .unwrap_or_else(|error| panic!("b: {error:?}"));
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["add", "."],
        vec!["-c", "commit.gpgsign=false", "commit", "-m", "init"],
    ] {
        let status = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success());
    }

    let wt1 = swarm::add_worktree_with_deps(&repo, "auth", &[])
        .unwrap_or_else(|error| panic!("add auth: {error:?}"));
    let wt2 = swarm::add_worktree_with_deps(&repo, "auth", &[])
        .unwrap_or_else(|error| panic!("reuse auth: {error:?}"));
    assert_eq!(wt1.path, wt2.path);
    assert_eq!(wt1.branch, "harn/auth");
    fs::write(wt1.path.join("src/a.rs"), "pub fn a() { let _ = 1; }\n")
        .unwrap_or_else(|error| panic!("edit a: {error:?}"));
    fs::write(wt1.path.join("src/b.rs"), "pub fn b() { let _ = 2; }\n")
        .unwrap_or_else(|error| panic!("edit b: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits::default(),
            repo.clone(),
        )
        .await;
    let parent = "parent-named";
    let run_id = "run-named";
    let dir = run_dir(&sessions, parent, run_id);
    let mk_named = |label: &str, scope: &str| {
        swarm::parse_brief(&serde_json::json!({
            "label": label,
            "role": "implementer",
            "objective": "Edit",
        "context": "Use the known task facts.",
            "scope": [scope],
            "output_format": "Diff",
            "definition_of_done": "Done",
            "worktree": "auth"
        }))
        .unwrap_or_else(|error| panic!("brief: {error:?}"))
    };
    let mut run = new_run(run_id.to_string(), "auth");
    let mut t1 = new_task("n1".to_string(), mk_named("Auth A", "src/a.rs"));
    t1.status = TaskStatus::AwaitingVerify;
    t1.worktree = wt1.path.display().to_string();
    t1.branch = wt1.branch.clone();
    let mut t2 = new_task("n2".to_string(), mk_named("Auth B", "src/b.rs"));
    t2.status = TaskStatus::AwaitingVerify;
    t2.worktree = wt1.path.display().to_string();
    t2.branch = wt1.branch.clone();
    run.tasks = vec![t1, t2];
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let ready = coordinator
        .commit_named_wave_worktrees(parent, &["n1".to_string(), "n2".to_string()])
        .await;
    assert_eq!(ready, vec!["n1".to_string(), "n2".to_string()]);
    let log_out = std::process::Command::new("git")
        .current_dir(&wt1.path)
        .args(["log", "--oneline", "main..HEAD"])
        .output()
        .unwrap_or_else(|error| panic!("log: {error:?}"));
    let commits: Vec<_> = String::from_utf8_lossy(&log_out.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(commits.len(), 1, "expected 1 wave commit: {commits:?}");

    let mut run = load_run(&dir).unwrap_or_else(|| panic!("load"));
    run.tasks[0].status = TaskStatus::Verified;
    run.tasks[1].status = TaskStatus::Verified;
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    let outcome = coordinator
        .integrate_wave(parent, &["n1".to_string(), "n2".to_string()])
        .await;
    // Without a parent runtime approval, unapproved reports the single branch once.
    assert_eq!(outcome.merged.len() + outcome.unapproved.len(), 1);
    let _ = fs::remove_dir_all(&root);
}
