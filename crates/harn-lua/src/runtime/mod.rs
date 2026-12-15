//! One Lua state on a dedicated thread.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mlua::{Function, Lua, LuaOptions, StdLib, Table, Value, VmState};

use crate::automations::{AutomationSpec, FireReport};
use crate::error::LuaError;
use crate::overlay::ConfigOverlay;
use crate::permissions::{PROMPT_BUDGET, PermissionSpec, Permissions, TOOL_BUDGET, TURN_BUDGET};

mod host;
mod jobs;
mod load;
mod tools;

pub use load::has_sources;
pub use tools::{LuaToolSpec, ToolEffect};

/// Result of a reload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reload {
    /// The files did not change.
    Same,
    /// The new files replaced the state.
    Applied,
    /// The new files failed. The previous state stays.
    Failed(String),
}

/// A note from a hook that failed open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookNote {
    /// Capped message.
    pub message: String,
}

/// Effect of `on_prompt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptEffect {
    /// Prompt text after middleware.
    pub text: String,
    /// `true` when middleware changed the text.
    pub changed: bool,
    /// Fail-open notes.
    pub notes: Vec<HookNote>,
    /// Fail-closed reason.
    pub aborted: Option<String>,
}

/// Effect of a tool or turn hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateEffect {
    /// `true` when `on_tool_before` returned false.
    pub denied: bool,
    /// Fail-open notes.
    pub notes: Vec<HookNote>,
    /// Fail-closed reason.
    pub aborted: Option<String>,
}

/// One Lua test result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LuaTestResult {
    /// `tests/<file>`.
    pub file: String,
    /// Name passed to `harn.test`.
    pub name: String,
    /// `false` when the test errors or the file has no tests.
    pub passed: bool,
    /// Capped failure text. Empty when the test passes.
    pub message: String,
}

/// Sandboxed Lua runtime.
pub struct Runtime {
    tx: Mutex<Option<Sender<Job>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    dirs: Vec<PathBuf>,
}

impl Runtime {
    /// Load one directory on a new thread.
    pub fn open(dir: PathBuf) -> Result<Self, LuaError> {
        Self::open_dirs(vec![dir])
    }

    /// Load `dirs` in order. The first directory is the user directory.
    pub fn open_dirs(dirs: Vec<PathBuf>) -> Result<Self, LuaError> {
        if dirs.is_empty() {
            return Err(LuaError::Message("no lua directory".to_string()));
        }
        let (tx, rx) = mpsc::channel();
        let ready_tx = tx.clone();
        drop(tx);
        let thread = spawn_thread(rx, dirs.clone())?;
        let runtime = Self {
            tx: Mutex::new(Some(ready_tx)),
            thread: Mutex::new(Some(thread)),
            dirs,
        };
        runtime.call(JobKind::Ping)?;
        Ok(runtime)
    }

    /// Reload when a source file changed.
    pub fn reload_if_changed(&self) -> Result<Reload, LuaError> {
        match self.call(JobKind::Reload)? {
            JobReply::Reload(outcome) => Ok(outcome),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Overlay from `harn.config`.
    pub fn config(&self) -> Result<ConfigOverlay, LuaError> {
        match self.call(JobKind::Config)? {
            JobReply::Config(overlay) => Ok(overlay),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Permission spec from `harn.permissions`.
    pub fn permission_spec(&self) -> Result<PermissionSpec, LuaError> {
        match self.call(JobKind::Permissions)? {
            JobReply::Permissions(spec) => Ok(spec),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Automations from `harn.every` and `harn.on`.
    pub fn automations(&self) -> Result<Vec<AutomationSpec>, LuaError> {
        match self.call(JobKind::Automations)? {
            JobReply::Automations(specs) => Ok(specs),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run `on_prompt`.
    pub fn prepare_prompt(&self, session: &str, text: &str) -> Result<PromptEffect, LuaError> {
        match self.call(JobKind::Prompt {
            session: session.to_string(),
            text: text.to_string(),
        })? {
            JobReply::Prompt(effect) => Ok(effect),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run `on_tool_before`.
    pub fn before_tool(
        &self,
        session: &str,
        tool: &str,
        resource: &str,
    ) -> Result<UpdateEffect, LuaError> {
        match self.call(JobKind::BeforeTool {
            session: session.to_string(),
            tool: tool.to_string(),
            resource: resource.to_string(),
        })? {
            JobReply::Update(effect) => Ok(effect),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run `on_tool_event`.
    pub fn observe_tool(
        &self,
        session: &str,
        kind: &str,
        tool: &str,
        resource: &str,
    ) -> Result<UpdateEffect, LuaError> {
        match self.call(JobKind::ToolEvent {
            session: session.to_string(),
            kind: kind.to_string(),
            tool: tool.to_string(),
            resource: resource.to_string(),
        })? {
            JobReply::Update(effect) => Ok(effect),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run `on_turn_end`.
    pub fn finish_turn(
        &self,
        session: &str,
        user: &str,
        assistant: &str,
    ) -> Result<UpdateEffect, LuaError> {
        match self.call(JobKind::Turn {
            session: session.to_string(),
            user: clip_text(user),
            assistant: clip_text(assistant),
        })? {
            JobReply::Update(effect) => Ok(effect),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Package permission spec. Unconfigured when no package called `harn.permissions`.
    pub fn package_permission_spec(&self) -> Result<PermissionSpec, LuaError> {
        match self.call(JobKind::PackagePermissions)? {
            JobReply::Permissions(spec) => Ok(spec),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// User policy spec. Empty when Lua set no role, prompt, or check.
    pub fn policy_spec(&self) -> Result<crate::PolicySpec, LuaError> {
        match self.call(JobKind::Policy)? {
            JobReply::Policy(spec) => Ok(spec),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Package policy spec.
    pub fn package_policy_spec(&self) -> Result<crate::PolicySpec, LuaError> {
        match self.call(JobKind::PackagePolicy)? {
            JobReply::Policy(spec) => Ok(spec),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// User policy merged with the package policy.
    pub fn policy(&self) -> Result<crate::PolicySpec, LuaError> {
        crate::PolicySpec::merge(self.policy_spec()?, self.package_policy_spec()?)
    }

    /// Compiled user rules tightened by the package rules.
    pub fn permissions(&self) -> Result<Permissions, LuaError> {
        Ok(Permissions::compile(&self.permission_spec()?)?
            .tighten(Permissions::compile(&self.package_permission_spec()?)?))
    }

    /// Tools from `harn.tool`.
    pub fn tools(&self) -> Result<Vec<tools::LuaToolSpec>, LuaError> {
        match self.call(JobKind::Tools)? {
            JobReply::Tools(specs) => Ok(specs),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run one Lua tool. `arguments` is a JSON object.
    pub fn call_tool(&self, name: &str, arguments: &str) -> Result<tools::ToolEffect, LuaError> {
        match self.call(JobKind::CallTool {
            name: name.to_string(),
            arguments: arguments.to_string(),
        })? {
            JobReply::Tool(effect) => Ok(effect),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run `tests/*.lua` in each directory.
    pub fn run_tests(&self) -> Result<Vec<LuaTestResult>, LuaError> {
        match self.call(JobKind::RunTests)? {
            JobReply::Tests(results) => Ok(results),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run one automation callback.
    pub fn fire_automation(&self, name: &str, event: &str) -> Result<FireReport, LuaError> {
        match self.call(JobKind::Fire {
            name: name.to_string(),
            event: event.to_string(),
        })? {
            JobReply::Fire(report) => Ok(report),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    fn call(&self, kind: JobKind) -> Result<JobReply, LuaError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        let guard = self.tx.lock().unwrap_or_else(|poison| poison.into_inner());
        let tx = guard.as_ref().ok_or(LuaError::Stopped)?;
        tx.send(Job {
            kind,
            reply: reply_tx,
        })
        .map_err(|_| LuaError::Stopped)?;
        drop(guard);
        match reply_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.restart()?;
                Err(LuaError::Message(
                    "the hook exceeded its time budget".to_string(),
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(LuaError::Stopped),
        }
    }

    fn restart(&self) -> Result<(), LuaError> {
        {
            let mut guard = self.tx.lock().unwrap_or_else(|poison| poison.into_inner());
            guard.take();
        }
        {
            let mut thread = self
                .thread
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            drop(thread.take());
        }
        let (tx, rx) = mpsc::channel();
        let thread = spawn_thread(rx, self.dirs.clone())?;
        *self.tx.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(tx);
        *self
            .thread
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(thread);
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let mut guard = self.tx.lock().unwrap_or_else(|poison| poison.into_inner());
        guard.take();
        drop(guard);
        if let Some(thread) = self
            .thread
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            let _ = thread.join();
        }
    }
}

fn spawn_thread(rx: Receiver<Job>, dirs: Vec<PathBuf>) -> Result<JoinHandle<()>, LuaError> {
    std::thread::Builder::new()
        .name("harn-lua".to_string())
        .spawn(move || thread_main(rx, dirs))
        .map_err(|source| LuaError::Io {
            path: PathBuf::from("harn-lua"),
            source,
        })
}

enum JobKind {
    Ping,
    Reload,
    Config,
    Permissions,
    Automations,
    Prompt {
        session: String,
        text: String,
    },
    BeforeTool {
        session: String,
        tool: String,
        resource: String,
    },
    ToolEvent {
        session: String,
        kind: String,
        tool: String,
        resource: String,
    },
    Turn {
        session: String,
        user: String,
        assistant: String,
    },
    Fire {
        name: String,
        event: String,
    },
    Tools,
    PackagePermissions,
    Policy,
    PackagePolicy,
    CallTool {
        name: String,
        arguments: String,
    },
    RunTests,
}

enum JobReply {
    Pong,
    Reload(Reload),
    Config(ConfigOverlay),
    Permissions(PermissionSpec),
    Automations(Vec<AutomationSpec>),
    Prompt(PromptEffect),
    Update(UpdateEffect),
    Fire(FireReport),
    Tools(Vec<tools::LuaToolSpec>),
    Policy(crate::PolicySpec),
    Tool(tools::ToolEffect),
    Tests(Vec<LuaTestResult>),
}

struct Job {
    kind: JobKind,
    reply: Sender<Result<JobReply, LuaError>>,
}

struct Engine {
    dirs: Vec<PathBuf>,
    loaded: Loaded,
}

struct Loaded {
    lua: Lua,
    budget: Arc<Mutex<Option<Instant>>>,
    overlay: ConfigOverlay,
    permissions: PermissionSpec,
    package_permissions: PermissionSpec,
    policy: crate::PolicySpec,
    package_policy: crate::PolicySpec,
    automations: Vec<AutomationSpec>,
    tools: Vec<tools::LuaToolSpec>,
    files: Vec<(PathBuf, String)>,
}

fn thread_main(rx: Receiver<Job>, dirs: Vec<PathBuf>) {
    let loaded = match Loaded::open(&dirs) {
        Ok(loaded) => loaded,
        Err(error) => {
            while let Ok(job) = rx.recv() {
                let _ = job.reply.send(Err(LuaError::Message(error.to_string())));
            }
            return;
        }
    };
    let mut engine = Engine { dirs, loaded };
    while let Ok(job) = rx.recv() {
        let reply = engine.handle(job.kind);
        let _ = job.reply.send(reply);
    }
}

impl Engine {
    fn handle(&mut self, kind: JobKind) -> Result<JobReply, LuaError> {
        match kind {
            JobKind::Ping => Ok(JobReply::Pong),
            JobKind::Reload => Ok(JobReply::Reload(self.reload())),
            JobKind::Config => Ok(JobReply::Config(self.loaded.overlay.clone())),
            JobKind::Permissions => Ok(JobReply::Permissions(self.loaded.permissions.clone())),
            JobKind::Automations => Ok(JobReply::Automations(self.loaded.automations.clone())),
            JobKind::Prompt { session, text } => {
                Ok(JobReply::Prompt(self.loaded.prepare(&session, &text)?))
            }
            JobKind::BeforeTool {
                session,
                tool,
                resource,
            } => Ok(JobReply::Update(
                self.loaded.before_tool(&session, &tool, &resource)?,
            )),
            JobKind::ToolEvent {
                session,
                kind,
                tool,
                resource,
            } => Ok(JobReply::Update(
                self.loaded.observe(&session, &kind, &tool, &resource)?,
            )),
            JobKind::Turn {
                session,
                user,
                assistant,
            } => Ok(JobReply::Update(
                self.loaded.finish(&session, &user, &assistant)?,
            )),
            JobKind::Fire { name, event } => {
                let report = with_budget(&self.loaded.budget, TURN_BUDGET, || {
                    jobs::fire(&self.loaded.lua, &name, &event)
                })?;
                Ok(JobReply::Fire(report))
            }
            JobKind::Tools => Ok(JobReply::Tools(self.loaded.tools.clone())),
            JobKind::PackagePermissions => Ok(JobReply::Permissions(
                self.loaded.package_permissions.clone(),
            )),
            JobKind::Policy => Ok(JobReply::Policy(self.loaded.policy.clone())),
            JobKind::PackagePolicy => Ok(JobReply::Policy(self.loaded.package_policy.clone())),
            JobKind::CallTool { name, arguments } => Ok(JobReply::Tool(tools::call_tool(
                &self.loaded.lua,
                &self.loaded.budget,
                &name,
                &arguments,
            )?)),
            JobKind::RunTests => Ok(JobReply::Tests(self.loaded.run_tests(&self.dirs)?)),
        }
    }

    fn reload(&mut self) -> Reload {
        let files = match read_dirs(&self.dirs) {
            Ok(files) => files,
            Err(error) => return Reload::Failed(error.to_string()),
        };
        if files == self.loaded.files {
            return Reload::Same;
        }
        match Loaded::open(&self.dirs) {
            Ok(loaded) => {
                self.loaded = loaded;
                Reload::Applied
            }
            Err(error) => Reload::Failed(error.to_string()),
        }
    }
}

fn read_dirs(dirs: &[PathBuf]) -> Result<Vec<(PathBuf, String)>, LuaError> {
    let mut files = Vec::new();
    for dir in dirs {
        if dir.is_dir() {
            files.extend(load::read_files(dir)?);
        }
    }
    Ok(files)
}

impl Loaded {
    fn open(dirs: &[PathBuf]) -> Result<Self, LuaError> {
        let libs = StdLib::COROUTINE | StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH;
        let lua = Lua::new_with(libs, LuaOptions::default()).map_err(lua_message)?;
        let budget = Arc::new(Mutex::new(None));
        let overlay_slot = Arc::new(Mutex::new(ConfigOverlay::default()));
        let permissions_slot = Arc::new(Mutex::new(PermissionSpec::default()));
        let automations_slot = Arc::new(Mutex::new(Vec::new()));
        let tools_slot = Arc::new(Mutex::new(Vec::new()));
        let policy_slot = Arc::new(Mutex::new(crate::PolicySpec::default()));
        host::install_host(
            &lua,
            host::HostSlots {
                overlay: Arc::clone(&overlay_slot),
                permissions: Arc::clone(&permissions_slot),
                automations: Arc::clone(&automations_slot),
                tools: Arc::clone(&tools_slot),
                policy: Arc::clone(&policy_slot),
            },
            Arc::clone(&budget),
        )?;
        let list = lua.create_table().map_err(lua_message)?;
        lua.set_named_registry_value("harn_middleware", list)
            .map_err(lua_message)?;
        let mut files = Vec::new();
        let mut user_permissions = PermissionSpec::default();
        let mut user_policy = crate::PolicySpec::default();
        for (index, dir) in dirs.iter().enumerate() {
            if !dir.is_dir() {
                continue;
            }
            let layer = load::read_files(dir)?;
            load_layer(&lua, &budget, &layer)?;
            files.extend(layer);
            if index == 0 && dirs.len() > 1 {
                user_permissions = permissions_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone();
                *permissions_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = PermissionSpec::default();
                user_policy = policy_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone();
                *policy_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = crate::PolicySpec::default();
            }
        }
        let package_permissions = if dirs.len() > 1 {
            permissions_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        } else {
            PermissionSpec::default()
        };
        let permissions = if dirs.len() > 1 {
            user_permissions
        } else {
            permissions_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        };
        Permissions::compile(&permissions)?;
        Permissions::compile(&package_permissions)?;
        let package_policy = if dirs.len() > 1 {
            policy_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        } else {
            crate::PolicySpec::default()
        };
        let policy = if dirs.len() > 1 {
            user_policy
        } else {
            policy_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        };
        crate::PolicySpec::merge(policy.clone(), package_policy.clone())?;
        let overlay = overlay_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let automations = automations_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let tools = tools_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        Ok(Self {
            lua,
            budget,
            overlay,
            permissions,
            package_permissions,
            policy,
            package_policy,
            automations,
            tools,
            files,
        })
    }

    fn prepare(&self, session: &str, text: &str) -> Result<PromptEffect, LuaError> {
        run_prompt(&self.lua, &self.budget, session, text)
    }

    fn before_tool(
        &self,
        session: &str,
        tool: &str,
        resource: &str,
    ) -> Result<UpdateEffect, LuaError> {
        run_before_tool(&self.lua, &self.budget, session, tool, resource)
    }

    fn observe(
        &self,
        session: &str,
        kind: &str,
        tool: &str,
        resource: &str,
    ) -> Result<UpdateEffect, LuaError> {
        let kind = cap_field(kind);
        let tool = cap_field(tool);
        let resource = cap_field(resource);
        run_hook(
            &self.lua,
            &self.budget,
            session,
            TOOL_BUDGET,
            |spec, lua| {
                let Some(function) = spec
                    .get::<Option<Function>>("on_tool_event")
                    .map_err(lua_message)?
                else {
                    return Ok(false);
                };
                let ctx = host::context(lua, session)?;
                let event = lua.create_table().map_err(lua_message)?;
                event.set("type", kind.as_str()).map_err(lua_message)?;
                event.set("tool", tool.as_str()).map_err(lua_message)?;
                event
                    .set("resource", resource.as_str())
                    .map_err(lua_message)?;
                function.call::<()>((ctx, event)).map_err(lua_message)?;
                Ok(false)
            },
        )
    }

    fn finish(&self, session: &str, user: &str, assistant: &str) -> Result<UpdateEffect, LuaError> {
        run_turn(&self.lua, &self.budget, session, user, assistant)
    }

    fn run_tests(&self, dirs: &[PathBuf]) -> Result<Vec<LuaTestResult>, LuaError> {
        sealed(&self.lua)?;
        let mut results = Vec::new();
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            for (path, text) in load::read_tests(dir)? {
                let file = path
                    .file_name()
                    .map(|name| format!("tests/{}", name.to_string_lossy()))
                    .unwrap_or_else(|| "tests/unknown.lua".to_string());
                self.lua
                    .set_named_registry_value("harn_test_file", file.clone())
                    .map_err(lua_message)?;
                self.lua
                    .set_named_registry_value("harn_test_armed", true)
                    .map_err(lua_message)?;
                let before = test_len(&self.lua)?;
                if let Err(error) = exec_file(&self.lua, &self.budget, &path, &text) {
                    results.push(LuaTestResult {
                        file: file.clone(),
                        name: file.clone(),
                        passed: false,
                        message: cap(&error.to_string()),
                    });
                }
                self.lua
                    .set_named_registry_value("harn_test_armed", false)
                    .map_err(lua_message)?;
                let found = collect_tests(&self.lua, before)?;
                if found.is_empty() && results.last().is_none_or(|item| item.file != file) {
                    results.push(LuaTestResult {
                        file: file.clone(),
                        name: file,
                        passed: false,
                        message: "file has no tests".to_string(),
                    });
                }
                results.extend(found);
                sealed(&self.lua)?;
            }
        }
        Ok(results)
    }
}

fn load_layer(
    lua: &Lua,
    budget: &Mutex<Option<Instant>>,
    files: &[(PathBuf, String)],
) -> Result<(), LuaError> {
    if let Some((path, text)) = files.iter().find(|(path, _)| path.ends_with("config.lua")) {
        exec_file(lua, budget, path, text)?;
    }
    for (path, text) in files
        .iter()
        .filter(|(path, _)| is_automation(path) || is_tools(path) || is_behavior_script(path))
    {
        exec_file(lua, budget, path, text)?;
    }
    let list: Table = lua
        .named_registry_value("harn_middleware")
        .map_err(lua_message)?;
    let mut names = Vec::new();
    for index in 1..=list.raw_len() {
        let spec: Table = list.raw_get(index).map_err(lua_message)?;
        let name: String = spec.get("name").map_err(lua_message)?;
        names.push(name);
    }
    for (path, text) in files.iter().filter(|(path, _)| is_middleware(path)) {
        let table: Table = with_budget(budget, PROMPT_BUDGET, || {
            lua.load(text)
                .set_name(path.display().to_string())
                .eval()
                .map_err(lua_message)
        })?;
        let name: String = table.get("name").map_err(lua_message)?;
        if names.iter().any(|existing| existing == &name) {
            return Err(LuaError::Message(format!("duplicate middleware {name}")));
        }
        names.push(name);
        list.raw_set(list.raw_len() + 1, table)
            .map_err(lua_message)?;
        if list.raw_len() > 64 {
            return Err(LuaError::Message("too many middleware files".to_string()));
        }
    }
    Ok(())
}

pub(super) fn run_prompt(
    lua: &Lua,
    budget: &Mutex<Option<Instant>>,
    session: &str,
    text: &str,
) -> Result<PromptEffect, LuaError> {
    let mut current = text.to_string();
    let effect = run_hook(lua, budget, session, PROMPT_BUDGET, |spec, lua| {
        let Some(function) = spec
            .get::<Option<Function>>("on_prompt")
            .map_err(lua_message)?
        else {
            return Ok(false);
        };
        let ctx = host::context(lua, session)?;
        let prompt = host::Prompt {
            text: current.clone(),
        };
        let value = function.call::<Value>((ctx, prompt)).map_err(lua_message)?;
        if let Some(next) = host::prompt_text(value)? {
            current = next;
        }
        Ok(false)
    })?;
    Ok(PromptEffect {
        changed: current != text,
        text: current,
        notes: effect.notes,
        aborted: effect.aborted,
    })
}

pub(super) fn run_before_tool(
    lua: &Lua,
    budget: &Mutex<Option<Instant>>,
    session: &str,
    tool: &str,
    resource: &str,
) -> Result<UpdateEffect, LuaError> {
    let tool = cap_field(tool);
    let resource = cap_field(resource);
    run_hook(lua, budget, session, TOOL_BUDGET, |spec, lua| {
        let Some(function) = spec
            .get::<Option<Function>>("on_tool_before")
            .map_err(lua_message)?
        else {
            return Ok(false);
        };
        let ctx = host::context(lua, session)?;
        let call = lua.create_table().map_err(lua_message)?;
        call.set("tool", tool.as_str()).map_err(lua_message)?;
        call.set("resource", resource.as_str())
            .map_err(lua_message)?;
        let value = function.call::<Value>((ctx, call)).map_err(lua_message)?;
        host::tool_denied(value)
    })
}

pub(super) fn run_turn(
    lua: &Lua,
    budget: &Mutex<Option<Instant>>,
    session: &str,
    user: &str,
    assistant: &str,
) -> Result<UpdateEffect, LuaError> {
    let user = clip_text(user);
    let assistant = clip_text(assistant);
    run_hook(lua, budget, session, TURN_BUDGET, |spec, lua| {
        let Some(function) = spec
            .get::<Option<Function>>("on_turn_end")
            .map_err(lua_message)?
        else {
            return Ok(false);
        };
        let ctx = host::context(lua, session)?;
        let turn = lua.create_table().map_err(lua_message)?;
        turn.set("user", user.as_str()).map_err(lua_message)?;
        turn.set("assistant", assistant.as_str())
            .map_err(lua_message)?;
        function.call::<()>((ctx, turn)).map_err(lua_message)?;
        Ok(false)
    })
}

fn run_hook(
    lua: &Lua,
    deadline: &Mutex<Option<Instant>>,
    session: &str,
    budget: Duration,
    mut hook: impl FnMut(&Table, &Lua) -> Result<bool, LuaError>,
) -> Result<UpdateEffect, LuaError> {
    let _ = session;
    let mut notes = Vec::new();
    let mut aborted = None;
    let mut denied = false;
    let list: Table = lua
        .named_registry_value("harn_middleware")
        .map_err(lua_message)?;
    for value in list.sequence_values::<Table>() {
        let spec = value.map_err(lua_message)?;
        let fail_closed = host::fail_closed(&spec)?;
        let result = with_budget(deadline, budget, || hook(&spec, lua));
        match result {
            Ok(true) => denied = true,
            Ok(false) => {}
            Err(error) if !fail_closed => notes.push(HookNote {
                message: cap(&error.to_string()),
            }),
            Err(error) => {
                aborted = Some(cap(&error.to_string()));
                break;
            }
        }
    }
    Ok(UpdateEffect {
        denied,
        notes,
        aborted,
    })
}

fn exec_file(
    lua: &Lua,
    budget: &Mutex<Option<Instant>>,
    path: &std::path::Path,
    text: &str,
) -> Result<(), LuaError> {
    with_budget(budget, PROMPT_BUDGET, || {
        lua.load(text)
            .set_name(path.display().to_string())
            .exec()
            .map_err(lua_message)
    })
}

fn is_behavior_script(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    (name == "prompt.lua" || name == "roles.lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|parent| parent == "behavior")
}

fn is_middleware(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| ext == "lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "middleware")
}

fn is_tools(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| ext == "lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "tools")
}

fn is_automation(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| ext == "lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "automations")
}

pub(super) fn with_budget<T>(
    budget: &Mutex<Option<Instant>>,
    limit: Duration,
    body: impl FnOnce() -> Result<T, LuaError>,
) -> Result<T, LuaError> {
    let previous = *budget.lock().unwrap_or_else(|poison| poison.into_inner());
    *budget.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(Instant::now() + limit);
    let result = body();
    *budget.lock().unwrap_or_else(|poison| poison.into_inner()) = previous;
    result
}

fn budget_hook(budget: &Mutex<Option<Instant>>) -> mlua::Result<VmState> {
    let deadline = budget.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(deadline) = *deadline
        && Instant::now() >= deadline
    {
        return Err(mlua::Error::external("the hook exceeded its time budget"));
    }
    Ok(VmState::Continue)
}

fn lua_message(error: mlua::Error) -> LuaError {
    LuaError::Message(cap(&error.to_string()))
}

pub(crate) fn cap(message: &str) -> String {
    const MAX: usize = 400;
    let mut out = String::new();
    for ch in message.chars() {
        if out.chars().count() >= MAX {
            out.push('…');
            break;
        }
        if ch.is_control() && ch != '\n' && ch != '\t' {
            continue;
        }
        out.push(ch);
    }
    out
}

fn sealed(lua: &Lua) -> Result<(), LuaError> {
    for name in ["load", "loadfile", "dofile", "os", "io", "debug", "require"] {
        let value: Value = lua.globals().get(name).map_err(lua_message)?;
        if !value.is_nil() {
            return Err(LuaError::Message(format!("sandbox escape: {name}")));
        }
    }
    Ok(())
}

fn test_len(lua: &Lua) -> Result<usize, LuaError> {
    let results: Table = lua
        .named_registry_value("harn_test_results")
        .map_err(lua_message)?;
    Ok(results.raw_len())
}

fn collect_tests(lua: &Lua, before: usize) -> Result<Vec<LuaTestResult>, LuaError> {
    let results: Table = lua
        .named_registry_value("harn_test_results")
        .map_err(lua_message)?;
    let mut out = Vec::new();
    for index in (before + 1)..=results.raw_len() {
        let row: Table = results.raw_get(index).map_err(lua_message)?;
        out.push(LuaTestResult {
            file: row.get("file").map_err(lua_message)?,
            name: row.get("name").map_err(lua_message)?,
            passed: row.get("passed").map_err(lua_message)?,
            message: row
                .get::<Option<String>>("message")
                .map_err(lua_message)?
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

fn cap_field(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars().take(512) {
        if ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

fn clip_text(value: &str) -> String {
    value.chars().take(8 * 1024).collect()
}
