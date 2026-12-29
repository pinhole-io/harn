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

impl Inner {
    async fn ensure(self: &Arc<Self>) -> Result<(), &'static str> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let dirs = self.lua_dirs();
        if !dirs.iter().any(|dir| harn_lua::has_sources(dir)) {
            return Ok(());
        }
        let opened = match tokio::task::spawn_blocking(move || Runtime::open_dirs(dirs)).await {
            Ok(opened) => opened,
            Err(_) => {
                self.started.store(false, Ordering::Release);
                return Err("lua config is invalid");
            }
        };
        let runtime = match opened {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua config failed"
                );
                self.started.store(false, Ordering::Release);
                return Err("lua config is invalid");
            }
        };
        if let Ok(permissions) = runtime.permissions() {
            *self
                .permissions
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = permissions;
        }
        if let Ok(policy) = runtime.policy() {
            *self
                .policy
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = policy;
        }
        let runtime = Arc::new(runtime);
        *self
            .runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::clone(&runtime));
        self.spawn_loop(runtime);
        Ok(())
    }

    fn lua_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        match &self.dir {
            Some(dir) => dirs.push(dir.clone()),
            None if !self.packages.is_empty() => dirs.push(PathBuf::new()),
            None => {}
        }
        dirs.extend(self.packages.iter().cloned());
        dirs
    }

    fn runtime(&self) -> Option<Arc<Runtime>> {
        self.runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    async fn reload(&self) {
        let Some(runtime) = self.runtime() else {
            return;
        };
        let permissions = Arc::clone(&self.permissions);
        let policy = Arc::clone(&self.policy);
        let reloaded = tokio::task::spawn_blocking(move || {
            let outcome = runtime.reload_if_changed()?;
            let next = match outcome {
                harn_lua::Reload::Failed(_) => None,
                harn_lua::Reload::Same | harn_lua::Reload::Applied => {
                    Some((runtime.permissions()?, runtime.policy()?))
                }
            };
            Ok::<_, harn_lua::LuaError>((outcome, next))
        })
        .await;
        let Ok(Ok((outcome, next))) = reloaded else {
            tracing::warn!("lua reload failed");
            return;
        };
        if let harn_lua::Reload::Failed(message) = outcome {
            tracing::warn!(
                error = %crate::fault::sanitize(&message),
                "lua reload kept the previous files"
            );
            return;
        }
        if let Some((next_permissions, next_policy)) = next {
            *permissions
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = next_permissions;
            *policy.write().unwrap_or_else(|poison| poison.into_inner()) = next_policy;
        }
    }

    fn suppressed(&self, conversation_id: &str) -> bool {
        !conversation_id.is_empty() && self.dispatcher.lua_conversation(conversation_id)
    }

    async fn fire_event(&self, conversation_id: &str, event: &str) {
        if self.suppressed(conversation_id) {
            return;
        }
        let Some(runtime) = self.runtime() else {
            return;
        };
        let specs = match runtime.automations() {
            Ok(specs) => specs,
            Err(error) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua automations failed"
                );
                return;
            }
        };
        for spec in specs {
            let When::Event(name) = &spec.when else {
                continue;
            };
            if name != event || !self.take_rate(&spec.name, spec.rate_secs) {
                continue;
            }
            self.fire_and_dispatch(Arc::clone(&runtime), &spec, event)
                .await;
        }
    }

    async fn fire_and_dispatch(&self, runtime: Arc<Runtime>, spec: &AutomationSpec, event: &str) {
        let name = spec.name.clone();
        let event_name = event.to_string();
        let report =
            tokio::task::spawn_blocking(move || runtime.fire_automation(&name, &event_name)).await;
        let prompt = match report {
            Ok(Ok(report)) => report.prompt,
            Ok(Err(error)) => {
                tracing::warn!(
                    error = %crate::fault::sanitize(&error.to_string()),
                    "lua automation failed"
                );
                return;
            }
            Err(_) => return,
        };
        if prompt.is_empty() {
            return;
        }
        self.dispatch(&spec.name, &prompt).await;
    }

    async fn dispatch(&self, name: &str, prompt: &str) {
        let request = lua_request(name, prompt);
        if let Err(error) = self.dispatcher.dispatch(request).await {
            tracing::warn!(error = error.message(), "lua dispatch failed");
        }
    }

    fn take_rate(&self, name: &str, rate_secs: u64) -> bool {
        let mut rates = self
            .rates
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = SystemTime::now();
        if !rate_open(rates.get(name).copied(), rate_secs, now) {
            return false;
        }
        rates.insert(name.to_string(), now);
        true
    }

    fn spawn_loop(self: &Arc<Self>, runtime: Arc<Runtime>) {
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let mut clocks = Vec::new();
            loop {
                tokio::select! {
                    () = inner.cancel.cancelled() => return,
                    () = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                }
                let specs = match runtime.automations() {
                    Ok(specs) => specs,
                    Err(_) => continue,
                };
                sync_clocks(&mut clocks, &specs);
                let now = SystemTime::now();
                for clock in &mut clocks {
                    let Some(due) = clock.next else {
                        continue;
                    };
                    if due > now {
                        continue;
                    }
                    if rate_open(clock.last, clock.rate_secs, now) {
                        clock.last = Some(now);
                        let task = Arc::clone(&runtime);
                        let name = clock.name.clone();
                        let report =
                            tokio::task::spawn_blocking(move || task.fire_automation(&name, ""))
                                .await;
                        if let Ok(Ok(report)) = report
                            && !report.prompt.is_empty()
                        {
                            inner.dispatch(&clock.name, &report.prompt).await;
                        }
                    }
                    clock.next = following(&clock.schedule, clock.start, now);
                }
            }
        });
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

async fn before_tool(
    inner: &Inner,
    session: &str,
    request: &crate::turns::ToolRequest<'_>,
) -> Result<(), TurnError> {
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let tool = request.name.to_string();
    let resource = tool_resource(request.name, request.arguments);
    let session_owned = session.to_string();
    let effect = match tokio::task::spawn_blocking(move || {
        runtime.before_tool(&session_owned, &tool, &resource)
    })
    .await
    {
        Ok(Ok(effect)) => effect,
        Ok(Err(_)) | Err(_) => {
            return Err(TurnError {
                message: "lua hook rejected the tool",
            });
        }
    };
    log_notes(&effect.notes);
    if effect.aborted.is_some() {
        return Err(TurnError {
            message: "lua hook rejected the tool",
        });
    }
    if effect.denied {
        return Err(TurnError {
            message: "lua hook rejected the tool",
        });
    }
    Ok(())
}

async fn observe_tool(
    inner: &Inner,
    session: &str,
    notice: &crate::turns::ToolNotice<'_>,
) -> Result<(), TurnError> {
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let kind = match notice.point {
        ToolPoint::Call => "call",
        ToolPoint::Result => "result",
        ToolPoint::Blocked => "blocked",
    };
    let tool = notice.name.to_string();
    let resource = tool_resource(notice.name, notice.arguments);
    let kind_owned = kind.to_string();
    let session_owned = session.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        runtime.observe_tool(&session_owned, &kind_owned, &tool, &resource)
    })
    .await;
    if notice.point == ToolPoint::Blocked {
        inner.fire_event(session, "tool.blocked").await;
    }
    Ok(())
}

async fn after_model(
    inner: &Inner,
    session: &str,
    done: &crate::turns::TurnDone,
) -> Result<(), TurnError> {
    let Some(runtime) = inner.runtime() else {
        return Ok(());
    };
    let user = done.user_text.to_string();
    let assistant = done.assistant_text.to_string();
    let session_owned = session.to_string();
    let effect = match tokio::task::spawn_blocking(move || {
        runtime.finish_turn(&session_owned, &user, &assistant)
    })
    .await
    {
        Ok(Ok(effect)) => effect,
        _ => {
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
    inner.fire_event(session, "turn.completed").await;
    Ok(())
}

fn log_notes(notes: &[harn_lua::HookNote]) {
    for note in notes {
        tracing::warn!(
            error = %crate::fault::sanitize(&note.message),
            "lua hook failed open"
        );
    }
}

fn tool_resource(tool: &str, arguments: &serde_json::Value) -> String {
    if let Some(path) = arguments.get("path").and_then(serde_json::Value::as_str) {
        return bound(path);
    }
    if matches!(tool, "shell" | "process_start" | "process_restart")
        && let Some(command) = arguments.get("command").and_then(serde_json::Value::as_str)
    {
        return bound(&format!("command://{command}"));
    }
    if tool == "fetch"
        && let Some(url) = arguments.get("url").and_then(serde_json::Value::as_str)
    {
        return bound(url);
    }
    "tool://default".to_string()
}

fn bound(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(512)
        .collect()
}
