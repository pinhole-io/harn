//! Store and fire `harn.every` and `harn.on` callbacks.

use std::sync::Mutex;

use mlua::{Function, Lua, Table, UserData, UserDataMethods, Value};

use crate::automations::{
    AutomationSpec, FireReport, Schedule, When, parse_rate, parse_schedule, valid_event,
    valid_name, valid_timezone,
};
use crate::error::LuaError;

const MAX_JOBS: usize = 64;
const MAX_PROMPT: usize = 16 * 1024;

struct FireState {
    prompt: Mutex<Option<String>>,
}

impl UserData for FireState {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("dispatch", |_lua, this, spec: Table| {
            if this
                .prompt
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_some()
            {
                return Err(mlua::Error::external("a job records one dispatch"));
            }
            let prompt: String = spec.get("prompt")?;
            if prompt.is_empty() || prompt.len() > MAX_PROMPT || prompt.contains('\0') {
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

pub(super) fn store_every(
    lua: &Lua,
    expr: &str,
    opts: &Table,
    func: Function,
    slot: &Mutex<Vec<AutomationSpec>>,
) -> mlua::Result<()> {
    let schedule = parse_schedule(expr).map_err(external)?;
    let schedule = apply_timezone(schedule, opts)?;
    let name = required_name(opts)?;
    let rate_secs = rate_of(opts)?;
    push(
        lua,
        slot,
        AutomationSpec {
            name,
            rate_secs,
            when: When::Schedule(schedule),
        },
        func,
    )
}

pub(super) fn store_on(
    lua: &Lua,
    event: &str,
    opts: &Table,
    func: Function,
    slot: &Mutex<Vec<AutomationSpec>>,
) -> mlua::Result<()> {
    if !valid_event(event) {
        return Err(mlua::Error::external(
            "on accepts turn.completed, turn.failed, or tool.blocked",
        ));
    }
    let name = required_name(opts)?;
    let rate_secs = rate_of(opts)?;
    push(
        lua,
        slot,
        AutomationSpec {
            name,
            rate_secs,
            when: When::Event(event.to_string()),
        },
        func,
    )
}

pub(super) fn fire(lua: &Lua, name: &str, event: &str) -> Result<FireReport, LuaError> {
    let funcs: Table = lua
        .named_registry_value("harn_job_fns")
        .map_err(lua_message)?;
    let func: Function = funcs
        .get(name)
        .map_err(|_| LuaError::Message(format!("job function {name} is missing")))?;
    let state = lua
        .create_userdata(FireState {
            prompt: Mutex::new(None),
        })
        .map_err(lua_message)?;
    let payload = lua.create_table().map_err(lua_message)?;
    if !event.is_empty() {
        payload.set("name", event).map_err(lua_message)?;
    }
    func.call::<()>((state.clone(), payload))
        .map_err(lua_message)?;
    let state = state.borrow::<FireState>().map_err(lua_message)?;
    let prompt = state
        .prompt
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
        .unwrap_or_default();
    Ok(FireReport { prompt })
}

fn push(
    lua: &Lua,
    slot: &Mutex<Vec<AutomationSpec>>,
    spec: AutomationSpec,
    func: Function,
) -> mlua::Result<()> {
    let mut slot = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if slot.len() >= MAX_JOBS {
        return Err(mlua::Error::external("too many automations"));
    }
    if slot.iter().any(|current| current.name == spec.name) {
        return Err(mlua::Error::external(format!(
            "duplicate automation {}",
            spec.name
        )));
    }
    let funcs: Table = lua.named_registry_value("harn_job_fns")?;
    funcs.set(spec.name.clone(), func)?;
    slot.push(spec);
    Ok(())
}

fn required_name(opts: &Table) -> mlua::Result<String> {
    let name: String = opts.get("name")?;
    if !valid_name(&name) {
        return Err(mlua::Error::external("invalid automation name"));
    }
    Ok(name)
}

fn rate_of(opts: &Table) -> mlua::Result<u64> {
    let raw = match opts.get::<Value>("rate")? {
        Value::Nil => None,
        Value::Integer(value) => Some(value.to_string()),
        Value::String(text) => Some(text.to_str()?.to_string()),
        _ => return Err(mlua::Error::external("invalid rate")),
    };
    parse_rate(raw.as_deref()).map_err(external)
}

fn apply_timezone(schedule: Schedule, opts: &Table) -> mlua::Result<Schedule> {
    let timezone: Option<String> = opts.get("timezone")?;
    let Some(timezone) = timezone.filter(|value| !value.is_empty()) else {
        return Ok(schedule);
    };
    if !valid_timezone(&timezone) {
        return Err(mlua::Error::external("invalid timezone"));
    }
    match schedule {
        Schedule::RRule { rule, .. } => Ok(Schedule::RRule { rule, timezone }),
        Schedule::Interval { .. } | Schedule::Daily { .. } => {
            Err(mlua::Error::external("timezone is only valid on an RRULE"))
        }
    }
}

fn external(error: impl ToString) -> mlua::Error {
    mlua::Error::external(error.to_string())
}

fn lua_message(error: mlua::Error) -> LuaError {
    LuaError::Message(crate::runtime::cap(&error.to_string()))
}
