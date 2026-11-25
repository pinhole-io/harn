//! Small tools registered by `harn.tool`.

use std::sync::Mutex;

use mlua::{Function, Lua, Table, UserData, UserDataMethods, Value};
use serde_json::{Map, Value as Json};

use crate::error::LuaError;

const MAX_TOOLS: usize = 32;
const MAX_SCHEMA_BYTES: usize = 4 * 1024;
const MAX_RESULT_BYTES: usize = 8 * 1024;
const MAX_DEPTH: usize = 6;

const ENGINE_TOOLS: &[&str] = &[
    "read",
    "write",
    "apply_patch",
    "delete",
    "ls",
    "grep",
    "shell",
    "fetch",
    "process_start",
    "process_list",
    "process_stop",
    "process_restart",
    "process_status",
    "ask_user",
    "skill",
    "agents",
    "dispatch",
    "schedules",
    "web_search",
    "agentic_crawl",
    "manage_worktrees",
];

/// One Lua tool the host can call.
#[derive(Clone, Debug, PartialEq)]
pub struct LuaToolSpec {
    /// Tool name shown to the model.
    pub name: String,
    /// One short sentence.
    pub description: String,
    /// Bounded JSON schema for the arguments.
    pub schema: Json,
}

/// Result of one Lua tool call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolEffect {
    /// JSON result. Capped at 8 KiB.
    pub value: Json,
    /// Prompt from `ctx:dispatch`, when the tool recorded one.
    pub prompt: Option<String>,
}

struct ToolCtx {
    prompt: Mutex<Option<String>>,
}

impl UserData for ToolCtx {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("dispatch", |_lua, this, spec: Table| {
            if this
                .prompt
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_some()
            {
                return Err(mlua::Error::external("a tool records one dispatch"));
            }
            let prompt: String = spec.get("prompt")?;
            if prompt.is_empty() || prompt.len() > 16 * 1024 || prompt.contains('\0') {
                return Err(mlua::Error::external("invalid dispatch prompt"));
            }
            *this
                .prompt
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(prompt);
            Ok(())
        });
    }
}

pub(super) fn store_tool(
    lua: &Lua,
    spec: &Table,
    func: Function,
    slot: &Mutex<Vec<LuaToolSpec>>,
) -> mlua::Result<()> {
    let name: String = spec.get("name")?;
    if !valid_tool_name(&name) {
        return Err(mlua::Error::external("invalid tool name"));
    }
    if ENGINE_TOOLS.contains(&name.as_str()) {
        return Err(mlua::Error::external("tool name belongs to an engine"));
    }
    let description: String = spec.get("description")?;
    if description.is_empty()
        || description.len() > 200
        || description.chars().any(char::is_control)
    {
        return Err(mlua::Error::external("invalid tool description"));
    }
    let schema_table: Table = spec.get("schema")?;
    let schema = table_json(&schema_table, 0)?;
    if schema.get("type").and_then(Json::as_str) != Some("object") {
        return Err(mlua::Error::external("tool schema type must be object"));
    }
    let encoded = serde_json::to_string(&schema)
        .map_err(|_| mlua::Error::external("tool schema is invalid"))?;
    if encoded.len() > MAX_SCHEMA_BYTES {
        return Err(mlua::Error::external("tool schema is too large"));
    }
    let mut slot = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if slot.len() >= MAX_TOOLS {
        return Err(mlua::Error::external("too many tools"));
    }
    if slot.iter().any(|current| current.name == name) {
        return Err(mlua::Error::external(format!("duplicate tool {name}")));
    }
    let funcs: Table = lua.named_registry_value("harn_tool_fns")?;
    funcs.set(name.clone(), func)?;
    slot.push(LuaToolSpec {
        name,
        description,
        schema,
    });
    Ok(())
}

pub(super) fn arguments_of(table: &Table) -> Result<String, LuaError> {
    let value = table_json(table, 0).map_err(lua_message)?;
    let text = serde_json::to_string(&value)
        .map_err(|_| LuaError::Message("tool arguments are invalid".to_string()))?;
    if text.len() > MAX_RESULT_BYTES {
        return Err(LuaError::Message(
            "tool arguments are too large".to_string(),
        ));
    }
    Ok(text)
}

pub(super) fn value_to_lua(lua: &Lua, value: &Json) -> Result<Value, LuaError> {
    json_table(lua, value, 0).map_err(lua_message)
}

pub(super) fn call_tool(
    lua: &Lua,
    budget: &Mutex<Option<std::time::Instant>>,
    name: &str,
    arguments: &str,
) -> Result<ToolEffect, LuaError> {
    let funcs: Table = lua
        .named_registry_value("harn_tool_fns")
        .map_err(lua_message)?;
    let func: Function = funcs
        .get(name)
        .map_err(|_| LuaError::Message(format!("tool function {name} is missing")))?;
    let parsed: Json = serde_json::from_str(arguments)
        .map_err(|_| LuaError::Message("tool arguments are invalid".to_string()))?;
    if parsed.to_string().len() > MAX_RESULT_BYTES {
        return Err(LuaError::Message(
            "tool arguments are too large".to_string(),
        ));
    }
    let args = json_table(lua, &parsed, 0).map_err(lua_message)?;
    let state = lua
        .create_userdata(ToolCtx {
            prompt: Mutex::new(None),
        })
        .map_err(lua_message)?;
    let value = super::with_budget(budget, crate::TOOL_BUDGET, || {
        func.call::<Value>((state.clone(), args))
            .map_err(lua_message)
    })?;
    let state = state.borrow::<ToolCtx>().map_err(lua_message)?;
    let prompt = state
        .prompt
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    let value = lua_json(value).map_err(lua_message)?;
    let encoded = serde_json::to_string(&value)
        .map_err(|_| LuaError::Message("tool result is invalid".to_string()))?;
    if encoded.len() > MAX_RESULT_BYTES {
        return Err(LuaError::Message("tool result is too large".to_string()));
    }
    Ok(ToolEffect { value, prompt })
}

fn valid_tool_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && name.len() <= 64
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

fn table_json(table: &Table, depth: usize) -> mlua::Result<Json> {
    if depth > MAX_DEPTH {
        return Err(mlua::Error::external("tool schema is too deep"));
    }
    if table.raw_len() > 0 && table.clone().pairs::<Value, Value>().next().is_some() {
        let mut list = Vec::new();
        for value in table.clone().sequence_values::<Value>() {
            list.push(value_json(value?, depth + 1)?);
            if list.len() > 64 {
                return Err(mlua::Error::external("tool schema is too large"));
            }
        }
        return Ok(Json::Array(list));
    }
    let mut map = Map::new();
    for pair in table.clone().pairs::<String, Value>() {
        let (key, value) = pair?;
        if key.len() > 64 || map.len() >= 64 {
            return Err(mlua::Error::external("tool schema is too large"));
        }
        map.insert(key, value_json(value, depth + 1)?);
    }
    Ok(Json::Object(map))
}

fn value_json(value: Value, depth: usize) -> mlua::Result<Json> {
    match value {
        Value::Nil => Ok(Json::Null),
        Value::Boolean(value) => Ok(Json::Bool(value)),
        Value::Integer(value) => Ok(Json::from(value)),
        Value::Number(value) => serde_json::Number::from_f64(value)
            .map(Json::Number)
            .ok_or_else(|| mlua::Error::external("tool schema number is invalid")),
        Value::String(text) => {
            let text = text
                .to_str()
                .map_err(|_| mlua::Error::external("tool schema string is invalid"))?;
            if text.len() > 512 {
                return Err(mlua::Error::external("tool schema string is too long"));
            }
            Ok(Json::String(text.to_string()))
        }
        Value::Table(table) => table_json(&table, depth),
        _ => Err(mlua::Error::external(
            "tool schema holds a string, number, boolean, or table",
        )),
    }
}

fn json_table(lua: &Lua, value: &Json, depth: usize) -> mlua::Result<Value> {
    if depth > MAX_DEPTH {
        return Err(mlua::Error::external("tool arguments are too deep"));
    }
    match value {
        Json::Null => Ok(Value::Nil),
        Json::Bool(value) => Ok(Value::Boolean(*value)),
        Json::Number(value) => {
            if let Some(value) = value.as_i64() {
                Ok(Value::Integer(value))
            } else if let Some(value) = value.as_f64() {
                Ok(Value::Number(value))
            } else {
                Err(mlua::Error::external("tool argument number is invalid"))
            }
        }
        Json::String(value) => Ok(Value::String(lua.create_string(value)?)),
        Json::Array(values) => {
            let table = lua.create_table()?;
            for (index, value) in values.iter().enumerate() {
                table.raw_set(index + 1, json_table(lua, value, depth + 1)?)?;
            }
            Ok(Value::Table(table))
        }
        Json::Object(map) => {
            let table = lua.create_table()?;
            for (key, value) in map {
                table.set(key.as_str(), json_table(lua, value, depth + 1)?)?;
            }
            Ok(Value::Table(table))
        }
    }
}

fn lua_json(value: Value) -> mlua::Result<Json> {
    match value {
        Value::Nil => Ok(Json::Object(Map::new())),
        Value::Boolean(value) => Ok(Json::Bool(value)),
        Value::Integer(value) => Ok(Json::from(value)),
        Value::Number(value) => serde_json::Number::from_f64(value)
            .map(Json::Number)
            .ok_or_else(|| mlua::Error::external("tool result number is invalid")),
        Value::String(text) => Ok(Json::String(
            text.to_str()
                .map_err(|_| mlua::Error::external("tool result string is invalid"))?
                .to_string(),
        )),
        Value::Table(table) => table_json(&table, 0),
        _ => Err(mlua::Error::external(
            "a tool returns a string, number, boolean, or table",
        )),
    }
}

fn lua_message(error: mlua::Error) -> LuaError {
    LuaError::Message(super::cap(&error.to_string()))
}
