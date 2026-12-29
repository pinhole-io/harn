use super::*;

impl Loaded {
    pub(super) fn run_tests(&self, dirs: &[PathBuf]) -> Result<Vec<LuaTestResult>, LuaError> {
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

pub(super) fn run_hook(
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

pub(super) fn exec_file(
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

pub(super) fn is_behavior_script(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    (name == "prompt.lua" || name == "roles.lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|parent| parent == "behavior")
}

pub(super) fn is_middleware(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| ext == "lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "middleware")
}

pub(super) fn is_automation(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| ext == "lua")
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "automations")
}

pub(in super::super) fn with_budget<T>(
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

pub(super) fn budget_hook(budget: &Mutex<Option<Instant>>) -> mlua::Result<VmState> {
    let deadline = budget.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(deadline) = *deadline
        && Instant::now() >= deadline
    {
        return Err(mlua::Error::external("the hook exceeded its time budget"));
    }
    Ok(VmState::Continue)
}

pub(super) fn lua_message(error: mlua::Error) -> LuaError {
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

pub(super) fn sealed(lua: &Lua) -> Result<(), LuaError> {
    for name in ["load", "loadfile", "dofile", "os", "io", "debug", "require"] {
        let value: Value = lua.globals().get(name).map_err(lua_message)?;
        if !value.is_nil() {
            return Err(LuaError::Message(format!("sandbox escape: {name}")));
        }
    }
    Ok(())
}

pub(super) fn test_len(lua: &Lua) -> Result<usize, LuaError> {
    let results: Table = lua
        .named_registry_value("harn_test_results")
        .map_err(lua_message)?;
    Ok(results.raw_len())
}

pub(super) fn collect_tests(lua: &Lua, before: usize) -> Result<Vec<LuaTestResult>, LuaError> {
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

pub(super) fn cap_field(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars().take(512) {
        if ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

pub(super) fn clip_text(value: &str) -> String {
    value.chars().take(8 * 1024).collect()
}
