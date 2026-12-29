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

mod cap_hook;
mod changed;
mod tool;

pub(crate) use cap_hook::cap;
pub(super) use cap_hook::with_budget;
use cap_hook::{
    budget_hook, exec_file, is_automation, is_behavior_script, is_middleware, lua_message,
};
use tool::is_tools;
pub(super) use tool::{run_before_tool, run_prompt, run_turn};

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
