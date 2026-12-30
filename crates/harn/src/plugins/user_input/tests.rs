use std::sync::Arc;

use harn_protocol::v1;
use tokio_util::sync::CancellationToken;

use crate::turns::{InputPiece, PieceLane, StreamPiece};

use super::{InputAnswer, InputAnswerError, InputBroker, InputQuestion, parse_question};

fn joined<T>(result: Result<T, tokio::task::JoinError>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("task failed: {err}"),
    }
}

#[test]
fn parses_each_question_kind() {
    assert!(matches!(
        parse_question(&serde_json::json!({"prompt": "Name", "kind": "text"})),
        Ok(InputQuestion::Text { .. })
    ));
    assert!(matches!(
        parse_question(&serde_json::json!({
            "prompt": "Continue?",
            "kind": "boolean",
            "default": true
        })),
        Ok(InputQuestion::Boolean { default: true, .. })
    ));
    assert!(matches!(
        parse_question(&serde_json::json!({
            "prompt": "Color",
            "kind": "select",
            "options": [{"value": "red", "label": "Red"}]
        })),
        Ok(InputQuestion::Select { .. })
    ));
}

#[test]
fn rejects_invalid_options() {
    assert!(
        parse_question(&serde_json::json!({
            "prompt": "Color",
            "kind": "select",
            "options": [
                {"value": "red", "label": "Red"},
                {"value": "red", "label": "Again"}
            ]
        }))
        .is_err()
    );
}

#[test]
fn accepts_long_select_labels() {
    let label = "Display only — just the plugin's visible name (Plugin Name header, admin menu, readme title). Zero risk. No folder, file, namespace, or stored-key changes.";
    assert!(label.len() > 128);
    assert!(matches!(
        parse_question(&serde_json::json!({
            "prompt": "How far should the rename go?",
            "kind": "select",
            "options": [{"value": "display_only", "label": label}]
        })),
        Ok(InputQuestion::Select { .. })
    ));
}

#[test]
fn accepts_multiline_prompts_and_labels() {
    let prompt = "I found no saved plan.\n\nDo you want me to continue?";
    let question = parse_question(&serde_json::json!({
        "prompt": prompt,
        "kind": "select",
        "options": [
            {"value": "proceed", "label": "Yes\n\tWire the URLs"},
            {"value": "hold", "label": "No\r\nWait for the plan"}
        ]
    }));
    match question {
        Ok(InputQuestion::Select { prompt: kept, .. }) => assert_eq!(kept, prompt),
        Ok(_) => panic!("wrong question kind"),
        Err(err) => panic!("multiline question: {err}"),
    }
}

#[test]
fn rejects_control_characters_outside_line_breaks() {
    for arguments in [
        serde_json::json!({"prompt": "Color\u{1b}[2J", "kind": "text"}),
        serde_json::json!({"prompt": "Color\u{0}", "kind": "text"}),
        serde_json::json!({
            "prompt": "Color",
            "kind": "select",
            "options": [{"value": "r\ned", "label": "Red"}]
        }),
        serde_json::json!({
            "prompt": "Color",
            "kind": "select",
            "options": [{"value": "red", "label": "Red\u{7}"}]
        }),
    ] {
        assert!(parse_question(&arguments).is_err(), "{arguments}");
    }
}

#[tokio::test]
async fn a_malformed_question_returns_to_the_model() {
    use crate::turns::TurnPlugin;

    let plugin = super::UserInput::new(Arc::new(InputBroker::new()));
    let tools = plugin.tools();
    let Some(tool) = tools.first() else {
        panic!("missing ask_user tool");
    };
    let result = tool
        .call(serde_json::json!({"prompt": "Color", "kind": "select"}))
        .await;
    match result {
        Ok(value) => {
            assert_eq!(value["ok"], false);
            assert!(
                value["error"]
                    .as_str()
                    .is_some_and(|error| !error.is_empty())
            );
        }
        Err(err) => panic!("malformed question ended the turn: {err}"),
    }
}

#[tokio::test]
async fn answer_releases_the_waiting_tool() {
    let broker = Arc::new(InputBroker::new());
    let cancel = CancellationToken::new();
    let lane = Arc::new(PieceLane::new());
    broker.begin_turn("turn-1", cancel).await;
    broker.install_lane(Arc::clone(&lane)).await;
    let waiting = {
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            broker
                .request(InputQuestion::Text {
                    prompt: "Name".to_string(),
                })
                .await
        })
    };
    tokio::task::yield_now().await;
    let request_id = match lane.take().as_slice() {
        [StreamPiece::Input(InputPiece { request })] => request.request_id.clone(),
        _ => panic!("missing input request"),
    };
    match broker
        .answer(
            "turn-1",
            &request_id,
            Some(v1::answer_input::Answer::Text("Ada".to_string())),
        )
        .await
    {
        Ok(()) => {}
        Err(err) => panic!("answer: {err:?}"),
    }
    assert_eq!(
        joined(waiting.await),
        Ok(InputAnswer::Text("Ada".to_string()))
    );
}

#[tokio::test]
async fn multiple_requests_are_published_in_fifo_order() {
    let broker = Arc::new(InputBroker::new());
    let cancel = CancellationToken::new();
    let lane = Arc::new(PieceLane::new());
    broker.begin_turn("turn-1", cancel).await;
    broker.install_lane(Arc::clone(&lane)).await;

    let first = {
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            broker
                .request(InputQuestion::Text {
                    prompt: "First".to_string(),
                })
                .await
        })
    };
    tokio::task::yield_now().await;
    let second = {
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            broker
                .request(InputQuestion::Boolean {
                    prompt: "Second".to_string(),
                    default: false,
                })
                .await
        })
    };
    tokio::task::yield_now().await;

    let first_id = match lane.take().as_slice() {
        [StreamPiece::Input(InputPiece { request })] => request.request_id.clone(),
        _ => panic!("missing first input request"),
    };

    match broker
        .answer(
            "turn-1",
            &first_id,
            Some(v1::answer_input::Answer::Text("Ada".to_string())),
        )
        .await
    {
        Ok(()) => {}
        Err(err) => panic!("first answer: {err:?}"),
    }

    let second_id = match lane.take().as_slice() {
        [StreamPiece::Input(InputPiece { request })] => {
            assert_eq!(request.prompt, "Second");
            request.request_id.clone()
        }
        _ => panic!("missing second input request"),
    };
    match broker
        .answer(
            "turn-1",
            &second_id,
            Some(v1::answer_input::Answer::Boolean(true)),
        )
        .await
    {
        Ok(()) => {}
        Err(err) => panic!("second answer: {err:?}"),
    }

    assert_eq!(
        joined(first.await),
        Ok(InputAnswer::Text("Ada".to_string()))
    );
    assert_eq!(joined(second.await), Ok(InputAnswer::Boolean(true)));
}

#[tokio::test]
async fn invalid_answer_does_not_consume_the_request() {
    let broker = Arc::new(InputBroker::new());
    let cancel = CancellationToken::new();
    let lane = Arc::new(PieceLane::new());
    broker.begin_turn("turn-1", cancel).await;
    broker.install_lane(Arc::clone(&lane)).await;
    let waiting = {
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            broker
                .request(InputQuestion::Select {
                    prompt: "Color".to_string(),
                    options: vec![super::InputOption {
                        value: "red".to_string(),
                        label: "Red".to_string(),
                    }],
                })
                .await
        })
    };
    tokio::task::yield_now().await;
    let request_id = match lane.take().as_slice() {
        [StreamPiece::Input(InputPiece { request })] => request.request_id.clone(),
        _ => panic!("missing input request"),
    };
    assert_eq!(
        broker
            .answer(
                "turn-1",
                &request_id,
                Some(v1::answer_input::Answer::Text("red".to_string())),
            )
            .await,
        Err(InputAnswerError::Invalid)
    );
    match broker
        .answer(
            "turn-1",
            &request_id,
            Some(v1::answer_input::Answer::Select("red".to_string())),
        )
        .await
    {
        Ok(()) => {}
        Err(err) => panic!("answer: {err:?}"),
    }
    assert_eq!(
        joined(waiting.await),
        Ok(InputAnswer::Select("red".to_string()))
    );
}

#[tokio::test]
async fn cancellation_releases_the_waiting_tool() {
    let broker = Arc::new(InputBroker::new());
    let cancel = CancellationToken::new();
    let lane = Arc::new(PieceLane::new());
    broker.begin_turn("turn-1", cancel.clone()).await;
    broker.install_lane(lane).await;
    let waiting = {
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            broker
                .request(InputQuestion::Text {
                    prompt: "Name".to_string(),
                })
                .await
        })
    };
    tokio::task::yield_now().await;
    cancel.cancel();
    assert_eq!(joined(waiting.await), Err(super::InputWaitError::Cancelled));
}
