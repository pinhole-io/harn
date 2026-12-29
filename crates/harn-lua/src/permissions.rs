//! Permission rules recorded by `harn.permissions`.
//!
//! A rule can deny a tool. It cannot bypass an exact Harn resource check.
//! That check stays in Harn.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use regex::Regex;

use crate::error::LuaError;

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

fn compile_command(pattern: &str) -> Result<Regex, LuaError> {
    if pattern.len() > MAX_PATTERN {
        return Err(LuaError::Message("command pattern is too long".to_string()));
    }
    let translated = translate_percent_escapes(pattern);
    Regex::new(&translated)
        .map_err(|error| LuaError::Message(format!("invalid command pattern: {error:?}")))
}

fn translate_percent_escapes(pattern: &str) -> String {
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            if let Some(next) = chars.next() {
                out.push('\\');
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_preset(name: &str) -> Result<Preset, LuaError> {
    match name {
        "strict" => Ok(Preset::Strict),
        "balanced" => Ok(Preset::Balanced),
        "trusting" => Ok(Preset::Trusting),
        other => Err(LuaError::Message(format!("unknown preset {other}"))),
    }
}

impl Rule {
    fn matches(&self, query: &Query<'_>) -> bool {
        if !tool_matches(&self.tool, query.tool) {
            return false;
        }
        if let Some(gate) = &self.command {
            let Some(command) = query.command else {
                return false;
            };
            let matched = match gate {
                CommandGate::Pattern(pattern) => pattern.is_match(command),
                CommandGate::CargoTask => cargo_task(command),
            };
            if !matched {
                return false;
            }
        }
        if let Some(resource) = &self.resource
            && !resource_matches(resource, query.resource)
        {
            return false;
        }
        match self.place {
            None => true,
            Some(Place::Inside) => {
                !query.paths.is_empty()
                    && query
                        .paths
                        .iter()
                        .all(|path| path_is_inside(path, query.project, query.config_dir))
            }
            Some(Place::Outside) => query
                .paths
                .iter()
                .any(|path| !path_is_inside(path, query.project, query.config_dir)),
        }
    }
}

fn tool_matches(rule: &str, tool: &str) -> bool {
    rule == "*" || rule == tool || rule == tool_group(tool)
}

/// Group name used by presets.
pub fn tool_group(tool: &str) -> &'static str {
    match tool {
        "read" | "ls" | "grep" => "read",
        "write" | "apply_patch" | "delete" => "edit",
        "shell" | "process_start" | "process_restart" => "execute",
        "fetch" => "fetch",
        _ => "other",
    }
}

fn resource_matches(pattern: &str, value: &str) -> bool {
    pattern == "*"
        || pattern == value
        || pattern.strip_suffix("/**").is_some_and(|prefix| {
            let prefix = prefix.trim_end_matches('/');
            value == prefix
                || value
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
}

fn cargo_task(command: &str) -> bool {
    if has_shell_operator(command) {
        return false;
    }
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let Some(task) = words.next() else {
        return false;
    };
    program == "cargo" && matches!(task, "test" | "build" | "check")
}

fn has_shell_operator(command: &str) -> bool {
    command.chars().any(|ch| {
        matches!(
            ch,
            '&' | '|' | ';' | '`' | '$' | '<' | '>' | '(' | ')' | '\n' | '\r'
        )
    })
}

fn path_is_inside(path: &Path, project: &Path, config: Option<&Path>) -> bool {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        project.join(path)
    };
    let Some(resolved) = resolve_inside(&full, project) else {
        return false;
    };
    if let Some(config) = config
        && inside_dir(&resolved, &full, config)
    {
        return false;
    }
    true
}

fn resolve_inside(full: &Path, project: &Path) -> Option<PathBuf> {
    let project_real = canonicalize_existing(project)?;
    let (ancestor, remainder) = deepest_existing(full)?;
    let ancestor_real = canonicalize_existing(&ancestor)?;
    if !ancestor_real.starts_with(&project_real) {
        return None;
    }
    let mut resolved = ancestor_real;
    for component in remainder.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(part) => resolved.push(part),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    resolved.starts_with(&project_real).then_some(resolved)
}

fn deepest_existing(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut current = path.to_path_buf();
    let mut popped = Vec::new();
    loop {
        if current.as_os_str().is_empty() {
            return None;
        }
        if current.exists() {
            popped.reverse();
            let mut remainder = PathBuf::new();
            for part in popped {
                remainder.push(part);
            }
            return Some((current, remainder));
        }
        let name = current.file_name()?.to_os_string();
        popped.push(name);
        if !current.pop() {
            return None;
        }
    }
}

fn canonicalize_existing(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

fn inside_dir(resolved: &Path, full: &Path, dir: &Path) -> bool {
    if let Some(real) = canonicalize_existing(dir) {
        return resolved.starts_with(&real);
    }
    normalize(full).starts_with(normalize(dir))
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Parse a fallback token.
pub fn parse_outcome(value: &str) -> Result<Outcome, LuaError> {
    match value {
        "allow" => Ok(Outcome::Allow),
        "deny" => Ok(Outcome::Deny),
        "ask" | "me" => Ok(Outcome::Ask),
        other => Err(LuaError::Message(format!("unknown decision {other}"))),
    }
}

/// Parse `inside` or `outside`.
pub fn parse_place(inside: Option<&str>, outside: Option<&str>) -> Result<Option<Place>, LuaError> {
    if inside.is_some() && outside.is_some() {
        return Err(LuaError::Message(
            "a rule cannot set inside and outside".to_string(),
        ));
    }
    match (inside, outside) {
        (Some("workspace"), None) => Ok(Some(Place::Inside)),
        (None, Some("workspace")) => Ok(Some(Place::Outside)),
        (None, None) => Ok(None),
        _ => Err(LuaError::Message(
            "inside and outside accept workspace".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("harn-lua-perm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("project: {error:?}"));
        path
    }

    fn judge(
        perms: &Permissions,
        tool: &str,
        command: Option<&str>,
        paths: &[PathBuf],
        root: &Path,
    ) -> Verdict {
        perms.verdict(&Query {
            tool,
            command,
            paths,
            project: root,
            config_dir: None,
            resource: command.unwrap_or("tool://default"),
        })
    }

    #[test]
    fn balanced_preset_allows_cargo_and_denies_rm() {
        let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
        let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
        let root = project("balanced");
        assert_eq!(
            judge(&perms, "shell", Some("cargo test --lib"), &[], &root),
            Verdict::Allow
        );
        assert_eq!(
            judge(&perms, "shell", Some("rm -rf /tmp/x"), &[], &root),
            Verdict::Deny
        );
        assert_eq!(
            judge(&perms, "shell", Some("cargo test && rm -rf /"), &[], &root),
            Verdict::Deny
        );
        assert_eq!(
            judge(&perms, "shell", Some("echo hello"), &[], &root),
            Verdict::Ask
        );
        let inside = [root.join("src/main.rs")];
        assert_eq!(judge(&perms, "write", None, &inside, &root), Verdict::Allow);
        let outside = [PathBuf::from("/etc/passwd")];
        assert_eq!(judge(&perms, "write", None, &outside, &root), Verdict::Ask);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_symlink_outside_the_project_is_not_inside() {
        let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
        let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
        let root = project("symlink");
        let outside = project("symlink-out");
        let link = root.join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap_or_else(|error| panic!("{error:?}"));
        let paths = [link.join("secret")];
        assert_eq!(judge(&perms, "write", None, &paths, &root), Verdict::Ask);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_config_path_is_outside_the_allow() {
        let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
        let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
        let root = project("config");
        let config = root.join("lua");
        std::fs::create_dir_all(&config).unwrap_or_else(|error| panic!("{error:?}"));
        let paths = [config.join("config.lua")];
        let verdict = perms.verdict(&Query {
            tool: "write",
            command: None,
            paths: &paths,
            project: &root,
            config_dir: Some(&config),
            resource: "config.lua",
        });
        assert_eq!(verdict, Verdict::Ask);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_package_allow_does_not_lift_a_user_deny() {
        let user = Permissions::compile(&PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: vec![RuleSpec {
                tool: "shell".to_string(),
                command: Some("rm %-rf".to_string()),
                resource: None,
                place: None,
                outcome: Outcome::Deny,
            }],
        })
        .unwrap_or_else(|error| panic!("{error:?}"));
        let package = match PermissionSpec::preset("trusting") {
            Ok(spec) => Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}")),
            Err(error) => panic!("{error:?}"),
        };
        let root = project("tighten");
        let perms = user.tighten(package);
        assert_eq!(
            judge(&perms, "shell", Some("rm -rf /tmp"), &[], &root),
            Verdict::Deny
        );
        assert_eq!(judge(&perms, "read", None, &[], &root), Verdict::Ask);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compile_rejects_too_many_rules_and_long_fields() {
        let mut spec = PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: (0..64).map(|_| rule("shell", Outcome::Ask)).collect(),
        };
        match Permissions::compile(&spec) {
            Ok(_) => {}
            Err(error) => panic!("64 rules: {error:?}"),
        }
        spec.rules.push(rule("shell", Outcome::Ask));
        assert!(Permissions::compile(&spec).is_err());

        spec.rules = vec![RuleSpec {
            tool: "t".repeat(64),
            command: None,
            resource: Some("r".repeat(512)),
            place: None,
            outcome: Outcome::Ask,
        }];
        match Permissions::compile(&spec) {
            Ok(_) => {}
            Err(error) => panic!("max field length: {error:?}"),
        }
        spec.rules[0].tool = "t".repeat(65);
        assert!(Permissions::compile(&spec).is_err());
        spec.rules[0].tool = String::new();
        assert!(Permissions::compile(&spec).is_err());
        spec.rules[0].tool = "shell".to_string();
        spec.rules[0].resource = Some(String::new());
        assert!(Permissions::compile(&spec).is_err());
        spec.rules[0].resource = Some("r".repeat(513));
        assert!(Permissions::compile(&spec).is_err());
        spec.rules[0].resource = None;
        spec.rules[0].command = Some("c".repeat(256));
        match Permissions::compile(&spec) {
            Ok(_) => {}
            Err(error) => panic!("max pattern: {error:?}"),
        }
        spec.rules[0].command = Some("c".repeat(257));
        assert!(Permissions::compile(&spec).is_err());
    }

    #[test]
    fn spec_and_active_follow_the_layers() {
        let user = compile_rules(vec![rule("read", Outcome::Allow)]);
        assert!(user.active());
        assert_eq!(user.spec().rules.len(), 1);
        assert_eq!(user.spec().rules[0].tool, "read");
        let package = compile_rules(vec![rule("write", Outcome::Deny)]);
        let tightened = Permissions::unconfigured().tighten(package);
        assert!(tightened.active());
        assert!(!tightened.spec().configured);
        assert!(!Permissions::unconfigured().active());
    }

    #[test]
    fn tool_groups_resources_and_cargo_tasks_match() {
        let root = project("groups");
        let read = compile_rules(vec![rule("read", Outcome::Allow)]);
        assert_eq!(judge(&read, "ls", None, &[], &root), Verdict::Allow);
        assert_eq!(judge(&read, "grep", None, &[], &root), Verdict::Allow);
        let fetch = compile_rules(vec![rule("fetch", Outcome::Allow)]);
        assert_eq!(judge(&fetch, "fetch", None, &[], &root), Verdict::Allow);
        assert_eq!(tool_group("ls"), "read");
        assert_eq!(tool_group("grep"), "read");
        assert_eq!(tool_group("fetch"), "fetch");
        assert_eq!(tool_group("write"), "edit");
        assert_eq!(tool_group("shell"), "execute");

        let resource = Permissions::compile(&PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: vec![RuleSpec {
                tool: "read".to_string(),
                command: None,
                resource: Some("docs/**".to_string()),
                place: None,
                outcome: Outcome::Allow,
            }],
        })
        .unwrap_or_else(|error| panic!("{error:?}"));
        let query = |value: &'static str| {
            resource.verdict(&Query {
                tool: "read",
                command: None,
                paths: &[],
                project: &root,
                config_dir: None,
                resource: value,
            })
        };
        assert_eq!(query("docs"), Verdict::Allow);
        assert_eq!(query("docs/readme"), Verdict::Allow);
        assert_eq!(query("docsx"), Verdict::Ask);
        let star = Permissions::compile(&PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: vec![RuleSpec {
                tool: "read".to_string(),
                command: None,
                resource: Some("*".to_string()),
                place: None,
                outcome: Outcome::Allow,
            }],
        })
        .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            star.verdict(&Query {
                tool: "read",
                command: None,
                paths: &[],
                project: &root,
                config_dir: None,
                resource: "any",
            }),
            Verdict::Allow
        );
        let exact = Permissions::compile(&PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules: vec![RuleSpec {
                tool: "read".to_string(),
                command: None,
                resource: Some("docs/readme".to_string()),
                place: None,
                outcome: Outcome::Allow,
            }],
        })
        .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            exact.verdict(&Query {
                tool: "read",
                command: None,
                paths: &[],
                project: &root,
                config_dir: None,
                resource: "docs/readme",
            }),
            Verdict::Allow
        );
        assert_eq!(
            exact.verdict(&Query {
                tool: "read",
                command: None,
                paths: &[],
                project: &root,
                config_dir: None,
                resource: "docs/other",
            }),
            Verdict::Ask
        );

        let balanced = Permissions::compile(
            &PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}")),
        )
        .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            judge(&balanced, "shell", Some("cargo test"), &[], &root),
            Verdict::Allow
        );
        assert_eq!(
            judge(
                &balanced,
                "shell",
                Some("cargo test && echo hi"),
                &[],
                &root
            ),
            Verdict::Ask
        );
        assert_eq!(
            judge(&balanced, "shell", Some("git test"), &[], &root),
            Verdict::Ask
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_workspace_path_stays_inside_when_the_config_dir_is_missing() {
        let spec = PermissionSpec::preset("balanced").unwrap_or_else(|error| panic!("{error:?}"));
        let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
        let root = project("missing-config");
        let config = root.join("missing-lua");
        let inside = [root.join("src/main.rs")];
        let verdict = perms.verdict(&Query {
            tool: "write",
            command: None,
            paths: &inside,
            project: &root,
            config_dir: Some(&config),
            resource: "src/main.rs",
        });
        assert_eq!(verdict, Verdict::Allow);
        let config_paths = [config.join("config.lua")];
        let config_verdict = perms.verdict(&Query {
            tool: "write",
            command: None,
            paths: &config_paths,
            project: &root,
            config_dir: Some(&config),
            resource: "config.lua",
        });
        assert_eq!(config_verdict, Verdict::Ask);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_place_accepts_workspace_only() {
        assert_eq!(
            parse_place(Some("workspace"), None).unwrap_or_else(|error| panic!("{error:?}")),
            Some(Place::Inside)
        );
        assert_eq!(
            parse_place(None, Some("workspace")).unwrap_or_else(|error| panic!("{error:?}")),
            Some(Place::Outside)
        );
        assert_eq!(
            parse_place(None, None).unwrap_or_else(|error| panic!("{error:?}")),
            None
        );
        assert!(parse_place(Some("workspace"), Some("workspace")).is_err());
        assert!(parse_place(Some("home"), None).is_err());
    }

    #[test]
    fn an_unconfigured_spec_has_no_verdict() {
        let perms = Permissions::default();
        let root = project("empty");
        assert_eq!(
            judge(&perms, "shell", Some("echo"), &[], &root),
            Verdict::None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn rank(verdict: Verdict) -> u8 {
        match verdict {
            Verdict::None => 0,
            Verdict::Allow => 1,
            Verdict::Ask => 2,
            Verdict::Deny => 3,
        }
    }

    fn compile_rules(rules: Vec<RuleSpec>) -> Permissions {
        Permissions::compile(&PermissionSpec {
            configured: true,
            fallback: Outcome::Ask,
            preset: Preset::None,
            rules,
        })
        .unwrap_or_else(|error| panic!("{error:?}"))
    }

    fn rule(tool: &str, outcome: Outcome) -> RuleSpec {
        RuleSpec {
            tool: tool.to_string(),
            command: None,
            resource: None,
            place: None,
            outcome,
        }
    }

    proptest::proptest! {
        #[test]
        fn rule_order_does_not_change_the_verdict(
            first in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
            second in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
        ) {
            let root = project("order");
            let forward = compile_rules(vec![rule("shell", first), rule("shell", second)]);
            let reverse = compile_rules(vec![rule("shell", second), rule("shell", first)]);
            proptest::prop_assert_eq!(
                judge(&forward, "shell", Some("echo"), &[], &root),
                judge(&reverse, "shell", Some("echo"), &[], &root)
            );
            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn a_matching_deny_always_denies(
            other in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
            deny_first in proptest::prelude::any::<bool>(),
        ) {
            let root = project("deny");
            let deny = rule("shell", Outcome::Deny);
            let extra = rule("shell", other);
            let rules = if deny_first {
                vec![deny, extra]
            } else {
                vec![extra, deny]
            };
            let perms = compile_rules(rules);
            proptest::prop_assert_eq!(
                judge(&perms, "shell", Some("echo"), &[], &root),
                Verdict::Deny
            );
            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn tighten_never_weakens_the_user_verdict(
            user_outcome in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
            package_outcome in proptest::sample::select(&[Outcome::Allow, Outcome::Ask, Outcome::Deny]),
        ) {
            let root = project("tighten-prop");
            let user = compile_rules(vec![rule("read", user_outcome)]);
            let package = compile_rules(vec![rule("read", package_outcome)]);
            let user_verdict = judge(&user, "read", None, &[], &root);
            let tightened = user.tighten(package);
            let tight_verdict = judge(&tightened, "read", None, &[], &root);
            proptest::prop_assert!(rank(tight_verdict) >= rank(user_verdict));
            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn a_path_outside_the_project_or_inside_config_is_not_inside(
            name in "[a-z]{1,8}",
        ) {
            let spec = PermissionSpec {
                configured: true,
                fallback: Outcome::Ask,
                preset: Preset::None,
                rules: vec![RuleSpec {
                    tool: "write".to_string(),
                    command: None,
                    resource: None,
                    place: Some(Place::Inside),
                    outcome: Outcome::Allow,
                }],
            };
            let perms = Permissions::compile(&spec).unwrap_or_else(|error| panic!("{error:?}"));
            let root = project("inside");
            let config = root.join("lua");
            std::fs::create_dir_all(&config).unwrap_or_else(|error| panic!("{error:?}"));
            let outside = [PathBuf::from(format!("/tmp/harn-lua-out-{name}"))];
            let outside_verdict = perms.verdict(&Query {
                tool: "write",
                command: None,
                paths: &outside,
                project: &root,
                config_dir: Some(&config),
                resource: "outside",
            });
            proptest::prop_assert_ne!(outside_verdict, Verdict::Allow);
            let config_paths = [config.join(format!("{name}.lua"))];
            let config_verdict = perms.verdict(&Query {
                tool: "write",
                command: None,
                paths: &config_paths,
                project: &root,
                config_dir: Some(&config),
                resource: "config",
            });
            proptest::prop_assert_ne!(config_verdict, Verdict::Allow);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}
