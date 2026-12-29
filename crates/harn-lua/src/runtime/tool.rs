use super::cap_hook::{cap_field, clip_text, run_hook};
use super::*;

impl Runtime {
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

    pub(super) fn call(&self, kind: JobKind) -> Result<JobReply, LuaError> {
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

    pub(super) fn restart(&self) -> Result<(), LuaError> {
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

impl Loaded {
    pub(super) fn prepare(&self, session: &str, text: &str) -> Result<PromptEffect, LuaError> {
        run_prompt(&self.lua, &self.budget, session, text)
    }

    pub(super) fn before_tool(
        &self,
        session: &str,
        tool: &str,
        resource: &str,
    ) -> Result<UpdateEffect, LuaError> {
        run_before_tool(&self.lua, &self.budget, session, tool, resource)
    }

    pub(super) fn observe(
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

    pub(super) fn finish(
        &self,
        session: &str,
        user: &str,
        assistant: &str,
    ) -> Result<UpdateEffect, LuaError> {
        run_turn(&self.lua, &self.budget, session, user, assistant)
    }
}

pub(in super::super) fn run_prompt(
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

pub(in super::super) fn run_before_tool(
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

pub(in super::super) fn run_turn(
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

pub(super) fn is_tools(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| ext == "lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "tools")
}
