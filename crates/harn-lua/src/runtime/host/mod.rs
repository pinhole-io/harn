//! Host functions exposed as the `harn` global.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mlua::{Function, HookTriggers, Lua, Table, UserData, UserDataFields, UserDataMethods, Value};

use crate::automations::AutomationSpec;
use crate::error::LuaError;
use crate::overlay::{ConfigOverlay, SettingValue};
use crate::permissions::{Outcome, PermissionSpec, Preset, RuleSpec, parse_outcome, parse_place};
use crate::policy::{self, PolicySpec};

use super::jobs;
use super::tools::{self, LuaToolSpec};
use super::{budget_hook, cap, lua_message, run_before_tool, run_prompt, run_turn};

mod prompt;

pub(super) use prompt::{BudgetSlot, context, fail_closed, prompt_text, tool_denied};
use prompt::{
    bounded, external, hook_table, merge_settings, optional_u32, parse_preset_name, string_list,
    test_function, validate_middleware,
};

const CONFIG_KEYS: &[&str] = &[
    "listen",
    "model",
    "plugins",
    "thinking",
    "max_tool_rounds",
    "tool_loop_rounds",
    "host_bins",
    "shell_host",
    "coordination",
    "plugin_settings",
];

pub(super) struct HostSlots {
    pub(super) overlay: Arc<Mutex<ConfigOverlay>>,
    pub(super) permissions: Arc<Mutex<PermissionSpec>>,
    pub(super) automations: Arc<Mutex<Vec<AutomationSpec>>>,
    pub(super) tools: Arc<Mutex<Vec<LuaToolSpec>>>,
    pub(super) policy: Arc<Mutex<PolicySpec>>,
}

pub(super) fn install_host(
    lua: &Lua,
    slots: HostSlots,
    budget: Arc<Mutex<Option<Instant>>>,
) -> Result<(), LuaError> {
    let hook_budget = Arc::clone(&budget);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(1_000),
        move |_lua, _debug| budget_hook(&hook_budget),
    );
    let kv = lua.create_table().map_err(lua_message)?;
    lua.set_named_registry_value("harn_kv", kv)
        .map_err(lua_message)?;
    lua.set_named_registry_value("harn_kv_count", 0_i64)
        .map_err(lua_message)?;
    let job_fns = lua.create_table().map_err(lua_message)?;
    lua.set_named_registry_value("harn_job_fns", job_fns)
        .map_err(lua_message)?;
    let tool_fns = lua.create_table().map_err(lua_message)?;
    lua.set_named_registry_value("harn_tool_fns", tool_fns)
        .map_err(lua_message)?;
    lua.set_named_registry_value(
        "harn_budget",
        lua.create_userdata(BudgetSlot(Arc::clone(&budget)))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    lua.set_named_registry_value("harn_test_armed", false)
        .map_err(lua_message)?;
    lua.set_named_registry_value(
        "harn_test_results",
        lua.create_table().map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    lua.set_named_registry_value("harn_test_file", String::new())
        .map_err(lua_message)?;

    let harn = lua.create_table().map_err(lua_message)?;
    let overlay = slots.overlay;
    harn.set(
        "config",
        lua.create_function(move |_lua, spec: Table| store_config(&spec, &overlay))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let permissions = slots.permissions;
    harn.set(
        "permissions",
        lua.create_function(move |_lua, spec: Table| store_permissions(&spec, &permissions))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    harn.set(
        "middleware",
        lua.create_function(|_lua, spec: Table| {
            validate_middleware(&spec)?;
            Ok(spec)
        })
        .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let every_slot = Arc::clone(&slots.automations);
    harn.set(
        "every",
        lua.create_function(move |lua, (expr, opts, func): (String, Table, Function)| {
            jobs::store_every(lua, &expr, &opts, func, &every_slot)
        })
        .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let on_slot = slots.automations;
    harn.set(
        "on",
        lua.create_function(move |lua, (event, opts, func): (String, Table, Function)| {
            jobs::store_on(lua, &event, &opts, func, &on_slot)
        })
        .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let tool_slot = slots.tools;
    harn.set(
        "tool",
        lua.create_function(move |lua, spec: Table| {
            let func: Function = spec.get("run")?;
            tools::store_tool(lua, &spec, func, &tool_slot)
        })
        .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let role_slot = Arc::clone(&slots.policy);
    harn.set(
        "role",
        lua.create_function(move |_lua, spec: Table| policy::store_role(&spec, &role_slot))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let prompt_slot = Arc::clone(&slots.policy);
    harn.set(
        "prompt",
        lua.create_function(move |_lua, spec: Table| policy::store_prompt(&spec, &prompt_slot))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let note_slot = Arc::clone(&slots.policy);
    harn.set(
        "note",
        lua.create_function(move |_lua, spec: Table| policy::store_note(&spec, &note_slot))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    let check_slot = slots.policy;
    harn.set(
        "check",
        lua.create_function(move |_lua, spec: Table| policy::store_check(&spec, &check_slot))
            .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    harn.set("test", test_function(lua)?).map_err(lua_message)?;
    harn.set("hooks", hook_table(lua)?).map_err(lua_message)?;
    harn.set("kv", kv_table(lua)?).map_err(lua_message)?;
    harn.set(
        "log",
        lua.create_function(|_, message: String| {
            tracing::info!(target: "harn_lua", "{}", cap(&message));
            Ok(())
        })
        .map_err(lua_message)?,
    )
    .map_err(lua_message)?;
    lua.globals().set("harn", harn).map_err(lua_message)?;
    seal_lua(lua, &budget)
}

fn seal_lua(lua: &Lua, budget: &Arc<Mutex<Option<Instant>>>) -> Result<(), LuaError> {
    let hook_budget = Arc::clone(budget);
    let hook = lua
        .create_function(move |_, thread: mlua::Thread| {
            let budget = Arc::clone(&hook_budget);
            thread.set_hook(
                HookTriggers::new().every_nth_instruction(1_000),
                move |_lua, _debug| budget_hook(&budget),
            );
            Ok(())
        })
        .map_err(lua_message)?;
    lua.globals()
        .set("harn_hook_thread", hook)
        .map_err(lua_message)?;
    lua.load(
        r#"
load = nil
loadfile = nil
dofile = nil
os = nil
io = nil
debug = nil
package = nil
require = nil
local create = coroutine.create
local resume = coroutine.resume
function coroutine.create(f)
  local thread = create(f)
  harn_hook_thread(thread)
  return thread
end
function coroutine.wrap(f)
  local thread = coroutine.create(f)
  return function(...)
    local results = {resume(thread, ...)}
    if not results[1] then
      error(results[2], 2)
    end
    return table.unpack(results, 2)
  end
end
local rep = string.rep
function string.rep(text, count, sep)
  if type(count) == "number" and count > 10000 then
    error("string.rep is too large")
  end
  return rep(text, count, sep)
end
harn_hook_thread = nil
"#,
    )
    .exec()
    .map_err(lua_message)
}

fn kv_table(lua: &Lua) -> Result<Table, LuaError> {
    let table = lua.create_table().map_err(lua_message)?;
    table
        .set(
            "set",
            lua.create_function(|lua, (key, value): (String, String)| {
                if key.len() > 256
                    || value.len() > 4096
                    || key.contains('\0')
                    || value.contains('\0')
                {
                    return Err(mlua::Error::external("kv entry is too large"));
                }
                let kv: Table = lua.named_registry_value("harn_kv")?;
                let count: i64 = lua.named_registry_value("harn_kv_count")?;
                let existing: Option<String> = kv.get(key.as_str())?;
                if existing.is_none() && count >= 128 {
                    return Err(mlua::Error::external("kv is full"));
                }
                kv.set(key, value)?;
                if existing.is_none() {
                    lua.set_named_registry_value("harn_kv_count", count + 1)?;
                }
                Ok(())
            })
            .map_err(lua_message)?,
        )
        .map_err(lua_message)?;
    table
        .set(
            "get",
            lua.create_function(|lua, key: String| {
                let kv: Table = lua.named_registry_value("harn_kv")?;
                let value: Option<String> = kv.get(key)?;
                Ok(value.unwrap_or_default())
            })
            .map_err(lua_message)?,
        )
        .map_err(lua_message)?;
    Ok(table)
}

fn store_config(spec: &Table, slot: &Mutex<ConfigOverlay>) -> mlua::Result<()> {
    for pair in spec.pairs::<String, Value>() {
        let (key, _) = pair?;
        if !CONFIG_KEYS.contains(&key.as_str()) {
            return Err(mlua::Error::external(format!("unknown config key {key}")));
        }
    }
    let mut overlay = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(value) = spec.get::<Option<String>>("listen")? {
        overlay.listen = Some(bounded(value, 128, "listen")?);
    }
    if let Some(value) = spec.get::<Option<String>>("model")? {
        overlay.model = Some(bounded(value, 256, "model")?);
    }
    if let Some(list) = spec.get::<Option<Table>>("plugins")? {
        overlay.plugins = Some(string_list(&list, 32, 64, "plugin")?);
    }
    if let Some(value) = spec.get::<Option<String>>("thinking")? {
        overlay.thinking = Some(bounded(value, 16, "thinking")?);
    }
    if let Some(value) = optional_u32(spec, "max_tool_rounds")? {
        overlay.max_tool_rounds = Some(value);
    }
    if let Some(value) = optional_u32(spec, "tool_loop_rounds")? {
        overlay.tool_loop_rounds = Some(value);
    }
    if let Some(list) = spec.get::<Option<Table>>("host_bins")? {
        overlay.host_bins = Some(string_list(&list, 8, 64, "host bin")?);
    }
    if let Some(value) = spec.get::<Option<bool>>("shell_host")? {
        overlay.shell_host = Some(value);
    }
    if let Some(value) = spec.get::<Option<String>>("coordination")? {
        overlay.coordination = Some(bounded(value, 32, "coordination")?);
    }
    if let Some(table) = spec.get::<Option<Table>>("plugin_settings")? {
        merge_settings(&mut overlay.plugin_settings, &table)?;
    }
    Ok(())
}

fn store_permissions(spec: &Table, slot: &Mutex<PermissionSpec>) -> mlua::Result<()> {
    let preset = match spec.get::<Option<String>>("preset")? {
        Some(name) => parse_preset_name(&name).map_err(external)?,
        None => Preset::None,
    };
    let fallback = match spec.get::<Option<String>>("fallback")? {
        Some(value) => parse_outcome(&value).map_err(external)?,
        None => Outcome::Ask,
    };
    if fallback == Outcome::Allow {
        return Err(mlua::Error::external("fallback must be ask or deny"));
    }
    let mut rules = Vec::new();
    if let Some(list) = spec.get::<Option<Table>>("rules")? {
        for value in list.sequence_values::<Table>() {
            rules.push(read_rule(&value?)?);
        }
    }
    if rules.len() > 64 {
        return Err(mlua::Error::external("too many permission rules"));
    }
    *slot.lock().unwrap_or_else(|poison| poison.into_inner()) = PermissionSpec {
        configured: true,
        fallback,
        preset,
        rules,
    };
    Ok(())
}

fn read_rule(rule: &Table) -> mlua::Result<RuleSpec> {
    let tool: String = rule.get("tool")?;
    let decide: String = rule.get("decide")?;
    let inside: Option<String> = rule.get("inside")?;
    let outside: Option<String> = rule.get("outside")?;
    Ok(RuleSpec {
        tool,
        command: rule.get("command")?,
        resource: rule.get("resource")?,
        place: parse_place(inside.as_deref(), outside.as_deref()).map_err(external)?,
        outcome: parse_outcome(&decide).map_err(external)?,
    })
}

pub(super) struct Prompt {
    pub(super) text: String,
}
