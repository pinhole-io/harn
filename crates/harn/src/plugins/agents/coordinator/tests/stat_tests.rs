use super::*;

#[tokio::test]
async fn shared_wave_skips_git_merge_and_reports_workspace_diff_stat() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-shared-int-{stamp}"));
    let repo = root.join("repo");
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    fs::write(repo.join("app.txt"), "v1\n").unwrap_or_else(|error| panic!("app: {error:?}"));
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
    fs::write(repo.join("app.txt"), "v2\n").unwrap_or_else(|error| panic!("modify: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits::default(),
            repo.clone(),
        )
        .await;
    let parent = "parent-sh";
    let run_id = "run-sh";
    let dir = run_dir(&sessions, parent, run_id);
    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "Edit app",
        "role": "implementer",
        "objective": "Update app.txt",
        "context": "Use the known task facts.",
        "scope": ["app.txt"],
        "output_format": "Diff",
        "definition_of_done": "Done"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run(run_id.to_string(), "shared");
    let mut t1 = new_task("s1".to_string(), brief);
    t1.status = TaskStatus::Verified;
    run.tasks = vec![t1];
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let outcome = coordinator
        .integrate_wave(parent, &["s1".to_string()])
        .await;
    assert!(outcome.merged.is_empty());
    assert!(outcome.unapproved.is_empty());
    assert!(outcome.integration_branch.is_none());
    assert!(
        outcome.shared_diff_stat.contains("app.txt"),
        "{}",
        outcome.shared_diff_stat
    );
    let head = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["rev-list", "--count", "HEAD"])
        .output()
        .unwrap_or_else(|error| panic!("rev-list: {error:?}"));
    assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), "1");
    let _ = fs::remove_dir_all(&root);
}
