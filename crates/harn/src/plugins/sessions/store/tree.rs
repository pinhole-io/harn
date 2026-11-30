//! Active path, model context, and the compaction cut.

use super::format::{Body, Entry, KEEP_RECENT_TOKENS, StoredImage, estimate_tokens};
use super::{Session, SessionError};
use crate::turns::ModelBudget;

/// One user or assistant message the provider will see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectedMessage {
    pub(crate) role: ProjectedRole,
    pub(crate) text: String,
    pub(crate) images: Vec<StoredImage>,
}

/// Role in a [`ProjectedMessage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectedRole {
    /// Text from the caller.
    User,
    /// Text from the model.
    Assistant,
}

/// What the next model call should see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Projection {
    /// User and assistant text on the compacted path.
    pub(crate) messages: Vec<ProjectedMessage>,
    /// Compaction and branch summaries. The caller appends this to the system prompt.
    pub(crate) system_note: String,
    /// Latest model on the raw leaf path.
    pub(crate) model: Option<String>,
    /// Latest thinking level on the raw leaf path.
    pub(crate) thinking: Option<String>,
}

/// Where a compaction splits the active path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    /// Text the summary call should read.
    pub(crate) older_text: String,
    /// First entry that stays after the summary. `None` keeps nothing.
    pub(crate) first_kept_id: Option<String>,
    /// Estimated tokens before this compaction.
    pub(crate) tokens_before: u32,
}

struct Visible {
    role: ProjectedRole,
    text: String,
    images: Vec<StoredImage>,
}

impl Session {
    /// Model context for the current leaf.
    pub(crate) fn projection(&self) -> Projection {
        let path = self.walk(self.leaf_id.as_deref());
        let context = context_entries(&path);
        Projection {
            messages: visible(&context)
                .into_iter()
                .map(|item| ProjectedMessage {
                    role: item.role,
                    text: item.text,
                    images: item.images,
                })
                .collect(),
            system_note: system_note(&context),
            model: latest_model(&path),
            thinking: latest_thinking(&path),
        }
    }

    /// True when the projected context is above the compact line.
    pub(crate) fn over_budget(&self, budget: ModelBudget) -> bool {
        self.context_tokens() > budget.context_tokens.saturating_sub(budget.output_reserve)
    }

    /// Choose the older span a compaction should replace.
    ///
    /// A short path returns [`SessionError::NothingToCompact`].
    pub(crate) fn plan_cut(&self) -> Result<Cut, SessionError> {
        let path = self.walk(self.leaf_id.as_deref());
        let context = context_entries(&path);
        let messages = cut_visible(&context);
        if messages.is_empty() {
            return Err(SessionError::NothingToCompact);
        }
        let tokens_before = self.context_tokens();
        let mut kept = 0u32;
        let mut cut_at = messages.len();
        for index in (0..messages.len()).rev() {
            let tokens = estimate_tokens(&messages[index].text);
            if tokens > KEEP_RECENT_TOKENS || kept.saturating_add(tokens) > KEEP_RECENT_TOKENS {
                cut_at = index + 1;
                break;
            }
            kept = kept.saturating_add(tokens);
            cut_at = index;
        }
        while cut_at < messages.len() && messages[cut_at].role != ProjectedRole::User {
            cut_at += 1;
        }
        if cut_at >= messages.len() {
            return Ok(Cut {
                older_text: join_visible(&messages),
                first_kept_id: None,
                tokens_before,
            });
        }
        if cut_at == 0 {
            // Visible text fits the keep window, but measured prompt size can
            // still be over budget. Keep only the last user turn.
            return force_tail_cut(&messages, tokens_before);
        }
        Ok(Cut {
            older_text: join_visible(&messages[..cut_at]),
            first_kept_id: Some(messages[cut_at].id.clone()),
            tokens_before,
        })
    }

    /// Text on the abandoned path after its common ancestor with `entry_id`.
    ///
    /// The caller uses this text only when the user requests a branch summary.
    pub(crate) fn abandoned_text(&self, entry_id: &str) -> Result<String, SessionError> {
        if !self.index.contains_key(entry_id) {
            return Err(SessionError::NotFound);
        }
        let path = self.walk(self.leaf_id.as_deref());
        let target_path = self.walk(Some(entry_id));
        let common_index = target_path
            .iter()
            .rev()
            .find_map(|target| path.iter().position(|entry| entry.id == target.id));
        let start = common_index.map_or(0, |index| index + 1);
        let mut parts = Vec::new();
        for entry in path.iter().skip(start) {
            if let Some(text) = entry_text(entry) {
                parts.push(text);
            }
        }
        Ok(parts.join("\n"))
    }

    pub(super) fn walk<'a>(&'a self, leaf: Option<&str>) -> Vec<&'a Entry> {
        let Some(start) = leaf else {
            return Vec::new();
        };
        if !self.index.contains_key(start) {
            return Vec::new();
        }
        let mut reversed = Vec::new();
        let mut cursor = start.to_string();
        let mut guard = 0usize;
        loop {
            if guard > self.entries.len() {
                break;
            }
            guard += 1;
            let Some(index) = self.index.get(&cursor).copied() else {
                break;
            };
            let Some(entry) = self.entries.get(index) else {
                break;
            };
            reversed.push(entry);
            let Some(parent) = entry.parent_id.as_ref() else {
                break;
            };
            if parent == &entry.id || !self.index.contains_key(parent) {
                break;
            }
            cursor = parent.clone();
        }
        reversed.reverse();
        reversed
    }

    fn context_tokens(&self) -> u32 {
        // Use the durable projection only. Assistant `prompt_tokens` include
        // in-turn tool traffic that never re-enters the next request, and that
        // inflation was forcing compaction that wiped visible history.
        let path = self.walk(self.leaf_id.as_deref());
        let context = context_entries(&path);
        let mut tokens = estimate_tokens(&system_note(&context));
        for entry in &context {
            match &entry.body {
                Body::User {
                    text,
                    model_text,
                    images,
                    ..
                } => {
                    let shown = model_text.as_deref().unwrap_or(text.as_str());
                    tokens = tokens.saturating_add(estimate_tokens(shown));
                    tokens = tokens.saturating_add(images.iter().map(image_tokens).sum::<u32>());
                }
                Body::Assistant { text, .. } => {
                    tokens = tokens.saturating_add(estimate_tokens(text));
                }
                _ => {}
            }
        }
        tokens
    }
}

/// Keep the last user message and everything after it.
fn force_tail_cut(messages: &[CutMessage], tokens_before: u32) -> Result<Cut, SessionError> {
    if messages.len() < 2 {
        return Err(SessionError::NothingToCompact);
    }
    let mut keep = messages.len() - 1;
    while keep > 0 && messages[keep].role != ProjectedRole::User {
        keep -= 1;
    }
    if keep == 0 {
        return Ok(Cut {
            older_text: join_visible(messages),
            first_kept_id: None,
            tokens_before,
        });
    }
    Ok(Cut {
        older_text: join_visible(&messages[..keep]),
        first_kept_id: Some(messages[keep].id.clone()),
        tokens_before,
    })
}

fn context_entries<'a>(path: &[&'a Entry]) -> Vec<&'a Entry> {
    let Some(index) = path
        .iter()
        .rposition(|entry| matches!(entry.body, Body::Compaction { .. }))
    else {
        return path.to_vec();
    };
    let Some(compaction) = path.get(index).copied() else {
        return path.to_vec();
    };
    let first_kept = match &compaction.body {
        Body::Compaction { first_kept_id, .. } => first_kept_id.as_str(),
        _ => "",
    };
    let mut out = vec![compaction];
    let mut found = false;
    for entry in path.iter().take(index) {
        if entry.id == first_kept {
            found = true;
        }
        if found {
            out.push(entry);
        }
    }
    out.extend_from_slice(&path[index + 1..]);
    out
}

struct CutMessage {
    id: String,
    role: ProjectedRole,
    text: String,
    image_names: Vec<String>,
}

fn cut_visible(entries: &[&Entry]) -> Vec<CutMessage> {
    let mut messages = Vec::new();
    for entry in entries {
        match &entry.body {
            Body::User {
                text,
                model_text,
                images,
                ..
            } => messages.push(CutMessage {
                id: entry.id.clone(),
                role: ProjectedRole::User,
                text: model_text.clone().unwrap_or_else(|| text.clone()),
                image_names: images.iter().map(|image| image.filename.clone()).collect(),
            }),
            Body::Assistant { text, .. } => messages.push(CutMessage {
                id: entry.id.clone(),
                role: ProjectedRole::Assistant,
                text: text.clone(),
                image_names: Vec::new(),
            }),
            _ => {}
        }
    }
    messages
}

fn visible(entries: &[&Entry]) -> Vec<Visible> {
    let mut messages = Vec::new();
    for entry in entries {
        match &entry.body {
            Body::User {
                text,
                model_text,
                images,
                ..
            } => messages.push(Visible {
                role: ProjectedRole::User,
                text: model_text.clone().unwrap_or_else(|| text.clone()),
                images: images.clone(),
            }),
            Body::Assistant { text, .. } => messages.push(Visible {
                role: ProjectedRole::Assistant,
                text: text.clone(),
                images: Vec::new(),
            }),
            _ => {}
        }
    }
    messages
}

fn system_note(entries: &[&Entry]) -> String {
    let mut parts = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match &entry.body {
            Body::Compaction { summary, .. } if index == 0 && !summary.is_empty() => {
                parts.push(format!("Previous conversation summary:\n{summary}"));
            }
            Body::Branch { summary, .. } if !summary.is_empty() => {
                parts.push(format!("Abandoned branch:\n{summary}"));
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn latest_model(path: &[&Entry]) -> Option<String> {
    let mut model = None;
    for entry in path {
        if let Body::Model { model: next } = &entry.body {
            model = Some(next.clone());
        }
    }
    model
}

fn latest_thinking(path: &[&Entry]) -> Option<String> {
    let mut level = None;
    for entry in path {
        if let Body::Thinking { level: next } = &entry.body {
            level = Some(next.clone());
        }
    }
    level
}

fn join_visible(messages: &[CutMessage]) -> String {
    let mut parts = Vec::new();
    for message in messages {
        let role = match message.role {
            ProjectedRole::User => "user",
            ProjectedRole::Assistant => "assistant",
        };
        parts.push(format!(
            "{role}: {}",
            display_names(&message.text, &message.image_names)
        ));
    }
    parts.join("\n")
}

fn entry_text(entry: &Entry) -> Option<String> {
    match &entry.body {
        Body::User { text, images, .. } => Some(display_text(text, images)),
        Body::Assistant { text, .. } => Some(text.clone()),
        Body::Tool { name, phase, .. } => Some(format!("tool {phase} {name}")),
        Body::Failure { text, .. } => Some(text.clone()),
        Body::Compaction { summary, .. } | Body::Branch { summary, .. } => Some(summary.clone()),
        Body::Model { model } => Some(format!("model {model}")),
        Body::Thinking { level } => Some(format!("thinking {level}")),
    }
}

fn display_names(text: &str, image_names: &[String]) -> String {
    let mut displayed = text.to_string();
    for name in image_names {
        if !displayed.is_empty() {
            displayed.push('\n');
        }
        displayed.push_str("[image: ");
        displayed.push_str(name);
        displayed.push(']');
    }
    displayed
}

fn display_text(text: &str, images: &[StoredImage]) -> String {
    let mut displayed = text.to_string();
    for image in images {
        if !displayed.is_empty() {
            displayed.push('\n');
        }
        displayed.push_str("[image: ");
        displayed.push_str(&image.filename);
        displayed.push(']');
    }
    displayed
}

fn image_tokens(image: &StoredImage) -> u32 {
    1_024u32.saturating_add(u32::try_from(image.data.len() / 4_096).unwrap_or(u32::MAX))
}
