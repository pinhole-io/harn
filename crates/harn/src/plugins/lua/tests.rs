use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::plugins::dispatcher::DispatcherCoordinator;
use crate::plugins::lua::LuaPlugin;
use crate::plugins::user_input::InputBroker;
use crate::turns::{
    ClientBroker, ClientSession, Hook, RuntimePluginContext, RuntimeToolState, ToolNotice,
    ToolPoint, ToolRequest, TurnMessage, TurnPlugin, TurnPrep, TurnRole,
};

fn dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "harn-lua-plugin-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error:?}"));
    path
}

fn context(id: &str, workspace: PathBuf) -> RuntimePluginContext {
    let broker = Arc::new(ClientBroker::new());
    RuntimePluginContext {
        parent_id: id.to_string(),
        primary_conversation: true,
        tool_state: Arc::new(RuntimeToolState::new(
            Arc::new(std::sync::Mutex::new("openai:gpt-6-luna".to_string())),
            Arc::new(std::sync::Mutex::new("none".to_string())),
        )),
        client: Arc::new(ClientSession::inactive(broker)),
        workspace,
        host_bins: harn_sandbox::HostBins::docker(),
        shell_host: false,
        input: Arc::new(InputBroker::new()),
        owns_session: true,
    }
}

#[tokio::test]
async fn before_model_applies_middleware_and_a_lua_conversation_skips_dispatch() {
    let root = dir("hook");
    fs::create_dir_all(root.join("middleware")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        root.join("middleware/note.lua"),
        r#"
return harn.middleware({
  name = "note",
  fail = "open",
  on_prompt = function(_, prompt)
    return prompt:prepend("note ")
  end,
})
"#,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    fs::create_dir_all(root.join("automations")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        root.join("automations/after.lua"),
        r#"
harn.on("turn.completed", { name = "after", rate = "10s" }, function(ctx)
  ctx:dispatch({ prompt = "again" })
end)
"#,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let dispatcher = DispatcherCoordinator::new(root.join("jobs"));
    if let Err(error) = dispatcher.start(std::sync::Weak::new()).await {
        panic!("{}", error.message());
    }
    dispatcher.note_lua_conversation("lua-after-1", "conv-lua");
    let plugin = LuaPlugin::new(
        Some(root.clone()),
        Vec::new(),
        Arc::new(std::sync::RwLock::new(harn_lua::Permissions::default())),
        Arc::new(std::sync::RwLock::new(harn_lua::PolicySpec::default())),
        Arc::clone(&dispatcher),
    );
    let started = match plugin
        .start_runtime(&context("conv-lua", root.clone()))
        .await
    {
        Ok(crate::turns::StartedRuntime::Replace(plugin)) => plugin,
        Ok(_) => panic!("lua plugin was not replaced"),
        Err(error) => panic!("{}", error.message),
    };
    let mut prep = TurnPrep {
        messages: vec![TurnMessage {
            role: TurnRole::User,
            text: "hello".to_string(),
            images: Vec::new(),
        }],
    };
    if let Err(error) = started.on(Hook::BeforeModel(&mut prep)).await {
        panic!("{}", error.message);
    }
    assert_eq!(prep.messages[0].text, "note hello");
    let mut done = crate::turns::TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "ok".to_string(),
    };
    if let Err(error) = started.on(Hook::AfterModel(&mut done)).await {
        panic!("{}", error.message);
    }
    let jobs = match dispatcher.list().await {
        Ok(jobs) => jobs,
        Err(error) => panic!("{}", error.message()),
    };
    assert!(
        jobs.iter().all(|job| !job.id.starts_with("lua-")),
        "a lua conversation dispatched again: {jobs:?}"
    );
    let user = match plugin
        .start_runtime(&context("conv-user", root.clone()))
        .await
    {
        Ok(crate::turns::StartedRuntime::Replace(plugin)) => plugin,
        Ok(_) => panic!("lua plugin was not replaced"),
        Err(error) => panic!("{}", error.message),
    };
    let mut done = crate::turns::TurnDone {
        user_text: "hello".to_string(),
        assistant_text: "ok".to_string(),
    };
    if let Err(error) = user.on(Hook::AfterModel(&mut done)).await {
        panic!("{}", error.message);
    }
    let jobs = match dispatcher.list().await {
        Ok(jobs) => jobs,
        Err(error) => panic!("{}", error.message()),
    };
    assert!(
        jobs.iter().any(|job| job.id.starts_with("lua-")),
        "a user conversation did not dispatch: {jobs:?}"
    );
    plugin.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn before_tool_can_reject_and_a_blocked_tool_dispatches() {
    let root = dir("tool");
    fs::create_dir_all(root.join("middleware")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::create_dir_all(root.join("automations")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        root.join("middleware/gate.lua"),
        r#"
return harn.middleware({
  name = "gate",
  fail = "closed",
  on_tool_before = function(_, call)
    if call.tool == "shell" then return false end
  end,
})
"#,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        root.join("automations/blocked.lua"),
        r#"
harn.on("tool.blocked", { name = "blocked", rate = "10s" }, function(ctx)
  ctx:dispatch({ prompt = "review the block" })
end)
"#,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let dispatcher = DispatcherCoordinator::new(root.join("jobs"));
    if let Err(error) = dispatcher.start(std::sync::Weak::new()).await {
        panic!("{}", error.message());
    }
    let plugin = LuaPlugin::new(
        Some(root.clone()),
        Vec::new(),
        Arc::new(std::sync::RwLock::new(harn_lua::Permissions::default())),
        Arc::new(std::sync::RwLock::new(harn_lua::PolicySpec::default())),
        Arc::clone(&dispatcher),
    );
    let started = match plugin
        .start_runtime(&context("conv-user", root.clone()))
        .await
    {
        Ok(crate::turns::StartedRuntime::Replace(plugin)) => plugin,
        Ok(_) => panic!("lua plugin was not replaced"),
        Err(error) => panic!("{}", error.message),
    };
    let arguments = serde_json::json!({"command": "true"});
    let request = ToolRequest {
        name: "shell",
        arguments: &arguments,
    };
    match started.on(Hook::BeforeTool(&request)).await {
        Err(error) => assert_eq!(error.message, "lua hook rejected the tool"),
        Ok(()) => panic!("shell was allowed"),
    }
    let notice = ToolNotice {
        command_id: "turn-1",
        name: "shell",
        point: ToolPoint::Blocked,
        ok: false,
        error: "denied",
        arguments: &arguments,
        result: None,
    };
    if let Err(error) = started.on(Hook::Tool(&notice)).await {
        panic!("{}", error.message);
    }
    let jobs = match dispatcher.list().await {
        Ok(jobs) => jobs,
        Err(error) => panic!("{}", error.message()),
    };
    assert!(
        jobs.iter().any(|job| job.id.starts_with("lua-")),
        "a blocked tool did not dispatch: {jobs:?}"
    );
    plugin.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_lua_tool_is_registered_and_returns_its_value() {
    let root = dir("registered-tool");
    fs::create_dir_all(root.join("tools")).unwrap_or_else(|error| panic!("{error:?}"));
    fs::write(
        root.join("tools/note.lua"),
        r#"
harn.tool({
  name = "note",
  description = "Return the text.",
  schema = { type = "object", properties = { text = { type = "string" } } },
  run = function(_, args)
    assert(os == nil)
    return { text = args.text }
  end,
})
"#,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let dispatcher = DispatcherCoordinator::new(root.join("jobs"));
    if let Err(error) = dispatcher.start(std::sync::Weak::new()).await {
        panic!("{}", error.message());
    }
    let plugin = LuaPlugin::new(
        Some(root.clone()),
        Vec::new(),
        Arc::new(std::sync::RwLock::new(harn_lua::Permissions::default())),
        Arc::new(std::sync::RwLock::new(harn_lua::PolicySpec::default())),
        Arc::clone(&dispatcher),
    );
    let started = match plugin
        .start_runtime(&context("conv-tool", root.clone()))
        .await
    {
        Ok(crate::turns::StartedRuntime::Replace(plugin)) => plugin,
        Ok(_) => panic!("lua plugin was not replaced"),
        Err(error) => panic!("{}", error.message),
    };
    let registrations = started.tool_registrations();
    assert_eq!(registrations.len(), 1);
    let resource = registrations[0]
        .approval_resource
        .as_ref()
        .map(|project| project(&serde_json::json!({})));
    assert_eq!(resource.as_deref(), Some("lua://note"));
    let value = match registrations[0]
        .tool
        .call(serde_json::json!({ "text": "hi" }))
        .await
    {
        Ok(value) => value,
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(value["text"], "hi");
    plugin.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
