use std::sync::Arc;

use super::{Body, Entry, StoredImage, entry_from_line};
use base64::Engine;
use jiff::Timestamp;

mod limit_tests;

fn image() -> StoredImage {
    StoredImage {
        data: match base64::engine::general_purpose::STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
        ) {
            Ok(data) => Arc::from(data),
            Err(err) => panic!("test image: {err}"),
        },
        media_type: "image/png".to_string(),
        filename: "pasted-image.png".to_string(),
    }
}

#[test]
fn image_bytes_round_trip_through_jsonl() {
    let entry = Entry {
        id: "entry".to_string(),
        parent_id: None,
        timestamp: Timestamp::now().to_string(),
        body: Body::User {
            text: "describe this".to_string(),
            model_text: None,
            images: vec![image()],
            command_id: String::new(),
        },
    };
    let line = entry.to_line();
    let encoded = match serde_json::to_string(&line) {
        Ok(encoded) => encoded,
        Err(err) => panic!("encode line: {err}"),
    };
    assert!(encoded.contains("\"mediaType\":\"image/png\""));
    assert!(encoded.contains("\"data\":\"iVBORw0KGgo"));
    let decoded = match serde_json::from_str(&encoded) {
        Ok(decoded) => decoded,
        Err(err) => panic!("decode line: {err}"),
    };
    let restored = match entry_from_line(decoded) {
        Ok(restored) => restored,
        Err(()) => panic!("restore entry"),
    };
    assert_eq!(restored, entry);
}

#[test]
fn command_id_round_trips_on_message_roles() {
    for body in [
        Body::User {
            text: "hi".to_string(),
            model_text: None,
            images: Vec::new(),
            command_id: "cmd-user".to_string(),
        },
        Body::Assistant {
            text: "hello".to_string(),
            model: Some("openai:test".to_string()),
            thinking: None,
            reasoning: None,
            prompt_tokens: None,
            cached_tokens: None,
            command_id: "cmd-assistant".to_string(),
        },
        Body::Tool {
            name: "read".to_string(),
            phase: "call".to_string(),
            ok: true,
            error: String::new(),
            arguments: "{}".to_string(),
            command_id: "cmd-tool".to_string(),
            call_id: "call-1".to_string(),
            result: String::new(),
        },
    ] {
        let entry = Entry {
            id: "entry".to_string(),
            parent_id: None,
            timestamp: Timestamp::now().to_string(),
            body,
        };
        let encoded = match serde_json::to_string(&entry.to_line()) {
            Ok(encoded) => encoded,
            Err(err) => panic!("encode: {err}"),
        };
        assert!(encoded.contains("\"commandId\":\"cmd-"));
        let decoded = match serde_json::from_str(&encoded) {
            Ok(decoded) => decoded,
            Err(err) => panic!("decode: {err}"),
        };
        let restored = match entry_from_line(decoded) {
            Ok(restored) => restored,
            Err(()) => panic!("restore"),
        };
        assert_eq!(restored, entry);
    }
}

#[test]
fn message_without_command_id_still_loads() {
    let raw = r#"{"type":"message","id":"e1","parentId":null,"timestamp":"1970-01-01T00:00:00.000Z","message":{"role":"user","text":"hi"}}"#;
    let decoded = match serde_json::from_str(raw) {
        Ok(decoded) => decoded,
        Err(err) => panic!("decode: {err}"),
    };
    let restored = match entry_from_line(decoded) {
        Ok(restored) => restored,
        Err(()) => panic!("restore"),
    };
    match restored.body {
        Body::User {
            text,
            model_text,
            command_id,
            images,
        } => {
            assert_eq!(text, "hi");
            assert!(model_text.is_none());
            assert!(command_id.is_empty());
            assert!(images.is_empty());
        }
        other => panic!("unexpected body: {other:?}"),
    }
}

#[test]
fn store_id_rejects_dot_components() {
    assert!(!super::valid_store_id("."));
    assert!(!super::valid_store_id(".."));
    assert!(super::valid_store_id("session"));
}

fn round_trip_entry(entry: &Entry) -> Entry {
    let encoded = match serde_json::to_string(&entry.to_line()) {
        Ok(encoded) => encoded,
        Err(err) => panic!("encode: {err}"),
    };
    let decoded = match serde_json::from_str(&encoded) {
        Ok(decoded) => decoded,
        Err(err) => panic!("decode: {err}"),
    };
    match entry_from_line(decoded) {
        Ok(restored) => restored,
        Err(()) => panic!("restore"),
    }
}

fn body_strategy() -> impl proptest::strategy::Strategy<Value = Body> {
    use proptest::prelude::*;
    prop_oneof![
        (
            "[a-z ]{0,24}",
            proptest::option::of("[a-z ]{0,16}"),
            "[a-z0-9-]{0,12}"
        )
            .prop_map(|(text, model_text, command_id)| Body::User {
                text,
                model_text,
                images: Vec::new(),
                command_id,
            }),
        (
            "[a-z ]{0,24}",
            proptest::option::of("[a-z0-9:-]{0,16}"),
            proptest::option::of("[a-z]{0,8}"),
            proptest::option::of("[a-z ]{0,16}"),
            proptest::option::of(any::<u32>()),
            proptest::option::of(any::<u32>()),
            "[a-z0-9-]{0,12}",
        )
            .prop_map(
                |(text, model, thinking, reasoning, prompt_tokens, cached_tokens, command_id)| {
                    Body::Assistant {
                        text,
                        model,
                        thinking,
                        reasoning,
                        prompt_tokens,
                        cached_tokens,
                        command_id,
                    }
                }
            ),
        (
            "[a-z]{1,8}",
            "[a-z]{1,8}",
            any::<bool>(),
            "[a-z ]{0,12}",
            "\\{[a-z0-9:\"]{0,12}\\}",
            "[a-z0-9-]{0,12}",
            "[a-z0-9-]{0,12}",
            "[a-z ]{0,12}",
        )
            .prop_map(
                |(name, phase, ok, error, arguments, command_id, call_id, result)| Body::Tool {
                    name,
                    phase,
                    ok,
                    error,
                    arguments,
                    command_id,
                    call_id,
                    result,
                }
            ),
        "[a-z0-9:-]{1,16}".prop_map(|model| Body::Model { model }),
        "[a-z]{1,8}".prop_map(|level| Body::Thinking { level }),
        ("[a-z ]{0,24}", "[a-z0-9]{1,8}", any::<u32>()).prop_map(
            |(summary, first_kept_id, tokens_before)| Body::Compaction {
                summary,
                first_kept_id,
                tokens_before,
            }
        ),
        ("[a-z0-9]{1,8}", "[a-z ]{0,16}")
            .prop_map(|(from_id, summary)| Body::Branch { from_id, summary }),
        ("[a-z ]{0,24}", "[a-z0-9-]{0,12}")
            .prop_map(|(text, command_id)| Body::Failure { text, command_id }),
    ]
}

proptest::proptest! {
    #[test]
    fn every_body_round_trips_through_json(
        id in "[a-z0-9]{1,12}",
        parent_id in proptest::option::of("[a-z0-9]{1,12}"),
        timestamp in "[0-9T:.-]{8,24}",
        body in body_strategy(),
    ) {
        let entry = Entry {
            id,
            parent_id,
            timestamp,
            body,
        };
        proptest::prop_assert_eq!(round_trip_entry(&entry), entry);
    }

    #[test]
    fn header_and_pending_round_trip_through_json(
        id in "[a-z0-9]{1,12}",
        timestamp in "[0-9T:.-]{8,24}",
        cwd in "/[a-z0-9/_-]{1,24}",
        parent_session in proptest::option::of("[a-z0-9]{1,12}"),
        command_id in "[a-z0-9-]{1,12}",
        mode in "[a-z]{1,8}",
        target_command_id in "[a-z0-9-]{0,12}",
        text in "[a-z ]{0,24}",
    ) {
        let header = super::Header {
            version: super::SESSION_VERSION,
            id: id.clone(),
            timestamp: timestamp.clone(),
            cwd,
            parent_session,
            visibility: super::ConversationVisibility::User,
            origin: super::ConversationOrigin::User,
        };
        let encoded = serde_json::to_string(&header.to_line())
            .unwrap_or_else(|err| panic!("encode header: {err}"));
        let decoded = serde_json::from_str(&encoded)
            .unwrap_or_else(|err| panic!("decode header: {err}"));
        let restored = super::header_from_line(decoded)
            .unwrap_or_else(|()| panic!("restore header"));
        proptest::prop_assert_eq!(restored, header);

        let pending = super::StoredPending {
            command_id,
            mode,
            target_command_id,
            text,
            images: Vec::new(),
        };
        let line = super::pending_line(&id, &pending, &timestamp);
        let encoded = serde_json::to_string(&line)
            .unwrap_or_else(|err| panic!("encode pending: {err}"));
        let decoded = serde_json::from_str(&encoded)
            .unwrap_or_else(|err| panic!("decode pending: {err}"));
        let restored = super::pending_from_line(&decoded)
            .unwrap_or_else(|| panic!("restore pending"));
        proptest::prop_assert_eq!(restored.0, id);
        proptest::prop_assert_eq!(restored.1, Some(pending));
    }

    #[test]
    fn encode_cwd_and_valid_store_id_are_one_path_component(
        cwd in "\\PC{0,40}",
        id in "[A-Za-z0-9._-]{1,32}",
    ) {
        let encoded = super::encode_cwd(&cwd);
        let encoded_path = std::path::Path::new(&encoded);
        let encoded_one = encoded_path.components().count() == 1
            && encoded_path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        proptest::prop_assert_eq!(encoded_path.components().count(), 1);
        proptest::prop_assert!(encoded_one);
        if super::valid_store_id(&id) {
            let id_path = std::path::Path::new(&id);
            let id_one = id_path.components().count() == 1
                && id_path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)));
            proptest::prop_assert_eq!(id_path.components().count(), 1);
            proptest::prop_assert!(id_one);
        }
    }

    #[test]
    fn stored_image_rejects_invalid_fields(
        filename in proptest::sample::select(&["", "a/b.png", "a\\b.png", "ok\nname.png"]),
        media_type in proptest::sample::select(&["image/bmp", "text/plain", ""]),
        payload in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..16),
    ) {
        let png = image();
        let bad_name = super::JsonImage {
            data: base64::engine::general_purpose::STANDARD.encode(&png.data),
            media_type: png.media_type.clone(),
            filename: filename.to_string(),
        };
        proptest::prop_assert!(super::stored_image(bad_name).is_none());
        let bad_type = super::JsonImage {
            data: base64::engine::general_purpose::STANDARD.encode(&png.data),
            media_type: media_type.to_string(),
            filename: png.filename.clone(),
        };
        proptest::prop_assert!(super::stored_image(bad_type).is_none());
        let bad_payload = super::JsonImage {
            data: base64::engine::general_purpose::STANDARD.encode(&payload),
            media_type: png.media_type,
            filename: png.filename,
        };
        proptest::prop_assert!(super::stored_image(bad_payload).is_none());
    }
}

fn json_image(data: &[u8], media_type: &str, filename: &str) -> super::JsonImage {
    super::JsonImage {
        data: base64::engine::general_purpose::STANDARD.encode(data),
        media_type: media_type.to_string(),
        filename: filename.to_string(),
    }
}

fn decode_b64(data: &str) -> Vec<u8> {
    match base64::engine::general_purpose::STANDARD.decode(data) {
        Ok(bytes) => bytes,
        Err(err) => panic!("b64: {err}"),
    }
}
