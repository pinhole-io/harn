use super::*;

#[test]
fn format_checks_cover_limits_headers_and_image_types() {
    assert_eq!(super::super::MAX_SESSION_BYTES, 32 * 1024 * 1024);
    assert_eq!(super::super::MAX_STORED_IMAGE_BYTES, 900 * 1024);
    assert_eq!(super::super::MAX_STORE_ID_BYTES, 128);
    assert_eq!(super::super::ConversationVisibility::User.as_str(), "user");
    assert_eq!(
        super::super::ConversationVisibility::Internal.as_str(),
        "internal"
    );
    assert_eq!(
        super::super::ConversationVisibility::parse("internal"),
        super::super::ConversationVisibility::Internal
    );
    assert_eq!(
        super::super::ConversationVisibility::parse("user"),
        super::super::ConversationVisibility::User
    );
    assert_eq!(super::super::ConversationOrigin::User.as_str(), "user");
    assert_eq!(
        super::super::ConversationOrigin::Dispatcher.as_str(),
        "dispatcher"
    );
    assert_eq!(
        super::super::ConversationOrigin::parse("dispatcher"),
        super::super::ConversationOrigin::Dispatcher
    );
    assert_eq!(
        super::super::ConversationOrigin::parse("user"),
        super::super::ConversationOrigin::User
    );

    let activated = super::super::JsonLine::PromptActivated {
        id: "p1".to_string(),
        timestamp: "t".to_string(),
        command_id: "c1".to_string(),
    };
    assert_eq!(
        super::super::pending_from_line(&activated),
        Some(("p1".to_string(), None))
    );
    let cancelled = super::super::JsonLine::PromptCancelled {
        id: "p2".to_string(),
        timestamp: "t".to_string(),
        command_id: "c2".to_string(),
    };
    assert_eq!(
        super::super::pending_from_line(&cancelled),
        Some(("p2".to_string(), None))
    );

    let png = image();
    let mut too_many = Vec::new();
    for _ in 0..5 {
        too_many.push(super::super::json_image(&png));
    }
    let user = super::super::JsonMessage::User {
        text: "hi".to_string(),
        model_text: None,
        images: too_many,
        command_id: String::new(),
    };
    assert!(super::super::body_from_message(user).is_err());
    let four = super::super::JsonMessage::User {
        text: "hi".to_string(),
        model_text: None,
        images: vec![
            super::super::json_image(&png),
            super::super::json_image(&png),
            super::super::json_image(&png),
            super::super::json_image(&png),
        ],
        command_id: String::new(),
    };
    assert!(super::super::body_from_message(four).is_ok());

    assert!(super::super::stored_image(json_image(&png.data, "image/png", "a.png")).is_some());
    let jpeg = decode_b64(
        "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAf//Z",
    );
    let gif = decode_b64("R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==");
    let webp = decode_b64("UklGRhoAAABXRUJQVlA4TA0AAAAvAAAAEAcQERGIiP4HAA==");
    assert!(super::super::stored_image(json_image(&jpeg, "image/jpeg", "a.jpg")).is_some());
    assert!(super::super::stored_image(json_image(&gif, "image/gif", "a.gif")).is_some());
    assert!(super::super::stored_image(json_image(&webp, "image/webp", "a.webp")).is_some());
    assert!(super::super::stored_image(json_image(&png.data, "image/jpeg", "a.jpg")).is_none());
    assert!(
        super::super::stored_image(json_image(b"GIF87a-not-gif", "image/gif", "a.gif")).is_none()
    );
    let gif87 = {
        let mut bytes = gif.clone();
        bytes[4] = b'7';
        bytes
    };
    let _ = gif87;
    assert!(super::super::matches_media_type("image/gif", b"GIF87a...."));
    assert!(super::super::matches_media_type("image/gif", b"GIF89a...."));
    assert!(!super::super::matches_media_type("image/webp", b"RIFF"));
    assert!(!super::super::allowed_media_type("image/bmp"));
    assert!(super::super::allowed_media_type("image/png"));

    let mut oversize = png.data.to_vec();
    oversize.resize(super::super::MAX_STORED_IMAGE_BYTES + 1, 0);
    assert!(super::super::stored_image(json_image(&oversize, "image/png", "a.png")).is_none());
    let mut exact = png.data.to_vec();
    exact.resize(super::super::MAX_STORED_IMAGE_BYTES, 0);
    assert!(super::super::stored_image(json_image(&exact, "image/png", "a.png")).is_some());
    let huge = decode_b64("iVBORw0KGgoAAAANSUhEUgAAD6EAAA+gCAIAAACO3x9rAAAAAElFTkSuQmCC");
    assert!(super::super::stored_image(json_image(&huge, "image/png", "huge.png")).is_none());
    let max_pixels = decode_b64("iVBORw0KGgoAAAANSUhEUgAAD6AAAA+gCAIAAABhHXRVAAAAAElFTkSuQmCC");
    assert!(super::super::stored_image(json_image(&max_pixels, "image/png", "max.png")).is_some());

    let proto = super::super::proto_image(&png);
    assert_eq!(proto.data, png.data.as_ref());
    assert_eq!(proto.media_type, "image/png");
    assert_eq!(proto.filename, "pasted-image.png");

    let good = super::super::Header {
        version: super::super::SESSION_VERSION,
        id: "session".to_string(),
        timestamp: "t".to_string(),
        cwd: "/tmp".to_string(),
        parent_session: None,
        visibility: super::super::ConversationVisibility::User,
        origin: super::super::ConversationOrigin::User,
    };
    assert!(super::super::header_from_line(good.to_line()).is_ok());
    let mut bad_version = good.to_line();
    if let super::super::JsonLine::Session { version, .. } = &mut bad_version {
        *version = 9;
    }
    assert!(super::super::header_from_line(bad_version).is_err());
    let mut bad_id = good.to_line();
    if let super::super::JsonLine::Session { id, .. } = &mut bad_id {
        *id = "..".to_string();
    }
    assert!(super::super::header_from_line(bad_id).is_err());
    let mut bad_cwd = good.to_line();
    if let super::super::JsonLine::Session { cwd, .. } = &mut bad_cwd {
        cwd.clear();
    }
    assert!(super::super::header_from_line(bad_cwd).is_err());

    assert_eq!(super::super::estimate_tokens(""), 0);
    assert_eq!(super::super::estimate_tokens("abcd"), 1);
    assert_eq!(super::super::estimate_tokens("abcde"), 1);
    assert_eq!(super::super::estimate_tokens("abcdefgh"), 2);
    assert_eq!(super::super::encode_cwd("/tmp/work"), "--tmp-work--");
    assert_eq!(super::super::encode_cwd("C:\\tmp"), "--C--tmp--");
    assert!(!super::super::valid_store_id(""));
    assert!(!super::super::valid_store_id("a/b"));
    assert!(!super::super::valid_store_id("a\\b"));
    assert!(!super::super::valid_store_id(
        &"a".repeat(super::super::MAX_STORE_ID_BYTES + 1)
    ));
    assert!(super::super::valid_store_id(
        &"a".repeat(super::super::MAX_STORE_ID_BYTES)
    ));
    assert_eq!(super::super::non_empty(""), None);
    assert_eq!(super::super::non_empty("id"), Some("id".to_string()));
}
