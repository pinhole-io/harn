//! Permission rules recorded by `harn.permissions`.
//!
//! A rule can deny a tool. It cannot bypass an exact Harn resource check.
//! That check stays in Harn.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use regex::Regex;

use crate::error::LuaError;

mod inside;

#[cfg(test)]
pub use inside::tool_group;
use inside::{compile_command, parse_preset};
pub use inside::{parse_outcome, parse_place};

/// Time budget for a prompt hook or a turn-end hook.
pub const PROMPT_BUDGET: Duration = Duration::from_millis(200);

/// Time budget for a tool hook.
pub const TOOL_BUDGET: Duration = Duration::from_millis(50);

/// Time budget for an automation callback.
pub const TURN_BUDGET: Duration = Duration::from_millis(200);

const MAX_RULES: usize = 64;
const MAX_PATTERN: usize = 256;

/// Decision from one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Let the tool run.
    Allow,
    /// Block the tool.
    Deny,
    /// Ask the user.
    Ask,
}

/// Result of a permission query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// No `harn.permissions` call was loaded.
    None,
    /// Let the tool run.
    Allow,
    /// Block the tool.
    Deny,
    /// Ask the user.
    Ask,
}

/// Where a path rule applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Every path stays in the workspace and outside the Lua directory.
    Inside,
    /// At least one path is outside that area.
    Outside,
}

/// Built-in rule set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preset {
    /// No preset rules.
    #[default]
    None,
    /// Reads inside the workspace are allowed. Other reads ask.
    Strict,
    /// Reads and edits inside the workspace are allowed. `rm -rf` is denied.
    Balanced,
    /// Reads, edits, and commands are allowed. Fetch asks.
    Trusting,
}

/// One user rule before regex compilation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleSpec {
    /// Exact tool name, a tool group, or `*`.
    pub tool: String,
    /// Command pattern. `%` escapes the next character.
    pub command: Option<String>,
    /// Resource glob. `*` matches any resource. A trailing `/**` is a prefix.
    pub resource: Option<String>,
    /// Workspace place check.
    pub place: Option<Place>,
    /// Decision when the rule matches.
    pub outcome: Outcome,
}

/// Rules loaded from Lua.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionSpec {
    /// `true` after `harn.permissions`.
    pub configured: bool,
    /// Used when no rule matches.
    pub fallback: Outcome,
    /// Preset rules run after the user rules.
    pub preset: Preset,
    /// User rules, in source order.
    pub rules: Vec<RuleSpec>,
}

impl Default for PermissionSpec {
    fn default() -> Self {
        Self {
            configured: false,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: Vec::new(),
        }
    }
}

impl PermissionSpec {
    /// A configured preset with fallback `ask` and no user rules.
    pub fn preset(name: &str) -> Result<Self, LuaError> {
        Ok(Self {
            configured: true,
            fallback: Outcome::Ask,
            preset: parse_preset(name)?,
            rules: Vec::new(),
        })
    }
}

/// One tool call to judge.
pub struct Query<'a> {
    /// Tool name.
    pub tool: &'a str,
    /// Shell command, when the tool has one.
    pub command: Option<&'a str>,
    /// Paths the tool names.
    pub paths: &'a [PathBuf],
    /// Workspace root.
    pub project: &'a Path,
    /// Lua config directory. Paths inside it are outside the workspace allow.
    pub config_dir: Option<&'a Path>,
    /// Capability resource already built by Harn.
    pub resource: &'a str,
}

/// Compiled rules.
#[derive(Clone)]
pub struct Permissions {
    spec: PermissionSpec,
    rules: Vec<Rule>,
    package_spec: PermissionSpec,
    package_rules: Vec<Rule>,
}

#[derive(Clone)]
struct Rule {
    tool: String,
    command: Option<CommandGate>,
    resource: Option<String>,
    place: Option<Place>,
    outcome: Outcome,
}

#[derive(Clone)]
enum CommandGate {
    Pattern(Regex),
    /// `cargo test`, `cargo build`, or `cargo check`, with no shell operator.
    CargoTask,
}

impl Permissions {
    /// No Lua rules.
    pub fn unconfigured() -> Self {
        Self {
            spec: PermissionSpec::default(),
            rules: Vec::new(),
            package_spec: PermissionSpec::default(),
            package_rules: Vec::new(),
        }
    }

    /// Compile `spec`.
    pub fn compile(spec: &PermissionSpec) -> Result<Self, LuaError> {
        if spec.rules.len() > MAX_RULES {
            return Err(LuaError::Message("too many permission rules".to_string()));
        }
        if matches!(spec.fallback, Outcome::Allow) {
            return Err(LuaError::Message(
                "fallback must be ask or deny".to_string(),
            ));
        }
        let mut rules = Vec::new();
        for raw in &spec.rules {
            rules.push(compile_raw(raw)?);
        }
        rules.extend(spec.preset.rules()?);
        Ok(Self {
            spec: spec.clone(),
            rules,
            package_spec: PermissionSpec::default(),
            package_rules: Vec::new(),
        })
    }

    /// Keep the stricter verdict of `self` and `package`.
    ///
    /// A package allow does not replace a user deny or a user ask.
    pub fn tighten(mut self, package: Self) -> Self {
        self.package_spec = package.spec;
        self.package_rules = package.rules;
        self
    }

    /// Spec this value was compiled from.
    pub fn spec(&self) -> &PermissionSpec {
        &self.spec
    }

    /// `true` when the user layer or the package layer has rules.
    pub fn active(&self) -> bool {
        self.spec.configured || self.package_spec.configured
    }

    /// Judge `query`.
    ///
    /// Deny wins. Ask wins over allow. A package cannot widen the user layer.
    pub fn verdict(&self, query: &Query<'_>) -> Verdict {
        stricter(
            layer_verdict(self.spec.configured, self.spec.fallback, &self.rules, query),
            layer_verdict(
                self.package_spec.configured,
                self.package_spec.fallback,
                &self.package_rules,
                query,
            ),
        )
    }
}

fn layer_verdict(
    configured: bool,
    fallback: Outcome,
    rules: &[Rule],
    query: &Query<'_>,
) -> Verdict {
    if !configured {
        return Verdict::None;
    }
    let mut saw_ask = false;
    let mut saw_allow = false;
    for rule in rules {
        if !rule.matches(query) {
            continue;
        }
        match rule.outcome {
            Outcome::Deny => return Verdict::Deny,
            Outcome::Ask => saw_ask = true,
            Outcome::Allow => saw_allow = true,
        }
    }
    if saw_ask {
        return Verdict::Ask;
    }
    if saw_allow {
        return Verdict::Allow;
    }
    match fallback {
        Outcome::Deny => Verdict::Deny,
        Outcome::Ask | Outcome::Allow => Verdict::Ask,
    }
}

fn stricter(user: Verdict, package: Verdict) -> Verdict {
    match (user, package) {
        (Verdict::Deny, _) | (_, Verdict::Deny) => Verdict::Deny,
        (Verdict::Ask, _) | (_, Verdict::Ask) => Verdict::Ask,
        (Verdict::Allow, _) | (_, Verdict::Allow) => Verdict::Allow,
        (Verdict::None, Verdict::None) => Verdict::None,
    }
}

impl Default for Permissions {
    fn default() -> Self {
        Self::unconfigured()
    }
}

impl Preset {
    fn rules(self) -> Result<Vec<Rule>, LuaError> {
        match self {
            Self::None => Ok(Vec::new()),
            Self::Strict => Ok(vec![
                kind_rule("read", None, Some(Place::Inside), Outcome::Allow)?,
                kind_rule("read", None, Some(Place::Outside), Outcome::Ask)?,
            ]),
            Self::Trusting => Ok(vec![
                kind_rule("read", None, None, Outcome::Allow)?,
                kind_rule("edit", None, None, Outcome::Allow)?,
                kind_rule("execute", None, None, Outcome::Allow)?,
                kind_rule("fetch", None, None, Outcome::Ask)?,
            ]),
            Self::Balanced => Ok(vec![
                kind_rule("read", None, Some(Place::Inside), Outcome::Allow)?,
                kind_rule("read", None, Some(Place::Outside), Outcome::Ask)?,
                kind_rule("edit", None, Some(Place::Inside), Outcome::Allow)?,
                kind_rule("edit", None, Some(Place::Outside), Outcome::Ask)?,
                cargo_task_rule()?,
                kind_rule("execute", Some("rm %-rf"), None, Outcome::Deny)?,
                kind_rule("fetch", None, None, Outcome::Ask)?,
            ]),
        }
    }
}

fn kind_rule(
    tool: &str,
    command: Option<&str>,
    place: Option<Place>,
    outcome: Outcome,
) -> Result<Rule, LuaError> {
    Ok(Rule {
        tool: tool.to_string(),
        command: command
            .map(compile_command)
            .transpose()?
            .map(CommandGate::Pattern),
        resource: None,
        place,
        outcome,
    })
}

fn cargo_task_rule() -> Result<Rule, LuaError> {
    Ok(Rule {
        tool: "execute".to_string(),
        command: Some(CommandGate::CargoTask),
        resource: None,
        place: None,
        outcome: Outcome::Allow,
    })
}

fn compile_raw(raw: &RuleSpec) -> Result<Rule, LuaError> {
    if raw.tool.is_empty() || raw.tool.len() > 64 {
        return Err(LuaError::Message("invalid permission tool".to_string()));
    }
    if let Some(resource) = &raw.resource
        && (resource.is_empty() || resource.len() > 512)
    {
        return Err(LuaError::Message("invalid permission resource".to_string()));
    }
    Ok(Rule {
        tool: raw.tool.clone(),
        command: raw
            .command
            .as_deref()
            .map(compile_command)
            .transpose()?
            .map(CommandGate::Pattern),
        resource: raw.resource.clone(),
        place: raw.place,
        outcome: raw.outcome,
    })
}

#[cfg(test)]
mod tests;
