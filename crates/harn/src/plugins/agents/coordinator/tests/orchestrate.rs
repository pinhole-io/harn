use super::*;

impl crate::turns::Completer for AutoOrchestrateCompleter {
    fn complete<'a>(
        &'a self,
        request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            if request
                .messages
                .iter()
                .any(|m| crate::turns::is_chooser_prompt(&m.text))
            {
                self.chooser_calls.fetch_add(1, Ordering::SeqCst);
                return Ok(crate::turns::ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
                    usage: None,
                });
            }
            let mut joined = request.prompt.volatile.join("\n");
            for m in request.messages {
                joined.push('\n');
                joined.push_str(&m.text);
            }

            if joined.contains("You are the Tester.") {
                let _ = request
                    .tools
                    .invoke("shell", serde_json::json!({"command": "cargo test"}))
                    .await;
                return Ok(crate::turns::ModelReply {
                    text: "status ok\nverdict: accept".to_string(),
                    usage: None,
                });
            }
            if joined.contains("You are the Reviewer.") {
                let read = request
                    .tools
                    .invoke("read", serde_json::json!({"path": "src/lib.rs"}))
                    .await;
                let text = format!("{read:?}");
                let verdict = if text.contains("42") {
                    "verdict: accept"
                } else {
                    "verdict: reject — expected 42"
                };
                return Ok(crate::turns::ModelReply {
                    text: verdict.to_string(),
                    usage: None,
                });
            }
            if joined.contains("You are the Implementer.") {
                let attempt = self.impl_attempts.fetch_add(1, Ordering::SeqCst);
                let content = if attempt == 0 {
                    "pub fn val() -> i32 { 1 }\n"
                } else {
                    assert!(
                        joined.contains("verdict: reject"),
                        "retry prompt should include judge failure: {joined}"
                    );
                    "pub fn val() -> i32 { 42 }\n"
                };
                let _ = request
                    .tools
                    .invoke(
                        "write",
                        serde_json::json!({"path": "src/lib.rs", "content": content}),
                    )
                    .await;
                return Ok(crate::turns::ModelReply {
                    text: format!("wrote attempt {}", attempt + 1),
                    usage: None,
                });
            }
            if joined.contains("Merged branch") {
                return Ok(crate::turns::ModelReply {
                    text: "Done: merged 42".to_string(),
                    usage: None,
                });
            }
            if joined.contains("Fix val") {
                let _ = request
                    .tools
                    .invoke(
                        "agents",
                        serde_json::json!({
                                            "action": "spawn",
                                            "tasks": [{
                                                "label": "Fix val",
                                                "role": "implementer",
                                                "objective": "Change val to 42 in src/lib.rs.",
                        "context": "Use the known task facts.",
                                                "scope": ["src/lib.rs"],
                                                "allowed_tools": [],
                                                "output_format": "summary",
                                                "definition_of_done": "val returns 42",
                                                "dependency": "independent",
                                                "depends_on": [],
                                                "worktree": "isolated"
                                            }]
                                        }),
                    )
                    .await
                    .unwrap_or_else(|error| panic!("spawn implementer: {error:?}"));
                return Ok(crate::turns::ModelReply {
                    text: "Spawned Fix val".to_string(),
                    usage: None,
                });
            }
            Ok(crate::turns::ModelReply {
                text: "unexpected".to_string(),
                usage: None,
            })
        })
    }
}

pub(super) async fn orchestrate_graph_e2e(start_branch: &str) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-e2e-orch-{start_branch}-{stamp}"));
    let repo = root.join("repo");
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(repo.join("src")).unwrap_or_else(|error| panic!("src: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let repo = repo
        .canonicalize()
        .unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::write(repo.join("src/lib.rs"), "pub fn val() -> i32 { 0 }\n")
        .unwrap_or_else(|error| panic!("write: {error:?}"));
    for args in [
        vec!["init", "-q", "-b", start_branch],
        vec!["config", "user.name", "Harn Test"],
        vec!["config", "user.email", "harn@example.com"],
        vec!["add", "."],
        vec!["-c", "commit.gpgsign=false", "commit", "-q", "-m", "base"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(&args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    }

    let coordinator = AgentCoordinator::new(sessions.clone());
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits::default(),
            repo.clone(),
        )
        .await;
    let completer = Arc::new(AutoOrchestrateCompleter {
        chooser_calls: std::sync::atomic::AtomicUsize::new(0),
        impl_attempts: std::sync::atomic::AtomicUsize::new(0),
    });
    let initial = crate::plugins::sessions::Conversation::disk(&sessions, &repo.to_string_lossy());
    let plugins: Vec<Arc<dyn crate::turns::TurnPlugin>> = vec![
        Arc::new(FakeWorkspacePlugin {
            workspace: repo.clone(),
        }),
        Arc::new(super::super::super::Agents::new(Arc::clone(&coordinator))),
    ];
    let manager = crate::turns::ConversationManager::new(crate::turns::ConversationManagerConfig {
        root: sessions.clone(),
        cwd: repo.to_string_lossy().into_owned(),
        completer: Arc::clone(&completer) as Arc<dyn crate::turns::Completer>,
        plugins,
        model: Arc::new(std::sync::Mutex::new(String::new())),
        thinking: Arc::new(std::sync::Mutex::new(String::new())),
        initial: Some(Arc::new(std::sync::Mutex::new(initial))),
        approval_policy: Arc::new(
            crate::turns::ApprovalPolicy::allow_all(&repo).skipping_approvals(),
        ),
        agent_coordinator: Some(Arc::clone(&coordinator)),
        max_tool_rounds: 8,
        tool_loop_rounds: 8,
        host_bins: harn_sandbox::HostBins::none(),
        shell_host: false,
        context_windows: crate::turns::ContextWindows::new(),
        coordination: CoordinationMode::Orchestrate,
        swarm: SwarmLimits::default(),
        delegate_client: false,
    })
    .await
    .unwrap_or_else(|error| panic!("manager: {error:?}"));
    let manager = Arc::new(manager);
    coordinator.set_manager(Arc::downgrade(&manager)).await;

    let hub = manager
        .create_with_client(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
            Some(repo.clone()),
            crate::turns::ClientOffer::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("conversation: {error:?}"));
    let mut live = hub.subscribe(0).await.live;
    let outcome = hub
        .handle(harn_protocol::submit_command("cmd-1", "Fix val", "test"))
        .await;
    let crate::server::log::CommandOutcome::Ack(ack) = outcome else {
        panic!("expected ack");
    };
    assert!(ack.accepted, "{}", ack.error);

    let mut assistant_text = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(500), live.recv()).await
        else {
            continue;
        };
        let mut decoder = harn_protocol::FrameDecoder::new();
        let Ok(payloads) = decoder.push(&event.frame) else {
            continue;
        };
        for payload in payloads {
            if let Ok(env) = harn_protocol::decode_message::<v1::AgentEventEnvelope>(&payload)
                && let Some(ev) = env.event.and_then(|e| e.event)
            {
                match ev {
                    v1::agent_event::Event::Assistant(a) => {
                        assistant_text = a.text;
                        break;
                    }
                    v1::agent_event::Event::Error(e) => {
                        panic!("turn failed: {}", e.message);
                    }
                    _ => {}
                }
            }
        }
        if !assistant_text.is_empty() {
            break;
        }
    }
    assert_eq!(assistant_text, "Done: merged 42");
    assert_eq!(
        completer.chooser_calls.load(Ordering::SeqCst),
        0,
        "orchestrate mode must skip choose_path"
    );
    assert_eq!(completer.impl_attempts.load(Ordering::SeqCst), 2);
    let merged = fs::read_to_string(repo.join("src/lib.rs"))
        .unwrap_or_else(|error| panic!("merged file: {error:?}"));
    assert!(merged.contains("42"), "{merged}");
    let run = coordinator
        .wave_snapshot(&hub.conversation_id())
        .await
        .unwrap_or_else(|| panic!("snapshot"));
    assert_eq!(run.merged.len(), 1);
    let impl_task = run
        .tasks
        .iter()
        .find(|t| t.brief.role == Role::Implementer)
        .unwrap_or_else(|| panic!("impl task"));
    assert_eq!(impl_task.retries, 1);
    assert_eq!(impl_task.status, TaskStatus::Verified);
    if start_branch == "main" {
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .unwrap_or_else(|error| panic!("head: {error:?}"));
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        assert!(head.starts_with("harn/run-"), "{head}");
        let main_body = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["show", "main:src/lib.rs"])
            .output()
            .unwrap_or_else(|error| panic!("main file: {error:?}"));
        let main_body = String::from_utf8_lossy(&main_body.stdout);
        assert!(main_body.contains('0'), "{main_body}");
        assert!(!main_body.contains("42"), "{main_body}");
    }

    let _ = fs::remove_dir_all(&root);
}
