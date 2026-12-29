use super::*;

#[tokio::test]
async fn model_tools_create_list_and_cancel_a_schedule() {
    let root = temp_root("tools");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(Reply {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }

    let tools = Dispatcher::new(Arc::clone(&coordinator)).tools();
    let dispatch = match tools.iter().find(|tool| tool.spec().name == "dispatch") {
        Some(tool) => tool,
        None => panic!("dispatch tool is missing"),
    };
    let schedules = match tools.iter().find(|tool| tool.spec().name == "schedules") {
        Some(tool) => tool,
        None => panic!("schedules tool is missing"),
    };
    let created = match dispatch
        .call(serde_json::json!({
            "id": "tool-job",
            "prompt": "Run later.",
            "delay_ms": 60_000
        }))
        .await
    {
        Ok(value) => value,
        Err(error) => panic!("dispatch tool: {error}"),
    };
    assert_eq!(
        created.get("id").and_then(serde_json::Value::as_str),
        Some("tool-job")
    );
    let listed = match schedules.call(serde_json::json!({"action": "list"})).await {
        Ok(value) => value,
        Err(error) => panic!("list tool: {error}"),
    };
    assert_eq!(
        listed
            .get("schedules")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    if let Err(error) = schedules
        .call(serde_json::json!({"action": "cancel", "id": "tool-job"}))
        .await
    {
        panic!("cancel tool: {error}");
    }

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[test]
fn dispatch_tools_require_approval_and_hide_dispatch_for_scheduled_runs() {
    let root = temp_root("approval");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugin = Dispatcher::new(coordinator);
    let registrations = plugin.tool_registrations();
    assert_eq!(registrations.len(), 2);
    for registration in &registrations {
        assert!(registration.approval_resource.is_some());
        assert!(!registration.skip_approvals_allowed);
    }
    let Some(resource) = registrations[0].approval_resource.as_ref() else {
        panic!("approval resource");
    };
    assert_eq!(
        resource(&serde_json::json!({"id": "morning"})),
        "dispatcher://morning"
    );
    let names: Vec<String> = plugin
        .tools_for(true)
        .iter()
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(names, ["schedules"]);
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_child_tool_is_copied_onto_the_parent_command() {
    let root = temp_root("mirror-shot");
    let coordinator = DispatcherCoordinator::new(root.clone());
    let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
        Arc::new(Sessions::memory("/work")),
        Arc::new(Dispatcher::new(Arc::clone(&coordinator))),
    ];
    let state = match crate::server::state::boot_with(
        Arc::new(ToolReply),
        plugins,
        Arc::new(std::sync::Mutex::new("openai:test".to_string())),
        Arc::new(std::sync::Mutex::new("none".to_string())),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => panic!("boot: {error}"),
    };
    if let Err(error) = coordinator
        .start(Arc::downgrade(&state.conversations))
        .await
    {
        panic!("start: {}", error.message());
    }
    let parent = match state
        .conversations
        .create_with_origin(
            crate::plugins::sessions::ConversationVisibility::User,
            crate::plugins::sessions::ConversationOrigin::User,
        )
        .await
    {
        Ok(parent) => parent,
        Err(_) => panic!("parent conversation"),
    };
    let (parent_id, _) = parent.session_ids().await;
    let mut immediate = request("mirror-shot");
    immediate.wake_at_ms = None;
    let view = match crate::turns::with_tool_parent(&parent_id, "parent-cmd", {
        let coordinator = Arc::clone(&coordinator);
        async move { coordinator.dispatch(immediate).await }
    })
    .await
    {
        Ok(view) => view,
        Err(error) => panic!("dispatch: {}", error.message()),
    };
    assert_eq!(view.status, JobStatus::Completed);
    let subscription = parent.subscribe(0).await;
    let mirrored = subscription.replay.iter().any(|event| {
        let Some(body) = decode_tool(&event.frame) else {
            return false;
        };
        body.owner == "Morning review" && body.name == "read" && body.command_id == "parent-cmd"
    });
    assert!(mirrored);

    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_schedules_after_a_delay_once() {
    let (coordinator, tool, root) = started_dispatch("delay").await;
    let input = serde_json::json!({"id": "later", "prompt": "Run later.", "delay_ms": 60_000});
    let first = tool
        .call(input.clone())
        .await
        .unwrap_or_else(|error| panic!("delay: {error}"));
    let created = first["created_at_ms"].as_u64().unwrap_or_default();
    assert_eq!(first["next_run_at_ms"].as_u64(), Some(created + 60_000));
    tokio::time::sleep(Duration::from_millis(5)).await;
    let again = tool
        .call(input)
        .await
        .unwrap_or_else(|error| panic!("repeat: {error}"));
    assert_eq!(again, first);
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_accepts_a_future_rfc3339_wake_time() {
    let (coordinator, tool, root) = started_dispatch("wake-at").await;
    let at = super::super::job::now_ms() + 120_000;
    let created = tool
        .call(serde_json::json!({"id": "at", "prompt": "Run then.", "wake_at": rfc3339(at)}))
        .await
        .unwrap_or_else(|error| panic!("wake_at: {error}"));
    assert_eq!(created["next_run_at_ms"].as_u64(), Some(at));
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_rejects_a_past_wake_time_for_a_new_job() {
    let (coordinator, tool, root) = started_dispatch("past").await;
    let past = rfc3339(super::super::job::now_ms() - 60_000);
    let refused = tool
        .call(serde_json::json!({"id": "past", "prompt": "Run then.", "wake_at": past}))
        .await;
    let error = refused
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(error.contains("in the future"), "{error}");
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_repeats_a_stored_job_after_its_wake_time() {
    let (coordinator, tool, root) = started_dispatch("repeat-past").await;
    let stored = request("stored");
    if let Err(error) = coordinator.dispatch(stored.clone()).await {
        panic!("store: {}", error.message());
    }
    let again = tool
        .call(serde_json::json!({
            "id": stored.id,
            "name": stored.name,
            "prompt": stored.prompt,
            "wake_at": rfc3339(JANUARY_1_2025_MS)
        }))
        .await
        .unwrap_or_else(|error| panic!("repeat: {error}"));
    assert_eq!(again["id"], "stored");
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn dispatch_tool_rejects_conflicting_and_malformed_times() {
    let (coordinator, tool, root) = started_dispatch("bad-times").await;
    let future = rfc3339(super::super::job::now_ms() + 60_000);
    for input in [
        serde_json::json!({"id": "a", "prompt": "x", "delay_ms": 60_000, "wake_at": future}),
        serde_json::json!({"id": "b", "prompt": "x", "delay_ms": 0}),
        serde_json::json!({"id": "c", "prompt": "x", "delay_ms": u64::MAX}),
        serde_json::json!({"id": "d", "prompt": "x", "wake_at": "2026-12-28T18:00:00"}),
        serde_json::json!({"id": "e", "prompt": "x", "wake_at_ms": super::super::job::now_ms() + 60_000}),
    ] {
        assert!(tool.call(input.clone()).await.is_err(), "{input}");
    }
    coordinator.shutdown().await;
    let _ = fs::remove_dir_all(root);
}
