//! Turn hooks for user Lua middleware and automations.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use harn_lua::{AutomationSpec, Runtime, Schedule, When};
use serde_json::Value;
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};
use tokio_util::sync::CancellationToken;

use super::schedule::{following, initial_due, rate_open};
use crate::plugins::dispatcher::DispatchRequest;
use crate::plugins::dispatcher::{DispatcherCoordinator, now_ms};
use crate::turns::{Hook, PluginSpec, StartedRuntime, ToolPoint, TurnError, TurnPlugin, TurnRole};

mod tool;

use tool::{after_model, before_tool, log_notes, observe_tool};

pub(crate) const ID: &str = "lua";

const SPEC: PluginSpec = PluginSpec::new(
    ID,
    "Run sandboxed Lua middleware, permission rules, and automations.",
);

struct Inner {
    dir: Option<PathBuf>,
    packages: Vec<PathBuf>,
    permissions: Arc<std::sync::RwLock<harn_lua::Permissions>>,
    policy: Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
    dispatcher: Arc<DispatcherCoordinator>,
    runtime: Mutex<Option<Arc<Runtime>>>,
    started: AtomicBool,
    cancel: CancellationToken,
    rates: Mutex<HashMap<String, SystemTime>>,
}

/// One conversation's view of the shared Lua runtime.
pub(crate) struct LuaPlugin {
    inner: Arc<Inner>,
    conversation_id: String,
    owns_loop: bool,
}

impl LuaPlugin {
    pub(crate) fn new(
        dir: Option<PathBuf>,
        packages: Vec<PathBuf>,
        permissions: Arc<std::sync::RwLock<harn_lua::Permissions>>,
        policy: Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
        dispatcher: Arc<DispatcherCoordinator>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                packages,
                permissions,
                policy,
                dispatcher,
                runtime: Mutex::new(None),
                started: AtomicBool::new(false),
                cancel: CancellationToken::new(),
                rates: Mutex::new(HashMap::new()),
            }),
            conversation_id: String::new(),
            owns_loop: true,
        }
    }

    fn for_conversation(&self, conversation_id: String) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            conversation_id,
            owns_loop: false,
        }
    }
}

struct Clock {
    name: String,
    rate_secs: u64,
    schedule: Schedule,
    start: SystemTime,
    next: Option<SystemTime>,
    last: Option<SystemTime>,
}

fn sync_clocks(clocks: &mut Vec<Clock>, specs: &[AutomationSpec]) {
    let now = SystemTime::now();
    clocks.retain(|clock| {
        specs
            .iter()
            .any(|spec| spec.name == clock.name && matches!(spec.when, When::Schedule(_)))
    });
    for spec in specs {
        let When::Schedule(schedule) = &spec.when else {
            continue;
        };
        if clocks.iter().any(|clock| clock.name == spec.name) {
            continue;
        }
        clocks.push(Clock {
            name: spec.name.clone(),
            rate_secs: spec.rate_secs,
            schedule: schedule.clone(),
            start: now,
            next: initial_due(schedule, now),
            last: None,
        });
    }
}

fn lua_request(name: &str, prompt: &str) -> DispatchRequest {
    let mut id = format!("lua-{name}-{}", now_ms());
    if id.len() > 128 {
        id.truncate(128);
    }
    DispatchRequest {
        id,
        name: Some(format!("lua {name}")),
        prompt: prompt.to_string(),
        wake_at_ms: None,
        delay_ms: None,
        interval_ms: None,
        rrule: None,
        timezone: None,
        max_runs: None,
        until_ms: None,
    }
}

struct LuaTool {
    runtime: Arc<Runtime>,
    dispatcher: Arc<DispatcherCoordinator>,
    name: String,
    description: String,
    schema: Value,
}

fn lua_registration(
    runtime: Arc<Runtime>,
    dispatcher: Arc<DispatcherCoordinator>,
    spec: harn_lua::LuaToolSpec,
) -> crate::turns::PluginTool {
    let name = spec.name.clone();
    let tool = Arc::new(LuaTool {
        runtime,
        dispatcher,
        name: spec.name,
        description: spec.description,
        schema: spec.schema,
    });
    let mut registration = crate::turns::PluginTool::new(tool);
    let resource = format!("lua://{name}");
    registration.approval_resource = Some(Arc::new(move |_arguments| resource.clone()));
    registration.skip_approvals_allowed = true;
    registration.exact_unattended_rule = false;
    registration
}

#[async_trait]
impl Tool for LuaTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(self.name.clone(), self.schema.clone())
            .with_description(self.description.clone())
    }

    fn context_policy(&self) -> superglue::tools::ToolContextPolicy {
        superglue::tools::ToolContextPolicy::Inline
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let name = self.name.clone();
        let runtime = Arc::clone(&self.runtime);
        let text = match serde_json::to_string(&arguments) {
            Ok(text) => text,
            Err(_) => {
                return Err(ToolInvokeError::handler(
                    "tool arguments are invalid",
                    Some("lua".to_string()),
                ));
            }
        };
        let effect =
            match tokio::task::spawn_blocking(move || runtime.call_tool(&name, &text)).await {
                Ok(Ok(effect)) => effect,
                Ok(Err(error)) => {
                    return Err(ToolInvokeError::handler(
                        crate::fault::sanitize(&error.to_string()),
                        Some("lua".to_string()),
                    ));
                }
                Err(_) => {
                    return Err(ToolInvokeError::handler(
                        "lua tool failed",
                        Some("lua".to_string()),
                    ));
                }
            };
        if let Some(prompt) = effect.prompt {
            self.dispatch(&self.name, &prompt).await;
        }
        Ok(effect.value)
    }
}

impl LuaTool {
    async fn dispatch(&self, name: &str, prompt: &str) {
        let request = lua_request(name, prompt);
        if let Err(error) = self.dispatcher.dispatch(request).await {
            tracing::warn!(error = error.message(), "lua tool dispatch failed");
        }
    }
}

impl TurnPlugin for LuaPlugin {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tool_registrations(&self) -> Vec<crate::turns::PluginTool> {
        let Some(runtime) = self.inner.runtime() else {
            return Vec::new();
        };
        let specs = match runtime.tools() {
            Ok(specs) => specs,
            Err(error) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua tools failed"
                );
                return Vec::new();
            }
        };
        specs
            .into_iter()
            .map(|spec| {
                lua_registration(
                    Arc::clone(&runtime),
                    Arc::clone(&self.inner.dispatcher),
                    spec,
                )
            })
            .collect()
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a crate::turns::RuntimePluginContext,
    ) -> Pin<Box<dyn Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>> {
        let plugin = self.for_conversation(context.parent_id.clone());
        Box::pin(async move {
            plugin
                .inner
                .ensure()
                .await
                .map_err(|message| TurnError { message })?;
            Ok(StartedRuntime::Replace(Arc::new(plugin)))
        })
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        if self.owns_loop {
            self.inner.cancel.cancel();
        }
        Box::pin(async {})
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        let inner = Arc::clone(&self.inner);
        let session = self.conversation_id.clone();
        Box::pin(async move {
            if inner.runtime().is_none() {
                return Ok(());
            }
            match hook {
                Hook::BeforeModel(prep) => before_model(&inner, &session, prep).await,
                Hook::BeforeTool(request) => before_tool(&inner, &session, request).await,
                Hook::Tool(notice) => observe_tool(&inner, &session, notice).await,
                Hook::AfterModel(done) => after_model(&inner, &session, done).await,
                Hook::BeforeSubagentReturn(_) | Hook::Interaction(_) => Ok(()),
            }
        })
    }
}

async fn before_model(
    inner: &Inner,
    session: &str,
    prep: &mut crate::turns::TurnPrep,
) -> Result<(), TurnError> {
    inner.reload().await;
    let Some(message) = prep
        .messages
        .iter_mut()
        .rev()
        .find(|message| message.role == TurnRole::User)
    else {
        return Ok(());
    };
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let original = message.text.clone();
    let session_owned = session.to_string();
    let effect = match tokio::task::spawn_blocking(move || {
        runtime.prepare_prompt(&session_owned, &original)
    })
    .await
    {
        Ok(Ok(effect)) => effect,
        Ok(Err(error)) => {
            tracing::warn!(
                error = %crate::fault::sanitize(&error.to_string()),
                "lua prompt failed"
            );
            return Err(TurnError {
                message: "lua hook rejected the turn",
            });
        }
        Err(_) => {
            return Err(TurnError {
                message: "lua hook rejected the turn",
            });
        }
    };
    log_notes(&effect.notes);
    if effect.aborted.is_some() {
        inner.fire_event(session, "turn.failed").await;
        return Err(TurnError {
            message: "lua hook rejected the turn",
        });
    }
    if effect.changed {
        message.text = effect.text;
    }
    Ok(())
}
