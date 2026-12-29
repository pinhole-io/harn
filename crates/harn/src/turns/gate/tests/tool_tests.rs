use super::*;

#[test]
fn other_tool_arguments_are_unchanged() {
    let arguments = serde_json::json!({"path": "note.txt"});
    assert_eq!(
        argument_json("read", &arguments, None),
        r#"{"path":"note.txt"}"#
    );
}

#[test]
fn apply_patch_redacts_the_patch_in_the_transcript() {
    let patch = "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** End Patch\n";
    let arguments = serde_json::json!({"patch": patch});
    let logged = argument_json("apply_patch", &arguments, None);
    assert!(logged.contains("[REDACTED]"));
    assert!(!logged.contains("Update File: note.txt"));
    assert!(!logged.contains("-a"));
}

#[test]
fn write_content_stays_redacted() {
    let arguments = serde_json::json!({"path": "note.txt", "content": "secret body"});
    let logged: serde_json::Value = serde_json::from_str(&argument_json("write", &arguments, None))
        .unwrap_or_else(|error| panic!("json: {error:?}"));
    assert_eq!(
        logged.get("path").and_then(serde_json::Value::as_str),
        Some("note.txt")
    );
    assert_eq!(
        logged.get("content").and_then(serde_json::Value::as_str),
        Some("[REDACTED]")
    );
}

#[test]
fn plugin_audit_projector_controls_stored_arguments() {
    let arguments = serde_json::json!({
        "secret": "marker secret",
        "limit": 5
    });
    let projector = |arguments: &serde_json::Value| serde_json::json!({"limit": arguments.get("limit").cloned()});
    let logged = argument_json("fake_addon_tool", &arguments, Some(&projector));
    assert!(logged.contains("\"limit\":5"));
    assert!(!logged.contains("marker"));
}

#[test]
fn unknown_tool_arguments_are_redacted() {
    let arguments = serde_json::json!({"secret": "marker"});
    assert_eq!(
        argument_json("new_plugin_tool", &arguments, None),
        r#"{"detail":"[REDACTED]"}"#
    );
}

#[tokio::test]
async fn registry_preserves_plugin_retry_policy() {
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(SkipPolicy)];
    let registry = registry_from(&plugins, test_bus())
        .await
        .unwrap_or_else(|error| panic!("registry: {error:?}"));
    let (_, policy) = registry
        .resolve_invocation("fail")
        .await
        .unwrap_or_else(|error| panic!("registered tool: {error:?}"));
    assert_eq!(policy.on_error, superglue::tools::OnToolError::Skip);
}

#[tokio::test]
async fn failed_tool_result_is_returned() {
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(Failing)];
    let registry = match registry_from(&plugins, test_bus()).await {
        Ok(registry) => registry,
        Err(err) => panic!("registry: {}", err.message),
    };
    match registry.invoke("fail", serde_json::json!({})).await {
        Ok(value) => assert_eq!(
            value,
            serde_json::json!({"ok": false, "error": "not found"})
        ),
        Err(err) => panic!("invoke: {err}"),
    }
}

#[tokio::test]
async fn tool_call_is_stored_and_given_to_plugins() {
    let log = Arc::new(Mutex::new(EventLog::new()));
    let bus = Arc::new(ToolBus::new(Arc::clone(&log), "conv-1"));
    bus.set_command("cmd-1").await;
    let seen = Arc::new(Seen {
        notes: Arc::new(StdMutex::new(Vec::new())),
    });
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::clone(&seen) as Arc<dyn TurnPlugin>];
    let registry = match registry_from(&plugins, bus).await {
        Ok(registry) => registry,
        Err(err) => panic!("registry: {}", err.message),
    };
    match registry
        .invoke("fail", serde_json::json!({"path": "note.txt"}))
        .await
    {
        Ok(value) => assert_eq!(
            value,
            serde_json::json!({"ok": false, "error": "not found"})
        ),
        Err(err) => panic!("invoke: {err}"),
    }
    let notes = match seen.notes.lock() {
        Ok(notes) => notes.clone(),
        Err(_) => panic!("notes lock"),
    };
    assert_eq!(
        notes,
        vec![
            (
                "fail".to_string(),
                ToolPoint::Call,
                false,
                String::new(),
                r#"{"path":"note.txt"}"#.to_string()
            ),
            (
                "fail".to_string(),
                ToolPoint::Result,
                false,
                "not found".to_string(),
                r#"{"path":"note.txt"}"#.to_string()
            ),
        ]
    );
    let replay = log.lock().await.subscribe(0).replay;
    assert_eq!(replay.len(), 2);
    let mut phases = Vec::new();
    for event in &replay {
        let mut decoder = FrameDecoder::new();
        let payloads = match decoder.push(&event.frame) {
            Ok(payloads) => payloads,
            Err(err) => panic!("frame: {err}"),
        };
        let payload = match payloads.first() {
            Some(payload) => payload.as_slice(),
            None => panic!("empty frame"),
        };
        let envelope = match decode_message::<AgentEventEnvelope>(payload) {
            Ok(envelope) => envelope,
            Err(err) => panic!("decode: {err}"),
        };
        let Some(v1::agent_event::Event::Tool(tool)) =
            envelope.event.as_ref().and_then(|body| body.event.as_ref())
        else {
            panic!("expected a tool event");
        };
        assert_eq!(tool.command_id, "cmd-1");
        assert_eq!(tool.name, "fail");
        assert_eq!(tool.arguments, r#"{"detail":"[REDACTED]"}"#);
        assert!(tool.error.is_empty() || tool.error == "not found");
        phases.push(tool.phase);
    }
    assert_eq!(
        phases,
        vec![v1::ToolPhase::Call as i32, v1::ToolPhase::Result as i32]
    );
}

#[tokio::test]
async fn duplicate_tool_name_fails() {
    let core = crate::plugins::tools_core::ToolsCore::new(std::path::PathBuf::from("."));
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(core), Arc::new(AlsoRead)];
    match registry_from(&plugins, test_bus()).await {
        Ok(_) => panic!("duplicate tool was accepted"),
        Err(err) => assert_eq!(err, PluginError::duplicate()),
    }
}

#[tokio::test]
async fn approval_denial_skips_the_credential_delegate() {
    let hits = Arc::new(AtomicUsize::new(0));
    let approval = ApprovalPolicy::with_rules(
        std::path::Path::new("."),
        vec![Rule {
            tool: "ping".to_string(),
            resource: "credential://example/https://example.com".to_string(),
            decision: PolicyDecision::Deny,
        }],
    )
    .gate(
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        false,
    );
    let gated = GatedTool {
        inner: Arc::new(HitTool {
            hits: Arc::clone(&hits),
        }),
        plugins: Vec::new(),
        bus: test_bus(),
        approval: Arc::new(approval),
        approval_resource: Some(Arc::new(|_| {
            "credential://example/https://example.com".to_string()
        })),
        approval_detail: None,
        skip_approvals_allowed: false,
        exact_unattended_rule: true,
        audit_arguments: None,
        audit_result: None,
        logged_result: None,
    };

    assert!(
        gated
            .call(serde_json::json!({"credential": "example"}))
            .await
            .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[cfg(feature = "charlotte")]
#[tokio::test]
async fn approval_denial_prevents_memory_provider_reads_and_event_leaks() {
    let (directory, lockbox, provider) = test_credential_lockbox();
    let approval = ApprovalPolicy::with_rules(
        std::path::Path::new("."),
        vec![Rule {
            tool: "credential_probe".to_string(),
            resource: "credential://example-login/https://example.com".to_string(),
            decision: PolicyDecision::Deny,
        }],
    )
    .gate(
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        false,
    );
    let bus = test_bus();
    bus.set_command("credential-test").await;
    let gated = GatedTool {
        inner: Arc::new(LockboxTool { lockbox }),
        plugins: Vec::new(),
        bus: Arc::clone(&bus),
        approval: Arc::new(approval),
        approval_resource: Some(Arc::new(|_| {
            "credential://example-login/https://example.com".to_string()
        })),
        approval_detail: None,
        skip_approvals_allowed: false,
        exact_unattended_rule: true,
        audit_arguments: Some(Arc::new(
            |arguments| serde_json::json!({"credential": arguments["credential"]}),
        )),
        audit_result: None,
        logged_result: None,
    };

    assert!(
        gated
            .call(serde_json::json!({"credential": "example-login"}))
            .await
            .is_err()
    );
    assert_eq!(provider.read_count(), 0);
    let events = bus.log.lock().await.subscribe(0).replay;
    assert!(!events.is_empty());
    assert!(
        events
            .iter()
            .all(|event| !String::from_utf8_lossy(&event.frame).contains("marker-password"))
    );
    let _ = fs::remove_dir_all(directory);
}

#[tokio::test]
async fn unattended_registry_omits_ask_user() {
    let input = Arc::new(crate::plugins::user_input::InputBroker::new());
    let plugins: Vec<Arc<dyn TurnPlugin>> =
        vec![Arc::new(crate::plugins::user_input::UserInput::new(input))];
    let normal = match registry_from(&plugins, test_bus()).await {
        Ok(registry) => registry,
        Err(err) => panic!("normal registry: {}", err.message),
    };
    assert!(
        normal
            .list_specs()
            .await
            .iter()
            .any(|spec| spec.name == "ask_user")
    );
    let unattended = match registry_from_excluding(&plugins, test_bus(), &["ask_user"]).await {
        Ok(registry) => registry,
        Err(err) => panic!("unattended registry: {}", err.message),
    };
    assert!(
        unattended
            .list_specs()
            .await
            .iter()
            .all(|spec| spec.name != "ask_user")
    );
}

#[tokio::test]
async fn malformed_apply_patch_returns_recoverable_error_without_executing() {
    let hits = Arc::new(AtomicUsize::new(0));
    let approval = ApprovalPolicy::with_rules(std::path::Path::new("."), Vec::new()).gate(
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        false,
    );
    let bus = test_bus();
    bus.set_command("patch-cmd").await;
    let gated = GatedTool {
        inner: Arc::new(NamedHitTool {
            name: "apply_patch",
            hits: Arc::clone(&hits),
        }),
        plugins: Vec::new(),
        bus: Arc::clone(&bus),
        approval: Arc::new(approval),
        approval_resource: None,
        approval_detail: None,
        skip_approvals_allowed: true,
        exact_unattended_rule: false,
        audit_arguments: None,
        audit_result: None,
        logged_result: None,
    };

    let value = gated
        .call(serde_json::json!({"patch": "oops"}))
        .await
        .unwrap_or_else(|error| {
            panic!("malformed patch should return tool output instead of aborting: {error:?}")
        });
    assert_eq!(value.get("ok"), Some(&serde_json::json!(false)));
    let error = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    assert!(error.contains("Begin Patch"), "{error}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let events = bus.log.lock().await.subscribe(0).replay;
    let mut phases = Vec::new();
    for event in events {
        let mut decoder = harn_protocol::FrameDecoder::new();
        let payloads = decoder
            .push(&event.frame)
            .unwrap_or_else(|error| panic!("frame: {error:?}"));
        let envelope = harn_protocol::decode_message::<v1::AgentEventEnvelope>(&payloads[0])
            .unwrap_or_else(|error| panic!("env: {error:?}"));
        if let Some(v1::agent_event::Event::Tool(tool)) =
            envelope.event.as_ref().and_then(|body| body.event.as_ref())
        {
            phases.push(tool.phase);
        }
    }
    assert_eq!(
        phases,
        vec![v1::ToolPhase::Call as i32, v1::ToolPhase::Result as i32]
    );
}
