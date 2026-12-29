use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::turns::{
    ClientBroker, Completer, CompleterError, CompletionRequest, ContextWindows, ModelReply,
    ModelSlots, RuntimeToolState, ToolBus, ToolSelection, TurnHubConfig, registry_from_plugins,
    registry_from_selected,
};

struct ShellOnce {
    invoked: AtomicBool,
}

impl Completer for ShellOnce {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if request
            .messages
            .iter()
            .any(|message| crate::turns::is_chooser_prompt(&message.text))
        {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { tools, lane, .. } = request;
        let first = !self.invoked.swap(true, Ordering::SeqCst);
        Box::pin(async move {
            if first {
                let _ = tools
                    .invoke("shell", serde_json::json!({"command": "echo hello"}))
                    .await;
            }
            lane.push(crate::turns::StreamPiece::Text("noted".to_string()));
            Ok(ModelReply {
                text: "noted".to_string(),
                usage: None,
            })
        })
    }
}

async fn open_for_test(workspace: PathBuf) -> Result<Session, RuntimeError> {
    let plugins: Vec<Arc<dyn crate::turns::TurnPlugin>> = vec![
        Arc::new(crate::plugins::sessions::Sessions::memory(
            workspace.to_string_lossy().as_ref(),
        )),
        Arc::new(crate::plugins::tools_core::ToolsCore::new(
            workspace.clone(),
        )),
    ];
    let mut log = crate::server::log::EventLog::new();
    log.record_ready("srv", "0.1.0")
        .map_err(|_| RuntimeError::message("the event log was not ready"))?;
    let log = Arc::new(Mutex::new(log));
    let input = Arc::new(crate::plugins::user_input::InputBroker::new());
    let bus = Arc::new(ToolBus::new(Arc::clone(&log), String::new()));
    let approval = Arc::new(
        crate::turns::ApprovalPolicy::with_rules(&workspace, Vec::new())
            .gate(Arc::clone(&input), true),
    );
    let tools = registry_from_selected(
        &plugins,
        Arc::clone(&bus),
        Arc::clone(&approval),
        ToolSelection::All,
    )
    .await
    .map_err(|error| RuntimeError::message(error.message))?;
    let unattended = registry_from_selected(
        &plugins,
        Arc::clone(&bus),
        Arc::new(
            crate::turns::ApprovalPolicy::with_rules(&workspace, Vec::new())
                .gate(Arc::clone(&input), false),
        ),
        ToolSelection::AllExcept(&["ask_user"]),
    )
    .await
    .map_err(|error| RuntimeError::message(error.message))?;
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let workflows = registry_from_plugins(&plugins, 4).map_err(RuntimeError::message)?;
    let hub = Arc::new(TurnHub::new_with_session(TurnHubConfig {
        log,
        completer: Arc::new(ShellOnce {
            invoked: AtomicBool::new(false),
        }),
        plugins,
        tools,
        unattended_tools: unattended,
        bus,
        input,
        client: Arc::new(ClientBroker::new()),
        trusted: Arc::new(AtomicBool::new(false)),
        tool_state: Arc::new(RuntimeToolState::new(
            Arc::clone(&model),
            Arc::clone(&thinking),
        )),
        pending: Vec::new(),
        slots: ModelSlots { model, thinking },
        session: None,
        conversation_id: String::new(),
        max_tool_rounds: 8,
        workflows,
        skip_approvals: false,
        context_windows: ContextWindows::new(),
        coordination: crate::config::CoordinationMode::Single,
        agents: None,
        agent: &crate::plugins::coding::HARN,
        client_prompt: String::new(),
        bind_plugin_session: true,
    }));
    Ok(Session {
        hub: Mutex::new(hub),
        state: Mutex::new(None),
        next: AtomicU64::new(1),
        workspace,
        switch: Mutex::new(()),
    })
}

#[tokio::test]
async fn an_ask_reaches_the_callback_once() -> Result<(), String> {
    let workspace = std::env::temp_dir();
    let session = open_for_test(workspace)
        .await
        .map_err(|error| error.to_string())?;
    let asks = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&asks);
    let traces = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = Arc::clone(&traces);
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        session.prompt(
            "run the command",
            move |trace| {
                record
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push(trace);
            },
            move |ask| {
                seen.fetch_add(1, Ordering::SeqCst);
                if ask.tool != "shell" {
                    return ToolAnswer::Allow;
                }
                ToolAnswer::Deny
            },
        ),
    )
    .await
    .map_err(|_| "the turn timed out".to_string())?
    .map_err(|error| error.to_string())?;
    session.shutdown().await;
    if asks.load(Ordering::SeqCst) != 1 {
        return Err(format!(
            "the callback saw {} asks",
            asks.load(Ordering::SeqCst)
        ));
    }
    if reply.text != "noted" {
        return Err(format!("assistant text was {}", reply.text));
    }
    let traces = traces
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if !traces
        .iter()
        .any(|trace| matches!(trace, TurnTrace::Tool(text) if text.contains("shell")))
    {
        return Err(format!("the tool line was missing: {traces:?}"));
    }
    if !traces
        .iter()
        .any(|trace| matches!(trace, TurnTrace::Text(text) if text.contains("noted")))
    {
        return Err("the assistant text was not traced".to_string());
    }
    Ok(())
}

#[test]
fn a_transcript_keeps_reasoning_and_a_tool() -> Result<(), String> {
    let user = v1::SessionEntry {
        id: "u".to_string(),
        parent_id: String::new(),
        body: Some(v1::session_entry::Body::User(v1::SessionUser {
            text: "run it".to_string(),
            images: Vec::new(),
        })),
        ..Default::default()
    };
    let assistant = v1::SessionEntry {
        id: "a".to_string(),
        parent_id: "u".to_string(),
        body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
            text: "done".to_string(),
            reasoning: "check the file".to_string(),
            ..Default::default()
        })),
        ..Default::default()
    };
    let tool = v1::SessionEntry {
        id: "t".to_string(),
        parent_id: "a".to_string(),
        body: Some(v1::session_entry::Body::Tool(v1::SessionTool {
            name: "shell".to_string(),
            phase: v1::ToolPhase::Call as i32,
            arguments: "echo hello".to_string(),
            ..Default::default()
        })),
        ..Default::default()
    };
    let snapshot = v1::SessionSnapshot {
        leaf_id: "t".to_string(),
        entries: vec![user, assistant, tool],
        ..Default::default()
    };
    let lines = lines_from(&snapshot);
    let kinds: Vec<_> = lines.iter().map(|line| line.kind).collect();
    if kinds
        != [
            LineKind::User,
            LineKind::Thinking,
            LineKind::Assistant,
            LineKind::Tool,
        ]
    {
        return Err(format!("kinds were {kinds:?}"));
    }
    if lines[1].text != "check the file" || !lines[3].text.contains("echo hello") {
        return Err(format!("text was {lines:?}"));
    }
    Ok(())
}

#[test]
fn unknown_plugin_settings_are_left_out() -> Result<(), String> {
    let mut settings = crate::turns::PluginSettings::new();
    settings.insert("porque".to_string(), Default::default());
    settings.insert("charlotte".to_string(), Default::default());
    let kept = known_plugin_settings(&settings, &["porque"]);
    if !kept.contains_key("porque") || kept.contains_key("charlotte") {
        return Err("settings were not filtered".to_string());
    }
    Ok(())
}

#[test]
fn the_window_does_not_start_child_agents() -> Result<(), String> {
    let plugins = window_plugins(
        &[
            "tools-core".to_string(),
            "agents".to_string(),
            "dispatcher".to_string(),
            "lua".to_string(),
            "charlotte".to_string(),
            "keel".to_string(),
        ],
        &[
            "tools-core",
            "agents",
            "dispatcher",
            "lua",
            "sessions",
            "porque",
            "keel",
        ],
    );
    let expected = ["tools-core".to_string(), "sessions".to_string()];
    if plugins != expected {
        return Err(format!("plugins were {plugins:?}"));
    }
    Ok(())
}

#[tokio::test]
async fn two_threads_and_a_bad_model_name() -> Result<(), String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let workspace =
        std::env::temp_dir().join(format!("mancer-threads-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
    let model = std::sync::Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = std::sync::Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let sessions = crate::plugins::sessions::Sessions::memory(&workspace.to_string_lossy());
    let state = crate::server::state::boot_with(
        std::sync::Arc::new(ShellOnce {
            invoked: AtomicBool::new(false),
        }),
        vec![std::sync::Arc::new(sessions)],
        model,
        thinking,
    )
    .await
    .map_err(|error| error.to_string())?;
    let hub = std::sync::Arc::clone(&state.hub);
    let session = Session {
        hub: tokio::sync::Mutex::new(hub),
        state: tokio::sync::Mutex::new(Some(state)),
        next: std::sync::atomic::AtomicU64::new(1),
        workspace: workspace.clone(),
        switch: tokio::sync::Mutex::new(()),
    };
    let created = session
        .open_thread(None)
        .await
        .map_err(|error| error.to_string())?;
    let rows = session.threads().await.map_err(|error| error.to_string())?;
    let bad = session.set_model("bad model").await;
    if session.set_model("openai:gpt-5.4").await.is_err() {
        return Err("a reasoning model was rejected".to_string());
    }
    let lowered = session.set_thinking("low").await;
    let bad_level = session.set_thinking("nope").await;
    let focused = session
        .open_thread(Some(&created.id))
        .await
        .map_err(|error| error.to_string())?;
    let removed = session
        .delete_thread(&created.id)
        .await
        .map_err(|error| error.to_string())?;
    let after = session.threads().await.map_err(|error| error.to_string())?;
    session.shutdown().await;
    let _ = std::fs::remove_dir_all(&workspace);
    if rows.len() < 2 {
        return Err(format!("thread count was {}", rows.len()));
    }
    if !rows.iter().any(|row| row.id == created.id) {
        return Err("the new thread was missing".to_string());
    }
    if after.iter().any(|row| row.id == created.id) {
        return Err("the deleted thread was still listed".to_string());
    }
    if after.len() + 1 != rows.len() {
        return Err(format!(
            "thread count went from {} to {}",
            rows.len(),
            after.len()
        ));
    }
    if removed.is_none() {
        return Err("the active thread did not switch".to_string());
    }
    if lowered.is_err() {
        return Err("a low reasoning level was rejected".to_string());
    }
    if focused.thinking != "low" {
        return Err(format!("thinking was {}", focused.thinking));
    }
    if !bad_level
        .as_ref()
        .is_err_and(|error| error.to_string().contains("invalid thinking"))
    {
        return Err("an unknown reasoning level was accepted".to_string());
    }
    match bad {
        Err(error) if error.to_string().contains("invalid model") => Ok(()),
        Err(error) => Err(error.to_string()),
        Ok(_) => Err("a bad model name was accepted".to_string()),
    }
}

#[test]
fn unknown_plugins_are_left_out() -> Result<(), String> {
    let plugins = vec!["tools-core".to_string(), "charlotte".to_string()];
    let kept = known_ids(&plugins, &["tools-core", "porque"]);
    if kept != ["tools-core".to_string()] {
        return Err(format!("plugins were {kept:?}"));
    }
    Ok(())
}

#[test]
fn snapshot_context_usage_defaults_to_zero_and_uses_active_branch_leaf() {
    let empty = v1::SessionSnapshot {
        id: "empty".to_string(),
        ..Default::default()
    };
    let initial = snapshot_context_usage(&empty, "openai:gpt-5.4");
    assert!(initial.is_some_and(|u| u.used == 0 && u.size > 0 && u.cached.is_none()));

    let branched = v1::SessionSnapshot {
        id: "branched".to_string(),
        leaf_id: "a2".to_string(),
        entries: vec![
            v1::SessionEntry {
                id: "a1".to_string(),
                parent_id: String::new(),
                timestamp: String::new(),
                body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                    text: "first".to_string(),
                    prompt_tokens: Some(4_000),
                    ..Default::default()
                })),
            },
            v1::SessionEntry {
                id: "a2".to_string(),
                parent_id: "a1".to_string(),
                timestamp: String::new(),
                body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                    text: "active".to_string(),
                    prompt_tokens: Some(9_500),
                    cached_tokens: Some(7_200),
                    ..Default::default()
                })),
            },
            v1::SessionEntry {
                id: "abandoned".to_string(),
                parent_id: "a1".to_string(),
                timestamp: String::new(),
                body: Some(v1::session_entry::Body::Assistant(v1::SessionAssistant {
                    text: "off-branch".to_string(),
                    prompt_tokens: Some(99_000),
                    ..Default::default()
                })),
            },
        ],
        ..Default::default()
    };
    let active = snapshot_context_usage(&branched, "openai:gpt-5.4");
    assert!(active.is_some_and(|u| {
        u.used == 9_500 && u.size > 9_500 && u.prompt == Some(9_500) && u.cached == Some(7_200)
    }));
}
