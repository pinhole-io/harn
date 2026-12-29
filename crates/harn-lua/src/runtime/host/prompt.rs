use super::*;

pub(super) fn parse_preset_name(name: &str) -> Result<Preset, LuaError> {
    match name {
        "strict" => Ok(Preset::Strict),
        "balanced" => Ok(Preset::Balanced),
        "trusting" => Ok(Preset::Trusting),
        other => Err(LuaError::Message(format!("unknown preset {other}"))),
    }
}

pub(super) fn validate_middleware(spec: &Table) -> mlua::Result<()> {
    let name: String = spec.get("name")?;
    if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        return Err(mlua::Error::external("invalid middleware name"));
    }
    let fail: String = spec.get("fail")?;
    if fail != "open" && fail != "closed" {
        return Err(mlua::Error::external("fail must be open or closed"));
    }
    Ok(())
}

pub(super) fn merge_settings(
    dest: &mut BTreeMap<String, BTreeMap<String, SettingValue>>,
    table: &Table,
) -> mlua::Result<()> {
    for pair in table.pairs::<String, Table>() {
        let (plugin, values) = pair?;
        let plugin = bounded(plugin, 64, "plugin id")?;
        let mut stored = dest.remove(&plugin).unwrap_or_default();
        for item in values.pairs::<String, Value>() {
            let (key, value) = item?;
            let key = bounded(key, 64, "setting")?;
            stored.insert(key, setting_value(value)?);
        }
        dest.insert(plugin, stored);
    }
    if dest.len() > 32 {
        return Err(mlua::Error::external("too many plugin settings"));
    }
    Ok(())
}

pub(super) fn setting_value(value: Value) -> mlua::Result<SettingValue> {
    match value {
        Value::Boolean(value) => Ok(SettingValue::Bool(value)),
        Value::Integer(value) => Ok(SettingValue::Int(value)),
        Value::String(text) => Ok(SettingValue::Text(bounded(
            text.to_str()?.to_string(),
            512,
            "setting",
        )?)),
        _ => Err(mlua::Error::external("invalid plugin setting")),
    }
}

pub(super) fn string_list(
    list: &Table,
    max: usize,
    item_max: usize,
    label: &str,
) -> mlua::Result<Vec<String>> {
    let mut out = Vec::new();
    for value in list.sequence_values::<String>() {
        out.push(bounded(value?, item_max, label)?);
        if out.len() > max {
            return Err(mlua::Error::external(format!("too many {label} values")));
        }
    }
    Ok(out)
}

pub(super) fn optional_u32(spec: &Table, key: &str) -> mlua::Result<Option<u32>> {
    match spec.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Integer(value) => {
            let value = u32::try_from(value)
                .map_err(|_| mlua::Error::external(format!("invalid {key}")))?;
            Ok(Some(value))
        }
        _ => Err(mlua::Error::external(format!("invalid {key}"))),
    }
}

pub(super) fn bounded(text: String, max: usize, label: &str) -> mlua::Result<String> {
    if text.len() > max || text.contains('\0') || text.chars().any(char::is_control) {
        return Err(mlua::Error::external(format!("invalid {label}")));
    }
    Ok(text)
}

pub(super) fn external(error: impl ToString) -> mlua::Error {
    mlua::Error::external(error.to_string())
}

pub(in super::super) fn context(lua: &Lua, session: &str) -> Result<Table, LuaError> {
    let ctx = lua.create_table().map_err(lua_message)?;
    ctx.set("session", session).map_err(lua_message)?;
    Ok(ctx)
}

pub(in super::super) fn fail_closed(spec: &Table) -> Result<bool, LuaError> {
    let fail: String = spec.get("fail").map_err(lua_message)?;
    match fail.as_str() {
        "open" => Ok(false),
        "closed" => Ok(true),
        other => Err(LuaError::Message(format!(
            "fail must be open or closed, got {other}"
        ))),
    }
}

pub(in super::super) fn prompt_text(value: Value) -> Result<Option<String>, LuaError> {
    match value {
        Value::Nil => Ok(None),
        Value::String(text) => Ok(Some(bound_prompt(
            text.to_str().map_err(lua_message)?.to_string(),
        )?)),
        Value::UserData(data) => {
            let prompt = data.borrow::<Prompt>().map_err(lua_message)?;
            Ok(Some(prompt.text.clone()))
        }
        _ => Err(LuaError::Message(
            "on_prompt must return a prompt or a string".to_string(),
        )),
    }
}

pub(super) fn bound_prompt(text: String) -> Result<String, LuaError> {
    if text.len() > 64 * 1024 || text.contains('\0') {
        return Err(LuaError::Message("prompt text is invalid".to_string()));
    }
    Ok(text)
}

impl UserData for Prompt {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("prepend", |_lua, this, prefix: String| {
            if prefix.len() > 8 * 1024 {
                return Err(mlua::Error::external("prefix is too large"));
            }
            Ok(Prompt {
                text: format!("{prefix}{}", this.text),
            })
        });
    }

    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("text", |_lua, this| Ok(this.text.clone()));
    }
}

pub(in super::super) struct BudgetSlot(pub(in super::super) Arc<Mutex<Option<Instant>>>);

impl UserData for BudgetSlot {}

pub(in super::super) fn budget_of(lua: &Lua) -> Result<Arc<Mutex<Option<Instant>>>, LuaError> {
    let slot: mlua::AnyUserData = lua
        .named_registry_value("harn_budget")
        .map_err(lua_message)?;
    let slot = slot.borrow::<BudgetSlot>().map_err(lua_message)?;
    Ok(Arc::clone(&slot.0))
}

pub(super) fn test_function(lua: &Lua) -> Result<Function, LuaError> {
    lua.create_function(|lua, (name, func): (String, Function)| {
        if name.is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
            return Err(mlua::Error::external("invalid test name"));
        }
        let armed: bool = lua.named_registry_value("harn_test_armed")?;
        if !armed {
            return Err(mlua::Error::external("harn.test runs from harn lua test"));
        }
        let budget = budget_of(lua).map_err(|error| mlua::Error::external(error.to_string()))?;
        let result = super::super::with_budget(&budget, crate::PROMPT_BUDGET, || {
            func.call::<()>(()).map_err(lua_message)
        });
        let file: String = lua.named_registry_value("harn_test_file")?;
        let results: Table = lua.named_registry_value("harn_test_results")?;
        if results.raw_len() >= 128 {
            return Err(mlua::Error::external("too many tests"));
        }
        let row = lua.create_table()?;
        row.set("file", file)?;
        row.set("name", name)?;
        match result {
            Ok(()) => row.set("passed", true)?,
            Err(error) => {
                row.set("passed", false)?;
                row.set("message", cap(&error.to_string()))?;
            }
        }
        results.raw_set(results.raw_len() + 1, row)?;
        Ok(())
    })
    .map_err(lua_message)
}

pub(super) fn hook_table(lua: &Lua) -> Result<Table, LuaError> {
    let table = lua.create_table().map_err(lua_message)?;
    table
        .set(
            "prompt",
            lua.create_function(|lua, (session, text): (String, String)| {
                let budget = budget_of(lua).map_err(external)?;
                let effect = run_prompt(lua, &budget, &session, &text).map_err(external)?;
                let row = lua.create_table()?;
                row.set("text", effect.text)?;
                row.set("changed", effect.changed)?;
                row.set("aborted", effect.aborted.unwrap_or_default())?;
                Ok(row)
            })
            .map_err(lua_message)?,
        )
        .map_err(lua_message)?;
    table
        .set(
            "before_tool",
            lua.create_function(|lua, (session, tool, resource): (String, String, String)| {
                let budget = budget_of(lua).map_err(external)?;
                let effect =
                    run_before_tool(lua, &budget, &session, &tool, &resource).map_err(external)?;
                let row = lua.create_table()?;
                row.set("denied", effect.denied)?;
                row.set("aborted", effect.aborted.unwrap_or_default())?;
                Ok(row)
            })
            .map_err(lua_message)?,
        )
        .map_err(lua_message)?;
    table
        .set(
            "turn",
            lua.create_function(
                |lua, (session, user, assistant): (String, String, String)| {
                    let budget = budget_of(lua).map_err(external)?;
                    let effect =
                        run_turn(lua, &budget, &session, &user, &assistant).map_err(external)?;
                    let row = lua.create_table()?;
                    row.set("aborted", effect.aborted.unwrap_or_default())?;
                    Ok(row)
                },
            )
            .map_err(lua_message)?,
        )
        .map_err(lua_message)?;
    table
        .set(
            "call",
            lua.create_function(|lua, (name, args): (String, Table)| {
                let budget = budget_of(lua).map_err(external)?;
                let arguments = tools::arguments_of(&args).map_err(external)?;
                let effect = tools::call_tool(lua, &budget, &name, &arguments).map_err(external)?;
                tools::value_to_lua(lua, &effect.value).map_err(external)
            })
            .map_err(lua_message)?,
        )
        .map_err(lua_message)?;
    Ok(table)
}

/// `true` when `on_tool_before` denies the call.
pub(in super::super) fn tool_denied(value: Value) -> Result<bool, LuaError> {
    match value {
        Value::Nil | Value::Boolean(true) => Ok(false),
        Value::Boolean(false) => Ok(true),
        _ => Err(LuaError::Message(
            "on_tool_before must return nil or a boolean".to_string(),
        )),
    }
}
