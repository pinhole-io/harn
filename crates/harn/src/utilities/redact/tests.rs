use super::redact_command;

#[test]
fn an_ordinary_command_stays() {
    assert_eq!(redact_command("git status"), "git status");
    assert_eq!(redact_command("ls --color=auto"), "ls --color=auto");
    assert_eq!(redact_command("echo $HOME"), "echo $HOME");
    assert_eq!(
        redact_command("grep -e pattern file"),
        "grep -e pattern file"
    );
    assert_eq!(
        redact_command("tmux new-session=work"),
        "tmux new-session=work"
    );
    assert_eq!(redact_command("echo author=ada"), "echo author=ada");
    assert_eq!(
        redact_command("curl https://example.com/path?q=1"),
        "curl https://example.com/path?q=1"
    );
    assert_eq!(
        redact_command("git clone git@github.com:org/repo.git"),
        "git clone git@github.com:org/repo.git"
    );
}

#[test]
fn environment_values_are_redacted() {
    assert_eq!(
        redact_command("export API_KEY=supersecret git status"),
        "export API_KEY=[REDACTED] git status"
    );
    assert_eq!(
        redact_command("foo=secret bar=hidden ./tool"),
        "foo=[REDACTED] bar=[REDACTED] ./tool"
    );
    assert_eq!(
        redact_command("docker run -e TOKEN=sekret nginx"),
        "docker run -e TOKEN=[REDACTED] nginx"
    );
    assert_eq!(
        redact_command("declare -x password=hunter2"),
        "declare -x password=[REDACTED]"
    );
    assert_eq!(
        redact_command(r#"export TOKEN="ab cd""#),
        "export TOKEN=[REDACTED]"
    );
    assert_eq!(
        redact_command("API_KEY=$TOKEN php -v"),
        "API_KEY=$TOKEN php -v"
    );
    assert_eq!(
        redact_command("FOO=$(echo password=hunter2)"),
        "FOO=$(echo password=[REDACTED])"
    );
    assert_eq!(
        redact_command("api-key=supersecret curl https://example.com"),
        "api-key=[REDACTED] curl https://example.com"
    );
    assert_eq!(
        redact_command("echo db_password=hunter2"),
        "echo db_password=[REDACTED]"
    );
    assert_eq!(redact_command("--user a:b"), "--user [REDACTED]");
}

#[test]
fn personal_data_and_credentials_are_redacted() {
    assert_eq!(redact_command("echo ada@example.com"), "echo [REDACTED]");
    assert_eq!(
        redact_command("curl -H 'Authorization: Bearer supersecretvalue'"),
        "curl -H 'Authorization: Bearer [REDACTED]'"
    );
    assert_eq!(
        redact_command("curl https://user:pw@example.com/a"),
        "curl https://[REDACTED]@example.com/a"
    );
    assert_eq!(
        redact_command("curl --user alice:secret https://example.com"),
        "curl --user [REDACTED] https://example.com"
    );
    assert_eq!(redact_command("echo 123-45-6789"), "echo [REDACTED]");
    assert_eq!(redact_command("echo (415) 555-1212"), "echo [REDACTED]");
    assert_eq!(
        redact_command("echo 4111-1111-1111-1111"),
        "echo [REDACTED]"
    );
    assert_eq!(
        redact_command("echo sk-abcdefghijklmnopqrstuvwxyz"),
        "echo [REDACTED]"
    );
}

proptest::proptest! {
    #[test]
    fn redact_accepts_arbitrary_unicode(command in "\\PC{0,120}") {
        let redacted = redact_command(&command);
        proptest::prop_assert!(redacted.is_char_boundary(0) || redacted.is_empty());
        let _ = redacted;
    }

    #[test]
    fn a_generated_secret_is_removed(
        secret in "[A-Za-z0-9]{12,24}",
        form in 0u8..5,
    ) {
        let command = match form {
            0 => format!("export API_KEY={secret} git status"),
            1 => format!("curl --password {secret} https://example.com"),
            2 => format!("curl https://user:{secret}@example.com/a"),
            3 => format!("echo sk-{secret}{secret}"),
            _ => format!("curl -H 'Authorization: Bearer {secret}'"),
        };
        let redacted = redact_command(&command);
        proptest::prop_assert!(
            !redacted.contains(&secret),
            "{command} -> {redacted}"
        );
    }

    #[test]
    fn ordinary_command_text_is_unchanged(
        word in proptest::sample::select(&[
            "git status",
            "ls --color=auto",
            "echo hello",
            "cargo test",
            "grep -e pattern file",
        ]),
    ) {
        proptest::prop_assert_eq!(redact_command(word), word);
    }
}

#[test]
fn redact_covers_secret_forms_and_boundaries() {
    assert_eq!(
        redact_command("curl --password hunter2 https://example.com"),
        "curl --password [REDACTED] https://example.com"
    );
    assert_eq!(
        redact_command("curl --password=hunter2 https://example.com"),
        "curl --password=[REDACTED] https://example.com"
    );
    assert_eq!(
        redact_command("curl --PASSWORD hunter2 https://example.com"),
        "curl --PASSWORD [REDACTED] https://example.com"
    );
    assert_eq!(redact_command("curl --token-file x"), "curl --token-file x");
    assert_eq!(
        redact_command("curl -u alice:secret https://example.com"),
        "curl -u [REDACTED] https://example.com"
    );
    assert_eq!(
        redact_command("curl -ualice:secret https://example.com"),
        "curl -u[REDACTED] https://example.com"
    );
    assert_eq!(
        redact_command("curl -u=alice:secret https://example.com"),
        "curl -u=[REDACTED] https://example.com"
    );
    assert_eq!(
        redact_command("curl -u alice https://example.com"),
        "curl -u alice https://example.com"
    );
    assert_eq!(
        redact_command("docker run --env TOKEN=sekret nginx"),
        "docker run --env TOKEN=[REDACTED] nginx"
    );
    assert_eq!(
        redact_command("docker run --env=TOKEN=sekret nginx"),
        "docker run --env=TOKEN=[REDACTED] nginx"
    );
    assert_eq!(redact_command("FOO=secret"), "FOO=[REDACTED]");
    assert_eq!(
        redact_command("echo password=hunter2"),
        "echo password=[REDACTED]"
    );
    assert_eq!(
        redact_command("export -- TOKEN=sekret"),
        "export -- TOKEN=[REDACTED]"
    );
    assert_eq!(redact_command("API_KEY=${TOKEN}"), "API_KEY=${TOKEN}");
    assert_eq!(redact_command("API_KEY=$(echo hi)"), "API_KEY=$(echo hi)");
    assert_eq!(redact_command(r#"TOKEN="ab\"cd""#), "TOKEN=[REDACTED]");
    assert_eq!(redact_command("TOKEN='ab cd'"), "TOKEN=[REDACTED]");
    assert_eq!(redact_command("echo Bearer short"), "echo Bearer short");
    assert_eq!(
        redact_command("echo Bearer supersecret"),
        "echo Bearer [REDACTED]"
    );
    assert_eq!(
        redact_command("echo ghp_abcdefghijklmnopqrstuvwxyz"),
        "echo [REDACTED]"
    );
    assert_eq!(redact_command("echo sk-short"), "echo sk-short");
    assert_eq!(
        redact_command("echo AKIAIOSFODNN7EXAMPLE"),
        "echo [REDACTED]"
    );
    assert_eq!(
        redact_command("echo AKIAIOSFODNN7EXAMPL"),
        "echo AKIAIOSFODNN7EXAMPL"
    );
    assert_eq!(
        redact_command("mail ada@example.com please"),
        "mail [REDACTED] please"
    );
    assert_eq!(
        redact_command("echo not-an-email@localhost"),
        "echo not-an-email@localhost"
    );
    assert_eq!(redact_command("echo 123-45-67890"), "echo 123-45-67890");
    assert_eq!(redact_command("echo 4111111111111111"), "echo [REDACTED]");
    assert_eq!(
        redact_command("echo 4111 1111 1111 1111"),
        "echo [REDACTED]"
    );
    assert_eq!(redact_command("echo 415-555-1212"), "echo [REDACTED]");
    assert_eq!(redact_command("echo +1 415 555 1212"), "echo [REDACTED]");
    assert_eq!(
        redact_command("-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"),
        "[REDACTED]"
    );
    assert_eq!(redact_command("echo café"), "echo café");
    assert_eq!(
        redact_command("https://user:pw@example.com/a"),
        "https://[REDACTED]@example.com/a"
    );
    assert_eq!(
        redact_command("see https://example.com/a"),
        "see https://example.com/a"
    );
    assert_eq!(redact_command(""), "");
    assert_eq!(
        redact_command("prefix https://user:pw@host/a"),
        "prefix https://[REDACTED]@host/a"
    );
}

fn replace_end(hit: Option<super::Hit>) -> usize {
    match hit {
        Some(super::Hit::Replace { end }) => end,
        other => panic!("replace hit: {}", other.is_some()),
    }
}

fn tail(hit: Option<super::Hit>) -> (usize, usize) {
    match hit {
        Some(super::Hit::ReplaceTail { keep, end }) => (keep, end),
        other => panic!("tail hit: {}", other.is_some()),
    }
}

#[test]
fn redact_helpers_cover_parser_boundaries() {
    let pem = "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----";
    assert_eq!(replace_end(super::pem(pem, 0)), pem.len());
    let prefixed_pem = format!("xx\n{pem}\nTRAIL");
    assert_eq!(replace_end(super::pem(&prefixed_pem, 3)), 3 + pem.len());
    assert!(super::pem("-----BEGIN CERTIFICATE-----", 0).is_none());
    assert!(super::pem("hello -----BEGIN RSA PRIVATE KEY-----", 0).is_none());

    assert_eq!(
        tail(super::url_userinfo("https://user:pw@host/a", 0)),
        (8, 15)
    );
    assert!(super::url_userinfo("xhttps://user:pw@host/a", 1).is_none());
    assert!(super::url_userinfo("https://host/a", 0).is_none());

    assert_eq!(
        tail(super::short_user_flag("curl -u alice:secret", 5)),
        (8, 20)
    );
    assert_eq!(
        tail(super::short_user_flag("curl -ualice:secret", 5)),
        (7, 19)
    );
    assert_eq!(
        tail(super::short_user_flag("curl -u=alice:secret", 5)),
        (8, 20)
    );
    assert!(super::short_user_flag("curl -u alice", 5).is_none());
    assert_eq!(
        tail(super::short_user_flag("xxxxxxxxxx -ua:b", 11)),
        (13, 16)
    );

    assert!(super::env_flag("docker -e TOKEN=sekret", 7).is_some());
    assert!(super::env_flag("docker --env TOKEN=sekret", 7).is_some());
    assert!(super::env_flag("docker --env=TOKEN=sekret", 7).is_some());
    assert!(super::env_flag("docker --envFOO=1", 7).is_none());
    assert!(super::env_flag("-e TOKEN=1", 0).is_some());
    assert!(super::env_flag("-eTOKEN=1", 0).is_none());

    assert!(super::prefixed_assignment("export TOKEN=sekret", 0).is_some());
    assert!(super::prefixed_assignment("export -x TOKEN=sekret", 0).is_some());
    assert!(super::prefixed_assignment("export -xy TOKEN=sekret", 0).is_some());
    assert!(super::word_end(b"export TOKEN=x", 0, "export").is_some());
    assert!(super::word_end(b"exported TOKEN=x", 0, "export").is_none());

    assert_eq!(
        replace_end(super::secret_token("ghp_abcdefghijklmnopqrstuvwxyz", 0)),
        30
    );
    assert!(super::aws_key("AKIAIOSFODNN7EXAMPLE", 0).is_some());
    assert!(super::aws_key("xAKIAIOSFODNN7EXAMPLE", 1).is_none());
    assert!(super::email("ada@example.com", 0).is_some());
    assert!(super::email("xada@example.com", 1).is_none());
    assert!(super::email("ada@example.c", 0).is_none());
    assert!(super::email("ada@ex.co", 0).is_some());
    assert!(super::ssn("123-45-6789", 0).is_some());
    assert_eq!(replace_end(super::ssn("id 123-45-6789", 3)), 14);
    assert!(super::ssn("0123-45-6789", 1).is_none());
    assert!(super::ssn("123x45-6789", 0).is_none());
    assert!(super::card("4111111111111111", 0).is_some());
    assert!(super::card("n 4111111111111111", 2).is_some());
    assert!(super::card("14111111111111111", 1).is_none());
    assert!(super::phone("+1 415 555 1212", 0).is_some());
    assert!(super::phone("x+1 415 555 1212", 1).is_some());
    assert!(super::phone("1+1 415 555 1212", 1).is_none());
    assert!(super::phone("415-555-1212", 0).is_some());
    assert!(super::phone("x415-555-1212", 1).is_some());
    assert!(super::phone("1415-555-1212", 1).is_none());
    assert!(super::phone("415.555.1212", 0).is_some());
    assert!(super::bearer("Bearer 12345678", 0).is_some());
    assert!(super::flag_value("--password=secret", 10).is_some());
    assert!(super::flag_boundary(b"x --token", 2));
    assert!(super::flag_boundary(b";--token", 1));
    assert_eq!(super::ident_end(b"xxToken", 2), Some(7));
    assert_eq!(super::env_name_eq(b" TOKEN=x", 1), Some(6));
    assert_eq!(super::skip_shell_flags(b"xx -xy TOKEN=1", 2), 7);
    assert!(super::in_assignment_position(b"FOO=1 BAR=2", 6));
    assert!(super::in_assignment_position(b"FOO=1;BAR=2", 6));
    assert!(super::in_assignment_position(b"aa=1;bb=2 cc=3", 10));
    assert!(!super::in_assignment_position(b"echo BAR=2", 5));
    assert_eq!(super::braced_end(b"x${A}", 1), Some(5));
    assert_eq!(super::braced_end(b"${A", 0), Some(3));
    assert_eq!(super::braced_end(b"$TOKEN", 0), None);
    assert_eq!(super::braced_end(b"${A\\}", 0), Some(5));
    assert_eq!(super::braced_end(b"${A\\", 0), Some(4));
    assert_eq!(super::braced_end(b"${AB\\}C}Z", 0), Some(8));
    assert_eq!(super::quoted_end(br#""ab\"#, 0), 4);
    assert_eq!(super::quoted_end(br#""abc\"d" tail"#, 0), 8);
    assert_eq!(
        redact_command("aa=1;bb=2 cc=sekret"),
        "aa=[REDACTED];bb=[REDACTED] cc=[REDACTED]"
    );
    assert!(super::plus_phone(b"415-555-1212", 0).is_none());
    assert!(super::short_user_flag("curl -u=alice:secret", 5).is_some());
    assert_eq!(
        redact_command("echo 123-45-6789 done"),
        "echo [REDACTED] done"
    );

    assert!(super::is_plain_expansion("API_KEY=$TOKEN", 8));
    assert!(!super::is_plain_expansion("API_KEY=$TOKEN/x", 8));
    assert_eq!(super::plain_expansion_end(b"${TOKEN}", 0), Some(8));
    assert_eq!(super::braced_end(b"${A{B}C} tail", 0), Some(8));
    assert_eq!(super::braced_end(b"${A\\}B}", 0), Some(7));
    assert_eq!(super::quoted_end(br#""ab\"cd" tail"#, 0), 8);
    assert_eq!(super::quoted_end(b"'ab cd' tail", 0), 7);
    assert_eq!(super::unquoted_end(b"secret;next", 0), 6);

    assert_eq!(super::skip_shell_flags(b"-x TOKEN=1", 0), 3);
    assert_eq!(super::skip_shell_flags(b"-- TOKEN=1", 0), 3);
    assert_eq!(super::env_name_eq(b"TOKEN=x", 0), Some(5));
    assert_eq!(super::env_name_eq(b"Token=x", 0), None);
    assert_eq!(super::env_name_eq(b"_A1=x", 0), Some(3));
    assert!(super::name_boundary(b" TOKEN", 1));
    assert!(!super::name_boundary(b"aTOKEN", 1));
    assert!(super::scheme_boundary(b" https", 1));
    assert!(!super::scheme_boundary(b"xhttps", 1));
    assert!(super::flag_boundary(b" --token", 1));
    assert!(!super::flag_boundary(b"x--token", 1));
    assert!(super::is_separator(b';'));
    assert!(!super::is_separator(b'x'));
    assert!(super::is_ident_start(b'_'));
    assert!(!super::is_ident_start(b'1'));
    assert_eq!(super::ident_end(b"Token", 0), Some(5));
    assert!(super::in_assignment_position(b"FOO=bar BAZ=1", 8));

    match super::classify_value("$TOKEN", 0) {
        super::Value::Keep => {}
        super::Value::Literal { .. } => panic!("plain expansion"),
    }
    match super::classify_value("$(echo hi)", 0) {
        super::Value::Keep => {}
        super::Value::Literal { .. } => panic!("subst"),
    }
    match super::classify_value("${A{B}}", 0) {
        super::Value::Literal { end } => assert_eq!(end, 7),
        super::Value::Keep => panic!("braced"),
    }
    match super::classify_value(";", 0) {
        super::Value::Keep => {}
        super::Value::Literal { .. } => panic!("stop"),
    }
    assert!(super::flag_value("--password=", 10).is_none());
    assert!(super::flag_value("--password secret", 10).is_some());
    assert!(super::assignment_from("TOKEN=", 0, 0, true).is_some());
    assert!(super::bearer("Bearer supersecret", 0).is_some());
    assert!(super::bearer("Bearer short", 0).is_none());
    assert_eq!(
        redact_command("export -x TOKEN=sekret"),
        "export -x TOKEN=[REDACTED]"
    );
    assert_eq!(
        redact_command("TOKEN=${A{B}C} next"),
        "TOKEN=[REDACTED] next"
    );
    assert_eq!(redact_command("echo 415.555.1212"), "echo [REDACTED]");
    assert_eq!(
        redact_command("1https://user:pw@host/a"),
        "1https://user:pw@host/a"
    );
}
