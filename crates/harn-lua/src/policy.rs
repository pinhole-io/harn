//! Role, prompt, and check values recorded by Lua.
//!
//! The host still owns the tool ceiling. A Lua list can only narrow it.

use std::collections::BTreeMap;

use mlua::Table;

use crate::error::LuaError;

const MAX_INSTRUCTIONS: usize = 4 * 1024;
const MAX_IDENTITY: usize = 8 * 1024;
const MAX_NOTE: usize = 4 * 1024;
const MAX_CHECK: usize = 512;
const MAX_TOOLS: usize = 32;

#[derive(Clone, Copy)]
enum Ceiling {
    Only(&'static [&'static str]),
    Except(&'static [&'static str]),
}

const EXPLORER: Ceiling = Ceiling::Only(&["read", "ls", "grep"]);
const REVIEWER: Ceiling = Ceiling::Only(&["read", "ls", "grep"]);
const TESTER: Ceiling = Ceiling::Only(&["read", "ls", "grep", "shell"]);
const IMPLEMENTER: Ceiling = Ceiling::Only(&[
    "read",
    "ls",
    "grep",
    "write",
    "apply_patch",
    "delete",
    "shell",
]);
const GENERIC: Ceiling = Ceiling::Except(&[
    "agents",
    "manage_worktrees",
    "ask_user",
    "dispatch",
    "schedules",
]);

/// One role after the ceiling filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleOverlay {
    /// Tool names the child may receive.
    pub tools: Vec<String>,
    /// Role paragraph. `None` keeps the Rust text.
    pub instructions: Option<String>,
}

/// One check recipe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckSpec {
    /// Shell command for the `code` check.
    pub command: Option<String>,
    /// Path for the `config` check.
    pub path: Option<String>,
}

/// Lua policy recorded for one layer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicySpec {
    /// Primary identity text. `None` keeps the Rust prompt.
    pub identity: Option<String>,
    /// Roles this layer set.
    pub roles: BTreeMap<String, RoleOverlay>,
    /// Checks this layer set.
    pub checks: BTreeMap<String, CheckSpec>,
    /// Text placed after the Rust orchestrate note. `None` leaves that note alone.
    pub note: Option<String>,
}

impl PolicySpec {
    /// User values win for text. Tool lists intersect.
    pub fn merge(user: Self, package: Self) -> Result<Self, LuaError> {
        let mut roles = user.roles.clone();
        for (name, package_role) in package.roles {
            if let Some(user_role) = roles.get_mut(&name) {
                let tools = intersect(&user_role.tools, &package_role.tools);
                if tools.is_empty() {
                    return Err(LuaError::Message(format!(
                        "package role {name} removes every tool"
                    )));
                }
                user_role.tools = tools;
                if user_role.instructions.is_none() {
                    user_role.instructions = package_role.instructions;
                }
            } else {
                roles.insert(name, package_role);
            }
        }
        let mut checks = user.checks.clone();
        for (id, package_check) in package.checks {
            let slot = checks.entry(id).or_default();
            if slot.command.is_none() {
                slot.command = package_check.command;
            }
            if slot.path.is_none() {
                slot.path = package_check.path;
            }
        }
        Ok(Self {
            identity: user.identity.or(package.identity),
            roles,
            checks,
            note: user.note.or(package.note),
        })
    }

    /// Shell command for the code check, when Lua set one.
    pub fn code_command(&self) -> Option<&str> {
        self.checks
            .get("code")
            .and_then(|check| check.command.as_deref())
    }

    /// Path for the config check, when Lua set one.
    pub fn config_path(&self) -> Option<&str> {
        self.checks
            .get("config")
            .and_then(|check| check.path.as_deref())
    }

    /// Role overlay, when Lua set one.
    pub fn role(&self, name: &str) -> Option<&RoleOverlay> {
        self.roles.get(name)
    }
}

/// `true` when `tool` is inside the Rust ceiling for `role`.
pub fn ceiling_allows(role: &str, tool: &str) -> bool {
    match ceiling(role) {
        Some(Ceiling::Only(names)) => names.contains(&tool),
        Some(Ceiling::Except(names)) => !names.contains(&tool),
        None => false,
    }
}

pub(super) fn store_role(spec: &Table, slot: &std::sync::Mutex<PolicySpec>) -> mlua::Result<()> {
    let name: String = spec.get("name")?;
    let ceiling = ceiling(&name).ok_or_else(|| mlua::Error::external("unknown role"))?;
    let tools = tool_list(spec, ceiling)?;
    let instructions = match spec.get::<Option<String>>("instructions")? {
        Some(text) if !text.is_empty() => {
            let text = bounded(&text, MAX_INSTRUCTIONS, "role instructions")?;
            require_done_phrase(&name, &text)?;
            Some(text)
        }
        _ => None,
    };
    let mut guard = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    guard.roles.insert(
        name,
        RoleOverlay {
            tools,
            instructions,
        },
    );
    Ok(())
}

pub(super) fn store_note(spec: &Table, slot: &std::sync::Mutex<PolicySpec>) -> mlua::Result<()> {
    let text: String = spec.get("text")?;
    if text.len() > MAX_NOTE || text.trim().is_empty() || text.chars().any(forbidden_note_char) {
        return Err(mlua::Error::external("note text is invalid"));
    }
    slot.lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .note = Some(text);
    Ok(())
}

pub(super) fn store_prompt(spec: &Table, slot: &std::sync::Mutex<PolicySpec>) -> mlua::Result<()> {
    let identity: String = spec.get("identity")?;
    let identity = bounded(&identity, MAX_IDENTITY, "identity")?;
    if identity.is_empty() {
        return Err(mlua::Error::external("identity is empty"));
    }
    slot.lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .identity = Some(identity);
    Ok(())
}

pub(super) fn store_check(spec: &Table, slot: &std::sync::Mutex<PolicySpec>) -> mlua::Result<()> {
    let id: String = spec.get("id")?;
    let (command, path) = match id.as_str() {
        "code" => {
            let command: String = spec.get("command")?;
            let command = bounded(&command, MAX_CHECK, "check command")?;
            if command.is_empty() {
                return Err(mlua::Error::external("check command is empty"));
            }
            (Some(command), None)
        }
        "config" => {
            let path: String = spec.get("path")?;
            let path = bounded(&path, MAX_CHECK, "check path")?;
            if path.is_empty() {
                return Err(mlua::Error::external("check path is empty"));
            }
            (None, Some(path))
        }
        _ => return Err(mlua::Error::external("unknown check")),
    };
    let mut guard = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    let check = guard.checks.entry(id).or_default();
    if let Some(command) = command {
        check.command = Some(command);
    }
    if let Some(path) = path {
        check.path = Some(path);
    }
    Ok(())
}

fn ceiling(role: &str) -> Option<Ceiling> {
    match role {
        "explorer" => Some(EXPLORER),
        "reviewer" => Some(REVIEWER),
        "tester" => Some(TESTER),
        "implementer" => Some(IMPLEMENTER),
        "generic" => Some(GENERIC),
        _ => None,
    }
}

fn tool_list(spec: &Table, ceiling: Ceiling) -> mlua::Result<Vec<String>> {
    let list: Table = spec.get("tools")?;
    let mut tools = Vec::new();
    let mut saw = false;
    for value in list.sequence_values::<String>() {
        let name = value?;
        saw = true;
        if !valid_tool(&name) {
            return Err(mlua::Error::external("invalid tool name"));
        }
        if !allows(ceiling, &name) || tools.iter().any(|existing| existing == &name) {
            continue;
        }
        if tools.len() >= MAX_TOOLS {
            return Err(mlua::Error::external("too many role tools"));
        }
        tools.push(name);
    }
    if !saw || tools.is_empty() {
        return Err(mlua::Error::external("role tools are outside the ceiling"));
    }
    Ok(tools)
}

fn allows(ceiling: Ceiling, tool: &str) -> bool {
    match ceiling {
        Ceiling::Only(names) => names.contains(&tool),
        Ceiling::Except(names) => !names.contains(&tool),
    }
}

fn valid_tool(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && name.len() <= 64
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

fn require_done_phrase(role: &str, instructions: &str) -> mlua::Result<()> {
    let required: &[&str] = match role {
        "explorer" => &["done: yes"],
        "reviewer" => &["verdict: accept", "verdict: reject"],
        _ => return Ok(()),
    };
    if required.iter().any(|phrase| !instructions.contains(phrase)) {
        return Err(mlua::Error::external(phrase_error(role)));
    }
    Ok(())
}

fn phrase_error(role: &str) -> &'static str {
    match role {
        "explorer" => "explorer instructions omit done: yes",
        "reviewer" => "reviewer instructions omit the verdict line",
        _ => "role instructions omit the done line",
    }
}

fn forbidden_note_char(ch: char) -> bool {
    ch.is_control() && ch != '\n' && ch != '\t'
}

fn bounded(value: &str, max: usize, label: &str) -> mlua::Result<String> {
    if value.len() > max || value.contains('\0') {
        return Err(mlua::Error::external(format!("{label} is invalid")));
    }
    Ok(value.to_string())
}

fn intersect(user: &[String], package: &[String]) -> Vec<String> {
    user.iter()
        .filter(|name| package.iter().any(|other| other == *name))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::PolicySpec;

    #[test]
    fn the_user_note_wins_over_the_package_note() {
        let user = PolicySpec {
            note: Some("user rule".to_string()),
            ..PolicySpec::default()
        };
        let package = PolicySpec {
            note: Some("package rule".to_string()),
            ..PolicySpec::default()
        };
        let merged =
            PolicySpec::merge(user, package.clone()).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(merged.note.as_deref(), Some("user rule"));
        let package_only = PolicySpec::merge(PolicySpec::default(), package)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(package_only.note.as_deref(), Some("package rule"));
    }
}
