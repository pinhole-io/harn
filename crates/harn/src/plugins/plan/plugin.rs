use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use notepad::{PlanCatalogItem, PlanToolState, plan_agent_tool, plan_registry_state};
use serde_json::{Map, Value, json};
use tokio::sync::RwLock;

use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{
    ApprovalResourceProjector, PluginSpec, PluginTool, RuntimePluginContext, StartedRuntime,
    TurnError, TurnPlugin,
};

pub(crate) const ID: &str = "plan";
const SPEC: PluginSpec = PluginSpec::new(ID, "Save and update implementation plans.");

const PLAN_PROMPT: &str = "\
Saved plans live only in the plan registry, through the `plan` tool. \
A plan id is the plan number, such as 1. A task id is the task number, such as 1. \
A plan id is real only when the saved-plan list names it, or a `plan` result in this turn returns it. \
Do not tell the user a plan was created, updated, or rewritten until that result returns the id. \
Do not invent a plan id. Do not put the plan only in the chat. \
If this turn has no `plan` tool, say that a saved plan cannot be written on this turn. \
When the user asks to create a plan and the tool is available, call `commit` before the reply. \
Write overview as the full plan document in markdown: a goal, named sections, steps, and tests. \
Each task title is the short to-do label. Keep each title to one short line. \
Put extra detail for a task in description. Do not put the plan body in the task titles. \
When the user asks to revise a whole plan, call `update`. \
A full overview rewrite is `replace_overview`. A spot overview edit is `replace_excerpt`. \
Use `append_overview` only for new overview text at the end. Use `add_note` for notes. \
Use `delete` to remove a plan the user no longer wants. \
When the user asks to execute a saved plan, `get` that id and do its tasks. \
Mark finished tasks with `update_task` (task status) and set the plan status with `set_status` (plan status). \
Do not say the plan or its tasks are completed until `update_task` and `set_status` return that status.";

pub(crate) struct Plans {
    state: Arc<PlanToolState>,
    reply_checks: bool,
}

impl Plans {
    pub(crate) fn new(persist_path: PathBuf) -> Self {
        let registry = match notepad::PlanRegistry::load(&persist_path) {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(error = %error, "failed to load plan registry");
                notepad::PlanRegistry::new()
            }
        };
        Self {
            state: plan_registry_state(
                Arc::new(RwLock::new(registry)),
                persist_path,
                None,
                None,
                None,
            ),
            reply_checks: true,
        }
    }
}

impl TurnPlugin for Plans {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a RuntimePluginContext,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>>
    {
        Box::pin(async move {
            Ok(StartedRuntime::Replace(Arc::new(Self {
                state: Arc::clone(&self.state),
                reply_checks: context.primary_conversation,
            })))
        })
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        let mut registration = PluginTool::new(plan_agent_tool(Arc::clone(&self.state)));
        registration.retry_policy = notepad::plan_tool_retry_policy();
        registration.approval_resource = Some(plan_action_resource());
        registration.approval_detail =
            Some("This tool can create, update, and delete saved implementation plans.");
        registration.audit_arguments = Some(Arc::new(plan_audit));
        registration.audit_result = Some(Arc::new(plan_audit_result));
        vec![registration]
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move {
            slots.add(PromptSlot::StablePlugin, PLAN_PROMPT)?;
            let items = self.state.catalog().await;
            slots.add(PromptSlot::DynamicPlugin, &catalog_note(&items))
        })
    }

    fn correct_reply<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        if !self.reply_checks {
            return Box::pin(async { None });
        }
        Box::pin(async move {
            let items = self.state.catalog().await;
            let mut known = HashSet::new();
            let mut statuses = HashMap::new();
            for item in items {
                let id = item.public_id.to_ascii_uppercase();
                statuses.insert(id.clone(), item.status);
                known.insert(id);
            }
            let missing = unknown_plan_claims(text, &known);
            let stale = false_completion_claims(text, &statuses);
            match (missing.is_empty(), stale.is_empty()) {
                (true, true) => None,
                (false, true) => Some(correction(&missing)),
                (true, false) => Some(status_correction(&stale)),
                (false, false) => Some(format!(
                    "{}\n\n{}",
                    correction(&missing),
                    status_correction(&stale)
                )),
            }
        })
    }
}

fn plan_action_resource() -> ApprovalResourceProjector {
    Arc::new(|arguments: &serde_json::Value| {
        let action = arguments
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        format!("plan://{action}")
    })
}

fn catalog_note(items: &[PlanCatalogItem]) -> String {
    let mut lines = String::from("Saved plans in the registry:\n");
    if items.is_empty() {
        lines.push_str("(none)\n");
        return lines;
    }
    let shown = items.len().min(20);
    let start = items.len() - shown;
    for item in &items[start..] {
        lines.push_str("- ");
        lines.push_str(&item.public_id);
        lines.push(' ');
        lines.push_str(item.status);
        lines.push_str(" - ");
        lines.push_str(&clip(&item.title, 80));
        lines.push('\n');
    }
    if start > 0 {
        lines.push_str(&format!("({start} older plans omitted)\n"));
    }
    lines
}

fn plan_audit(value: &Value) -> Value {
    let mut out = Map::new();
    copy_string(value, &mut out, "action", 32);
    copy_string(value, &mut out, "plan_id", 64);
    copy_string(value, &mut out, "title", 120);
    copy_string(value, &mut out, "status", 32);
    copy_string(value, &mut out, "message", 160);
    if let Some(count) = value.get("count").and_then(Value::as_u64) {
        out.insert("count".to_string(), json!(count));
    }
    if let Some(tasks) = task_titles(value.get("tasks")) {
        out.insert("tasks".to_string(), Value::Array(tasks));
    }
    if let Some(plans) = value.get("plans").and_then(Value::as_array) {
        let listed: Vec<Value> = plans
            .iter()
            .take(8)
            .map(|plan| {
                json!({
                    "id": clip(plan.get("id").and_then(Value::as_str).unwrap_or(""), 16),
                    "title": clip(plan.get("title").and_then(Value::as_str).unwrap_or(""), 80),
                    "status": clip(plan.get("status").and_then(Value::as_str).unwrap_or(""), 32),
                })
            })
            .collect();
        if !listed.is_empty() {
            out.insert("plans".to_string(), Value::Array(listed));
        }
    }
    Value::Object(out)
}

fn plan_audit_result(request: &Value, result: &Value) -> Value {
    let mut merged = Map::new();
    if let Some(object) = request.as_object() {
        merged.extend(object.clone());
    }
    if let Some(object) = result.as_object() {
        for key in [
            "plan_id", "title", "status", "message", "count", "tasks", "plans",
        ] {
            if let Some(value) = object.get(key) {
                merged.insert(key.to_string(), value.clone());
            }
        }
    }
    plan_audit(&Value::Object(merged))
}

fn task_titles(value: Option<&Value>) -> Option<Vec<Value>> {
    let tasks = value?.as_array()?;
    let titles: Vec<Value> = tasks
        .iter()
        .take(8)
        .filter_map(|task| {
            let title = task
                .as_str()
                .or_else(|| task.get("title").and_then(Value::as_str))?;
            let clipped = clip(title, 80);
            if clipped.is_empty() {
                None
            } else {
                Some(Value::String(clipped))
            }
        })
        .collect();
    if titles.is_empty() {
        None
    } else {
        Some(titles)
    }
}

fn copy_string(from: &Value, to: &mut Map<String, Value>, key: &str, max: usize) {
    let Some(text) = from.get(key).and_then(Value::as_str) else {
        return;
    };
    let clipped = clip(text, max);
    if !clipped.is_empty() {
        to.insert(key.to_string(), Value::String(clipped));
    }
}

fn clip(value: &str, max: usize) -> String {
    let trimmed = value.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let clipped: String = trimmed.chars().take(max).collect();
    format!("{clipped}…")
}

struct CitedPlanId {
    token: String,
    byte_start: usize,
    byte_end: usize,
}

fn cited_plan_ids(text: &str) -> Vec<CitedPlanId> {
    let mut found = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut index = 0;
    while index < chars.len() {
        if !is_plan_id_char(chars[index].1) {
            index += 1;
            continue;
        }
        let start = index;
        while index < chars.len() && is_plan_id_char(chars[index].1) {
            index += 1;
        }
        if index - start != notepad::PUBLIC_ID_LENGTH {
            continue;
        }
        let bounded = start == 0 || !chars[start - 1].1.is_ascii_alphanumeric();
        let bounded_end = index == chars.len() || !chars[index].1.is_ascii_alphanumeric();
        if !bounded || !bounded_end {
            continue;
        }
        let byte_start = chars[start].0;
        let byte_end = chars
            .get(index)
            .map(|(byte, _)| *byte)
            .unwrap_or(text.len());
        let raw = &text[byte_start..byte_end];
        if raw.bytes().any(|byte| byte.is_ascii_lowercase()) {
            continue;
        }
        let token = raw.to_ascii_uppercase();
        if notepad::is_public_plan_id(&token) {
            found.push(CitedPlanId {
                token,
                byte_start,
                byte_end,
            });
        }
    }
    found
}

/// Public plan ids the reply treats as saved, which are absent from `known`.
pub(super) fn unknown_plan_claims(text: &str, known: &HashSet<String>) -> Vec<String> {
    let mut found = Vec::new();
    for cite in cited_plan_ids(text) {
        if known.contains(&cite.token) {
            continue;
        }
        if !mentions_plan(text, cite.byte_start) || denies_claim(text, cite.byte_end) {
            continue;
        }
        if !found.contains(&cite.token) {
            found.push(cite.token);
        }
    }
    found
}

/// Known plans the reply calls completed while the registry has another status.
pub(super) fn false_completion_claims(
    text: &str,
    statuses: &HashMap<String, &'static str>,
) -> Vec<(String, &'static str)> {
    let mut found = Vec::new();
    for cite in cited_plan_ids(text) {
        let Some(status) = statuses.get(&cite.token).copied() else {
            continue;
        };
        if status == "completed" || !claims_completed(text, cite.byte_start, cite.byte_end) {
            continue;
        }
        if found.iter().any(|(id, _)| id == &cite.token) {
            continue;
        }
        found.push((cite.token, status));
    }
    found
}

fn claims_completed(text: &str, byte_start: usize, byte_end: usize) -> bool {
    let from = char_floor(text, byte_start.saturating_sub(180));
    let to = char_ceil(text, byte_end.saturating_add(180).min(text.len()));
    let window = normalize_claim(&text[from..to]);
    if hedges_completion(&window) {
        return false;
    }
    asserts_completion(&window)
}

fn normalize_claim(window: &str) -> String {
    let mut raw = String::with_capacity(window.len());
    for ch in window.chars() {
        if ch == '*' || ch == '`' || ch == '_' {
            raw.push(' ');
        } else {
            raw.push(ch);
        }
    }
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn hedges_completion(window: &str) -> bool {
    window.contains("should be")
        || window.contains("still shows")
        || window.contains("still active")
        || window.contains("not called")
        || window.contains("have not")
        || window.contains("has not")
        || window.contains("did not")
        || window.contains("not completed")
        || window.contains("not marked")
        || window.contains("discrepancy")
}

fn asserts_completion(window: &str) -> bool {
    window.contains("marked completed")
        || window.contains("marked done")
        || window.contains("tasks complete")
        || window.contains("tasks completed")
        || window.contains("tasks are complete")
        || window.contains("tasks are completed")
        || window.contains("plan is completed")
        || window.contains("plan completed")
        || window.contains("now completed")
}

fn is_plan_id_char(ch: char) -> bool {
    if !ch.is_ascii() {
        return false;
    }
    let upper = ch.to_ascii_uppercase();
    let sample: String = std::iter::repeat_n(upper, notepad::PUBLIC_ID_LENGTH).collect();
    notepad::is_public_plan_id(&sample)
}

fn mentions_plan(text: &str, byte_start: usize) -> bool {
    let from = char_floor(text, byte_start.saturating_sub(48));
    let slice = &text[from..byte_start];
    let sentence_start = slice
        .rfind(['.', '!', '?', '\n'])
        .map(|idx| idx + 1)
        .unwrap_or(0);
    let window = slice[sentence_start..].to_ascii_lowercase();
    window
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|word| word == "plan" || word == "plans")
}

fn denies_claim(text: &str, byte_end: usize) -> bool {
    let to = char_ceil(text, byte_end.saturating_add(64).min(text.len()));
    let window = text[byte_end..to].to_ascii_lowercase();
    window.contains("not found")
        || window.contains("does not exist")
        || window.contains("not in the")
        || window.contains("is not among")
}

fn status_correction(stale: &[(String, &str)]) -> String {
    if stale.len() == 1 {
        let (id, status) = &stale[0];
        return format!(
            "Saved plan check: `{id}` is `{status}` in the plan registry. This reply says it is completed."
        );
    }
    let parts = stale
        .iter()
        .map(|(id, status)| format!("`{id}` is `{status}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Saved plan check: {parts} in the plan registry. This reply says those plans are completed."
    )
}

fn correction(missing: &[String]) -> String {
    let ids = missing
        .iter()
        .map(|id| format!("`{id}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if missing.len() == 1 {
        format!(
            "Saved plan check: {ids} is not in the plan registry. That id was not created or updated."
        )
    } else {
        format!(
            "Saved plan check: {ids} are not in the plan registry. Those ids were not created or updated."
        )
    }
}

fn char_floor(text: &str, mut index: usize) -> usize {
    if index > text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn char_ceil(text: &str, mut index: usize) -> usize {
    if index > text.len() {
        index = text.len();
    }
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}
