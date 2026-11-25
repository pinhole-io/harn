//! Sandboxed Lua middleware and automations.

mod plugin;
mod schedule;

pub(crate) use plugin::LuaPlugin;

#[cfg(test)]
mod tests;
