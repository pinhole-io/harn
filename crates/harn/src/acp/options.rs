//! Model and thinking options for one ACP connection.
//!
//! A live process remembers the last choice. A load restores the transcript choice.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use agent_client_protocol::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
};
use harn_protocol::v1::{self, session_entry::Body};

const MAX_TRACKED_SESSIONS: usize = 128;

pub(super) struct Choices {
    base_url: String,
    sessions: Mutex<Tracked>,
    titled: Mutex<Titles>,
}

#[derive(Clone)]
struct Choice {
    model: String,
    thinking: String,
    mode: i32,
}

struct Tracked {
    order: VecDeque<String>,
    values: HashMap<String, Choice>,
}

struct Titles {
    order: VecDeque<String>,
    values: HashSet<String>,
}

impl Choices {
    pub(super) fn new(base_url: String) -> Self {
        Self {
            base_url,
            sessions: Mutex::new(Tracked {
                order: VecDeque::new(),
                values: HashMap::new(),
            }),
            titled: Mutex::new(Titles {
                order: VecDeque::new(),
                values: HashSet::new(),
            }),
        }
    }

    pub(super) fn has_title(&self, session: &str) -> bool {
        self.titled
            .lock()
            .ok()
            .is_some_and(|titles| titles.values.contains(session))
    }

    pub(super) fn mark_titled(&self, session: &str) {
        if let Ok(mut titles) = self.titled.lock() {
            let Titles { order, values } = &mut *titles;
            retain(order, values, session);
        }
    }

    pub(super) fn forget(&self, session: &str) {
        if let Ok(mut choices) = self.sessions.lock() {
            choices.values.remove(session);
            choices.order.retain(|id| id != session);
        }
        if let Ok(mut titles) = self.titled.lock() {
            titles.values.remove(session);
            titles.order.retain(|id| id != session);
        }
    }

    /// Mode last set on this connection. The server snapshot does not carry one.
    pub(super) fn mode_name(&self, session: &str) -> &'static str {
        let mode = self.remembered(session).map(|choice| choice.mode);
        if mode == Some(harn_protocol::v1::SessionMode::Trusted as i32) {
            "trusted"
        } else {
            "ask"
        }
    }

    pub(super) fn store_mode(&self, session: &str, mode: &str) {
        let mode = match mode {
            "trusted" => harn_protocol::v1::SessionMode::Trusted as i32,
            "ask" => harn_protocol::v1::SessionMode::Ask as i32,
            _ => return,
        };
        let mut choice = match self.remembered(session) {
            Some(choice) => choice,
            None => Choice {
                model: String::new(),
                thinking: String::new(),
                mode,
            },
        };
        choice.mode = mode;
        self.remember(session, choice);
    }

    pub(super) async fn context_window(&self, session: &str) -> Option<u64> {
        let model = self.remembered(session)?.model;
        if model.is_empty() {
            return None;
        }
        if let Ok(list) = crate::client::fetch_model_list(&self.base_url).await
            && let Some(info) = list.details.iter().find(|info| info.id == model)
            && info.context_tokens > 0
        {
            return Some(u64::from(info.context_tokens));
        }
        let fallback = crate::runtime::context_window(&model);
        (fallback > 0).then_some(fallback)
    }

    /// Seed this session from the saved transcript before the picker is built.
    pub(super) async fn restore(&self, session: &str, entries: &[v1::SessionEntry], leaf_id: &str) {
        let (model, thinking) = saved_choice(entries, leaf_id);
        if model.is_none() && thinking.is_none() {
            return;
        }
        let mut choice = match self.remembered(session) {
            Some(choice) => choice,
            None => server_choice(&self.base_url).await,
        };
        if let Some(model) = model {
            choice.model = model;
        }
        if let Some(thinking) = thinking {
            choice.thinking = thinking;
        }
        self.remember(session, choice);
    }

    pub(super) async fn session_options(&self, session: &str) -> Vec<SessionConfigOption> {
        let preferred = match self.remembered(session) {
            Some(choice) => choice,
            None => server_choice(&self.base_url).await,
        };
        let advertised = match crate::client::fetch_model_list(&self.base_url).await {
            Ok(list) => advertise(&list, &preferred),
            Err(_) => held_model(&preferred),
        };
        let mut choice = advertised.choice;
        if let Some(current) = self.remembered(session) {
            choice.mode = current.mode;
        }
        self.remember(session, choice);
        advertised.options
    }

    pub(super) async fn store(&self, session: &str, config_id: &str, value: String) {
        let mut choice = match self.remembered(session) {
            Some(choice) => choice,
            None => server_choice(&self.base_url).await,
        };
        if let Some(current) = self.remembered(session) {
            choice.mode = current.mode;
        }
        if config_id == "model" {
            choice.model = value;
        } else {
            choice.thinking = value;
        }
        self.remember(session, choice);
    }

    fn remembered(&self, session: &str) -> Option<Choice> {
        self.sessions
            .lock()
            .ok()
            .and_then(|choices| choices.values.get(session).cloned())
    }

    fn remember(&self, session: &str, choice: Choice) {
        if let Ok(mut choices) = self.sessions.lock() {
            let Tracked { order, values } = &mut *choices;
            retain_map(order, values, session, choice);
        }
    }
}

fn retain(order: &mut VecDeque<String>, values: &mut HashSet<String>, session: &str) {
    if let Some(index) = order.iter().position(|id| id == session) {
        order.remove(index);
    }
    order.push_back(session.to_string());
    values.insert(session.to_string());
    while order.len() > MAX_TRACKED_SESSIONS {
        let Some(old) = order.pop_front() else {
            break;
        };
        if old != session {
            values.remove(&old);
        }
    }
}

fn retain_map(
    order: &mut VecDeque<String>,
    values: &mut HashMap<String, Choice>,
    session: &str,
    choice: Choice,
) {
    if let Some(index) = order.iter().position(|id| id == session) {
        order.remove(index);
    }
    order.push_back(session.to_string());
    values.insert(session.to_string(), choice);
    while order.len() > MAX_TRACKED_SESSIONS {
        let Some(old) = order.pop_front() else {
            break;
        };
        if old != session {
            values.remove(&old);
        }
    }
}

async fn server_choice(base_url: &str) -> Choice {
    match crate::client::fetch_server_info(base_url).await {
        Ok(info) => Choice {
            model: info.model,
            thinking: info.thinking,
            mode: harn_protocol::v1::SessionMode::Ask as i32,
        },
        Err(_) => Choice {
            model: String::new(),
            thinking: String::new(),
            mode: harn_protocol::v1::SessionMode::Ask as i32,
        },
    }
}

struct Advertised {
    options: Vec<SessionConfigOption>,
    choice: Choice,
}

/// The catalog request failed. Keep the model from `/v1/info` so the picker is not blank.
fn held_model(preferred: &Choice) -> Advertised {
    if preferred.model.is_empty() {
        return Advertised {
            options: Vec::new(),
            choice: preferred.clone(),
        };
    }
    let mut levels = Vec::new();
    if !preferred.thinking.is_empty() {
        levels.push(preferred.thinking.clone());
    }
    let list = harn_protocol::v1::ModelList {
        models: vec![preferred.model.clone()],
        details: vec![harn_protocol::v1::ModelInfo {
            id: preferred.model.clone(),
            context_tokens: 0,
            reasoning_levels: levels,
            embedding: false,
        }],
    };
    advertise(&list, preferred)
}

fn advertise(list: &harn_protocol::v1::ModelList, preferred: &Choice) -> Advertised {
    let models: Vec<&harn_protocol::v1::ModelInfo> = list
        .details
        .iter()
        .filter(|model| chat_model(model))
        .collect();
    let current_id = if !preferred.model.is_empty() {
        preferred.model.clone()
    } else if let Some(model) = models.first().copied() {
        model.id.clone()
    } else {
        return Advertised {
            options: Vec::new(),
            choice: preferred.clone(),
        };
    };
    let current = models.iter().copied().find(|model| model.id == current_id);
    let mut ids = models
        .iter()
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    if !ids.iter().any(|id| id == &current_id) {
        ids.insert(0, current_id.clone());
    }
    let mut options = vec![
        SessionConfigOption::select("model", "Model", current_id.clone(), select_values(&ids))
            .category(SessionConfigOptionCategory::Model),
    ];
    let levels = current
        .map(|model| model.reasoning_levels.clone())
        .unwrap_or_else(|| {
            if preferred.thinking.is_empty() {
                Vec::new()
            } else {
                vec![preferred.thinking.clone()]
            }
        });
    let thinking = if levels.iter().any(|level| level == &preferred.thinking) {
        preferred.thinking.clone()
    } else {
        levels.first().cloned().unwrap_or_default()
    };
    if !levels.is_empty() {
        options.push(
            SessionConfigOption::select(
                "thinking",
                "Thinking",
                thinking.clone(),
                select_values(&levels),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
    }
    Advertised {
        options,
        choice: Choice {
            model: current_id,
            thinking,
            mode: preferred.mode,
        },
    }
}

/// Last model and thinking on the active leaf path.
fn saved_choice(entries: &[v1::SessionEntry], leaf_id: &str) -> (Option<String>, Option<String>) {
    let path = leaf_path(entries, leaf_id);
    let mut model = None;
    let mut thinking = None;
    for entry in path {
        match entry.body.as_ref() {
            Some(Body::ModelChange(change)) if !change.model.is_empty() => {
                model = Some(change.model.clone());
            }
            Some(Body::ThinkingChange(change)) if !change.thinking_level.is_empty() => {
                thinking = Some(change.thinking_level.clone());
            }
            _ => {}
        }
    }
    (model, thinking)
}

fn leaf_path<'a>(entries: &'a [v1::SessionEntry], leaf_id: &str) -> Vec<&'a v1::SessionEntry> {
    if leaf_id.is_empty() {
        return entries.iter().collect();
    }
    let by_id: HashMap<&str, &v1::SessionEntry> = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut path = Vec::new();
    let mut current = leaf_id;
    let mut seen = HashSet::new();
    while let Some(entry) = by_id.get(current) {
        if !seen.insert(entry.id.as_str()) {
            break;
        }
        path.push(*entry);
        if entry.parent_id.is_empty() {
            break;
        }
        current = entry.parent_id.as_str();
        if path.len() > entries.len() {
            break;
        }
    }
    path.reverse();
    if path.is_empty() {
        entries.iter().collect()
    } else {
        path
    }
}

fn chat_model(model: &harn_protocol::v1::ModelInfo) -> bool {
    !model.embedding && !crate::turns::is_embedding_model(&model.id)
}

fn select_values(values: &[String]) -> Vec<SessionConfigSelectOption> {
    values
        .iter()
        .map(|value| SessionConfigSelectOption::new(value.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Choice, advertise, held_model};

    fn info(id: &str, embedding: bool) -> harn_protocol::v1::ModelInfo {
        harn_protocol::v1::ModelInfo {
            id: id.to_string(),
            context_tokens: 0,
            reasoning_levels: vec!["none".to_string(), "low".to_string()],
            embedding,
        }
    }

    #[test]
    fn a_saved_model_missing_from_the_catalog_stays_selected() {
        let list = harn_protocol::v1::ModelList {
            models: Vec::new(),
            details: vec![info("groq:llama", false), info("deepseek:chat", false)],
        };
        let selected = advertise(
            &list,
            &Choice {
                model: "openai:saved-thread".to_string(),
                thinking: "low".to_string(),
                mode: harn_protocol::v1::SessionMode::Ask as i32,
            },
        );
        assert_eq!(selected.choice.model, "openai:saved-thread");
        assert_eq!(selected.choice.thinking, "low");
    }

    #[test]
    fn saved_choice_reads_the_leaf_path() {
        let entries = vec![
            entry(
                "1",
                "",
                harn_protocol::v1::session_entry::Body::ModelChange(
                    harn_protocol::v1::SessionModelChange {
                        model: "openai:old".to_string(),
                    },
                ),
            ),
            entry(
                "2",
                "1",
                harn_protocol::v1::session_entry::Body::ThinkingChange(
                    harn_protocol::v1::SessionThinkingChange {
                        thinking_level: "high".to_string(),
                    },
                ),
            ),
            entry(
                "3",
                "2",
                harn_protocol::v1::session_entry::Body::ModelChange(
                    harn_protocol::v1::SessionModelChange {
                        model: "openai:saved-thread".to_string(),
                    },
                ),
            ),
            entry(
                "4",
                "1",
                harn_protocol::v1::session_entry::Body::ModelChange(
                    harn_protocol::v1::SessionModelChange {
                        model: "openai:other-branch".to_string(),
                    },
                ),
            ),
        ];
        let (model, thinking) = super::saved_choice(&entries, "3");
        assert_eq!(model.as_deref(), Some("openai:saved-thread"));
        assert_eq!(thinking.as_deref(), Some("high"));
    }

    fn entry(
        id: &str,
        parent_id: &str,
        body: harn_protocol::v1::session_entry::Body,
    ) -> harn_protocol::v1::SessionEntry {
        harn_protocol::v1::SessionEntry {
            id: id.to_string(),
            parent_id: parent_id.to_string(),
            timestamp: String::new(),
            body: Some(body),
        }
    }

    #[test]
    fn model_option_keeps_the_selected_chat_model() {
        let list = harn_protocol::v1::ModelList {
            models: Vec::new(),
            details: vec![
                info("groq:embedding:*", false),
                info("groq:llama", false),
                info("deepseek:chat", false),
            ],
        };
        let selected = advertise(
            &list,
            &Choice {
                model: "deepseek:chat".to_string(),
                thinking: "low".to_string(),
                mode: harn_protocol::v1::SessionMode::Trusted as i32,
            },
        );
        assert_eq!(selected.choice.model, "deepseek:chat");
        assert_eq!(selected.choice.thinking, "low");
        let fallback = advertise(
            &list,
            &Choice {
                model: String::new(),
                thinking: String::new(),
                mode: harn_protocol::v1::SessionMode::Ask as i32,
            },
        );
        assert_eq!(fallback.choice.model, "groq:llama");
        assert_eq!(fallback.choice.thinking, "none");
        assert_eq!(
            selected.choice.mode,
            harn_protocol::v1::SessionMode::Trusted as i32
        );
    }

    #[test]
    fn a_missing_catalog_keeps_the_current_model() {
        let held = held_model(&Choice {
            model: "openai:gpt-6-luna".to_string(),
            thinking: "low".to_string(),
            mode: harn_protocol::v1::SessionMode::Ask as i32,
        });
        assert_eq!(held.choice.model, "openai:gpt-6-luna");
        assert_eq!(held.choice.thinking, "low");
        assert_eq!(held.options.len(), 2);
        let empty = held_model(&Choice {
            model: String::new(),
            thinking: String::new(),
            mode: harn_protocol::v1::SessionMode::Ask as i32,
        });
        assert!(empty.options.is_empty());
        assert!(empty.choice.model.is_empty());
    }

    #[test]
    fn tracked_sessions_and_titles_stay_bounded() {
        let choices = super::Choices::new("http://127.0.0.1:9".to_string());
        let limit = super::MAX_TRACKED_SESSIONS;
        for index in 0..(limit + 10) {
            let id = format!("{index:x}");
            choices.remember(
                &id,
                super::Choice {
                    model: "m".to_string(),
                    thinking: String::new(),
                    mode: harn_protocol::v1::SessionMode::Ask as i32,
                },
            );
            choices.mark_titled(&id);
        }
        let sessions = match choices.sessions.lock() {
            Ok(guard) => guard.values.len(),
            Err(_) => panic!("choices lock"),
        };
        let titles = match choices.titled.lock() {
            Ok(guard) => guard.values.len(),
            Err(_) => panic!("titles lock"),
        };
        assert_eq!(sessions, limit);
        assert_eq!(titles, limit);
        assert!(choices.has_title(&format!("{:x}", limit + 9)));
        assert!(!choices.has_title("0"));
    }
}
