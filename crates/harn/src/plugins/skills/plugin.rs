use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};

use crate::prompting::{
    PromptContext, PromptSlot, PromptSlots, SkillOrigin, SkillTier, SkillWriteError, delete_skill,
    load_skill_catalog, skill_detail, upsert_skill,
};
use crate::turns::{ApprovalResourceProjector, PluginSpec, PluginTool, TurnPlugin};

pub(crate) const ID: &str = "skills";
const SPEC: PluginSpec = PluginSpec::new(ID, "Create, read, update, and delete Harn skills.");

const SKILLS_PROMPT: &str = "\
Harn skills live only in the Harn skill catalog. Manage them only with the `skill` tool. \
A skill is a reusable prompt body the user can invoke later by id (for example /pirate-story). \
When the user asks to create, update, delete, list, or inspect a skill, use only the `skill` tool. \
Do not use `write`, `apply_patch`, `shell`, `ls`, `grep`, or `ask_user` for skill work. \
Do not write files under `.cursor/skills`, `.claude/skills`, `docs/skills`, `~/.cursor`, or any other product skill path. \
Do not invent a skill file location. Do not ask where a skill should live. \
Default: Harn skills only. Write a Cursor, Claude, Codex, or other product skill file only when the user names that product or path. \
If the `skill` tool is missing, say that Harn cannot save a skill on this turn. Do not fall back to files. \
Use action `upsert` with tier `project` unless the user asks for a personal or user skill. \
Use action `list` or `get` to inspect the catalog. Use `delete` with an explicit tier. \
Do not tell the user a skill was saved until the `skill` tool result returns ok.";

const SKILL_DESCRIPTION: &str = "\
Default tool for Harn skill create, read, update, and delete. \
Use this for any skill request unless the user names another product skill format. \
Do not write skill files with other tools. \
Actions: list, get, upsert, delete. \
upsert and delete require tier user or project. \
A project skill with the same id wins lookup over a user skill. The user file stays. \
Deleting the project tier reveals the user skill again.";

pub(crate) struct Skills;

impl Skills {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl TurnPlugin for Skills {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        let mut registration = PluginTool::new(Arc::new(SkillTool));
        registration.approval_resource = Some(skill_action_resource());
        registration.approval_detail =
            Some("This tool can create, update, and delete skill files.");
        vec![registration]
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move {
            slots.add(PromptSlot::StablePlugin, SKILLS_PROMPT)?;
            slots.add(PromptSlot::DynamicPlugin, &catalog_note())
        })
    }
}

pub(super) struct SkillTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillRequest {
    action: String,
    id: Option<String>,
    tier: Option<String>,
    description: Option<String>,
    body: Option<String>,
}

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill".to_string(),
            description: Some(SKILL_DESCRIPTION.to_string()),
            static_tool: false,
            parameters_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "get", "upsert", "delete"]
                    },
                    "id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 64,
                        "description": "Skill id for get, upsert, or delete."
                    },
                    "tier": {
                        "type": "string",
                        "enum": ["user", "project"],
                        "description": "Write target for upsert and delete."
                    },
                    "description": {
                        "type": "string",
                        "maxLength": 512,
                        "description": "Front-matter description for upsert."
                    },
                    "body": {
                        "type": "string",
                        "maxLength": 65536,
                        "description": "Skill markdown body for upsert."
                    }
                },
                "required": ["action"]
            }),
        }
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let request: SkillRequest =
            serde_json::from_value(arguments).map_err(|_| invalid("invalid skill input"))?;
        match request.action.as_str() {
            "list" => list_skills(&request),
            "get" => get_skill(&request),
            "upsert" => upsert(&request),
            "delete" => remove(&request),
            _ => Err(invalid("unknown action")),
        }
    }
}

fn list_skills(request: &SkillRequest) -> Result<Value, ToolInvokeError> {
    if request.id.is_some()
        || request.tier.is_some()
        || request.description.is_some()
        || request.body.is_some()
    {
        return Err(invalid("list accepts only action"));
    }
    let skills = load_skill_catalog()
        .into_iter()
        .map(|entry| {
            json!({
                "id": entry.skill.id,
                "description": entry.skill.description,
                "tier": origin_label(entry.origin),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "skills": skills }))
}

fn get_skill(request: &SkillRequest) -> Result<Value, ToolInvokeError> {
    if request.tier.is_some() || request.description.is_some() || request.body.is_some() {
        return Err(invalid("get accepts only action and id"));
    }
    let id = required_id(request)?;
    let Some((skill, origin)) = skill_detail(id) else {
        return Err(write_error(SkillWriteError::NotFound));
    };
    Ok(json!({
        "id": skill.id,
        "description": skill.description,
        "body": skill.body,
        "tier": origin_label(origin),
    }))
}

fn upsert(request: &SkillRequest) -> Result<Value, ToolInvokeError> {
    let id = required_id(request)?;
    let tier = required_tier(request)?;
    let body = request
        .body
        .as_deref()
        .ok_or_else(|| invalid("body is required"))?;
    let description = request.description.as_deref().unwrap_or("");
    upsert_skill(tier, id, description, body).map_err(write_error)?;
    Ok(json!({
        "ok": true,
        "id": id.trim().to_ascii_lowercase(),
        "tier": tier_label(tier),
    }))
}

fn remove(request: &SkillRequest) -> Result<Value, ToolInvokeError> {
    if request.description.is_some() || request.body.is_some() {
        return Err(invalid("delete accepts only action, id, and tier"));
    }
    let id = required_id(request)?;
    let tier = required_tier(request)?;
    delete_skill(tier, id).map_err(write_error)?;
    Ok(json!({
        "ok": true,
        "id": id.trim().to_ascii_lowercase(),
        "tier": tier_label(tier),
    }))
}

fn required_id(request: &SkillRequest) -> Result<&str, ToolInvokeError> {
    request
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("id is required"))
}

fn required_tier(request: &SkillRequest) -> Result<SkillTier, ToolInvokeError> {
    match request.tier.as_deref() {
        Some("user") => Ok(SkillTier::User),
        Some("project") => Ok(SkillTier::Project),
        Some(_) => Err(invalid("tier must be user or project")),
        None => Err(invalid("tier is required")),
    }
}

fn origin_label(origin: SkillOrigin) -> &'static str {
    match origin {
        SkillOrigin::Builtin => "builtin",
        SkillOrigin::User => "user",
        SkillOrigin::Project => "project",
    }
}

fn tier_label(tier: SkillTier) -> &'static str {
    match tier {
        SkillTier::User => "user",
        SkillTier::Project => "project",
    }
}

fn skill_action_resource() -> ApprovalResourceProjector {
    Arc::new(|arguments: &Value| {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        format!("skill://{action}")
    })
}

pub(super) fn catalog_note() -> String {
    let skills = load_skill_catalog();
    let mut lines = String::from("Skills in the catalog:\n");
    if skills.is_empty() {
        lines.push_str("(none)\n");
        return lines;
    }
    for entry in skills.iter().take(64) {
        lines.push_str("- ");
        lines.push_str(&entry.skill.id);
        lines.push(' ');
        lines.push_str(origin_label(entry.origin));
        if !entry.skill.description.is_empty() {
            lines.push_str(" - ");
            lines.push_str(&clip(&entry.skill.description, 80));
        }
        lines.push('\n');
    }
    lines
}

fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out = trimmed
        .chars()
        .take(max.saturating_sub(1))
        .collect::<String>();
    out.push('…');
    out
}

fn invalid(message: &str) -> ToolInvokeError {
    ToolInvokeError::handler(message, Some("skill".to_string()))
}

fn write_error(error: SkillWriteError) -> ToolInvokeError {
    ToolInvokeError::handler(error.as_str(), Some("skill".to_string()))
}
