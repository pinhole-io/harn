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
