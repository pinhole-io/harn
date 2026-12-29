//! Sensitive spans inside a stored shell command.
//!
//! The command text stays. A span becomes `[REDACTED]` when it is an
//! environment assignment, a credential, or common personal data.

const REDACTED: &str = "[REDACTED]";

const ASSIGN_PREFIXES: &[&str] = &["export", "declare", "readonly", "local", "typeset", "env"];

const SENSITIVE_NAMES: &[&str] = &[
    "authorization",
    "private_key",
    "access_key",
    "credential",
    "passphrase",
    "password",
    "api_key",
    "api-key",
    "apikey",
    "passwd",
    "secret",
    "bearer",
    "token",
    "auth",
    "pwd",
];

const SECRET_FLAGS: &[&str] = &[
    "--passphrase",
    "--access-token",
    "--auth-token",
    "--password",
    "--api-key",
    "--apikey",
    "--secret",
    "--token",
    "--user",
];

const TOKEN_PREFIXES: &[(&str, usize)] = &[
    ("github_pat_", 20),
    ("sk-proj-", 20),
    ("xoxb-", 10),
    ("xoxa-", 10),
    ("xoxp-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("sk-", 8),
];

enum Hit {
    /// Replace `command[start..end]`.
    Replace { end: usize },
    /// Copy through `keep`, then replace until `end`.
    ReplaceTail { keep: usize, end: usize },
    /// Copy through `resume` and keep scanning. The value is a shell expansion.
    Resume { resume: usize },
}

/// Return `command` with sensitive spans replaced.
pub(crate) fn redact_command(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut index = 0;
    while index < command.len() {
        match hit_at(command, index) {
            Some(Hit::Replace { end }) if end > index => {
                out.push_str(REDACTED);
                index = end;
            }
            Some(Hit::ReplaceTail { keep, end }) if keep >= index && end > keep => {
                out.push_str(&command[index..keep]);
                out.push_str(REDACTED);
                index = end;
            }
            Some(Hit::Resume { resume }) if resume > index => {
                out.push_str(&command[index..resume]);
                index = resume;
            }
            _ => {
                let ch = command[index..].chars().next().unwrap_or(' ');
                out.push(ch);
                index += ch.len_utf8();
            }
        }
    }
    out
}

fn hit_at(command: &str, index: usize) -> Option<Hit> {
    pem(command, index)
        .or_else(|| url_userinfo(command, index))
        .or_else(|| secret_flag(command, index))
        .or_else(|| short_user_flag(command, index))
        .or_else(|| env_flag(command, index))
        .or_else(|| prefixed_assignment(command, index))
        .or_else(|| direct_assignment(command, index))
        .or_else(|| bearer(command, index))
        .or_else(|| secret_token(command, index))
        .or_else(|| aws_key(command, index))
        .or_else(|| email(command, index))
        .or_else(|| ssn(command, index))
        .or_else(|| card(command, index))
        .or_else(|| phone(command, index))
}

fn pem(command: &str, start: usize) -> Option<Hit> {
    let rest = command.get(start..)?;
    let header = rest.split('\n').next().unwrap_or(rest);
    if !header.starts_with("-----BEGIN ") || !header.contains("PRIVATE KEY-----") {
        return None;
    }
    let after = start + header.len();
    let end = command.get(after..).and_then(|tail| {
        let end_at = tail.find("-----END ")?;
        let close = tail[end_at..].find("PRIVATE KEY-----")?;
        Some(after + end_at + close + "PRIVATE KEY-----".len())
    });
    Some(Hit::Replace {
        end: end.unwrap_or(command.len()),
    })
}

fn url_userinfo(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if !scheme_boundary(bytes, start) {
        return None;
    }
    let mut index = start;
    if !bytes.get(index).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    index += 1;
    while bytes
        .get(index)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        index += 1;
    }
    if !command.get(index..)?.starts_with("://") {
        return None;
    }
    let user_start = index + 3;
    let mut user_end = user_start;
    while bytes.get(user_end).is_some_and(|byte| {
        !byte.is_ascii_whitespace() && !matches!(byte, b'/' | b'?' | b'#' | b'@')
    }) {
        user_end += 1;
    }
    if bytes.get(user_end) != Some(&b'@') || user_end == user_start {
        return None;
    }
    Some(Hit::ReplaceTail {
        keep: user_start,
        end: user_end,
    })
}

fn secret_flag(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if !flag_boundary(bytes, start) {
        return None;
    }
    for flag in SECRET_FLAGS {
        let end = start + flag.len();
        let Some(slice) = command.get(start..end) else {
            continue;
        };
        if !slice.eq_ignore_ascii_case(flag) {
            continue;
        }
        if bytes.get(end).is_some_and(u8::is_ascii_alphanumeric) {
            continue;
        }
        return flag_value(command, end);
    }
    None
}

fn short_user_flag(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if !flag_boundary(bytes, start) {
        return None;
    }
    let head = command.get(start..start + 2)?;
    if !head.eq_ignore_ascii_case("-u") {
        return None;
    }
    let next = bytes.get(start + 2).copied();
    if next.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'=') {
        let mut end = start + 2;
        if next == Some(b'=') {
            end += 1;
        }
        while bytes
            .get(end)
            .is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            end += 1;
        }
        let raw = command.get(start + 2..end)?;
        let value = raw.strip_prefix('=').unwrap_or(raw);
        if value.contains(':') {
            let keep = start + 2 + (raw.len() - value.len());
            return Some(Hit::ReplaceTail { keep, end });
        }
        return None;
    }
    let hit = flag_value(command, start + 2)?;
    let value = match hit {
        Hit::ReplaceTail { keep, end } => command.get(keep..end)?,
        _ => return None,
    };
    if value.contains(':') { Some(hit) } else { None }
}

fn env_flag(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if !flag_boundary(bytes, start) {
        return None;
    }
    let name_at = if command.get(start..)?.starts_with("--env=") {
        start + "--env=".len()
    } else if let Some(after) = command.get(start..)?.strip_prefix("--env") {
        if after
            .as_bytes()
            .first()
            .is_some_and(|byte| is_ident_continue(*byte) || *byte == b'=')
        {
            return None;
        }
        skip_ws(bytes, start + "--env".len())
    } else {
        let after = command.get(start..)?.strip_prefix("-e")?;
        (!after.starts_with('-')).then_some(())?;
        let mut index = start + 2;
        if bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index = skip_ws(bytes, index);
        }
        index
    };
    assignment_from(command, start, name_at, true)
}

fn prefixed_assignment(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    let mut after_prefix = None;
    for prefix in ASSIGN_PREFIXES {
        let Some(end) = word_end(bytes, start, prefix) else {
            continue;
        };
        after_prefix = Some(end);
        break;
    }
    let mut index = skip_shell_flags(bytes, skip_ws(bytes, after_prefix?));
    index = skip_ws(bytes, index);
    assignment_from(command, start, index, true)
}

fn direct_assignment(command: &str, start: usize) -> Option<Hit> {
    if in_assignment_position(command.as_bytes(), start)
        && let Some(hit) = assignment_from(command, start, start, true)
    {
        return Some(hit);
    }
    assignment_from(command, start, start, false)
}

fn bearer(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    let end = word_end_ignore_ascii(bytes, start, "bearer")?;
    if !bytes.get(end).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    let token_start = skip_ws(bytes, end);
    let token_end = token_end(bytes, token_start);
    if token_end - token_start < 8 {
        return None;
    }
    Some(Hit::ReplaceTail {
        keep: token_start,
        end: token_end,
    })
}

fn secret_token(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if !name_boundary(bytes, start) {
        return None;
    }
    for (prefix, minimum) in TOKEN_PREFIXES {
        if !command.get(start..)?.starts_with(prefix) {
            continue;
        }
        let body = start + prefix.len();
        let end = token_end(bytes, body);
        if end - body >= *minimum {
            return Some(Hit::Replace { end });
        }
    }
    None
}

fn aws_key(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if !name_boundary(bytes, start) || !command.get(start..)?.starts_with("AKIA") {
        return None;
    }
    let body = start + 4;
    let end = body + 16;
    let key = bytes.get(body..end)?;
    if !key
        .iter()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return None;
    }
    if bytes.get(end).is_some_and(u8::is_ascii_alphanumeric) {
        return None;
    }
    Some(Hit::Replace { end })
}

fn email(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if start > 0 && is_email_local(bytes[start - 1]) {
        return None;
    }
    let mut index = start;
    if !bytes.get(index).is_some_and(|byte| is_email_local(*byte)) {
        return None;
    }
    while bytes.get(index).is_some_and(|byte| is_email_local(*byte)) {
        index += 1;
    }
    if bytes.get(index) != Some(&b'@') {
        return None;
    }
    index += 1;
    let mut dots = 0;
    let mut label_len = 0;
    let mut label_alpha = true;
    while bytes
        .get(index)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        if bytes[index] == b'.' {
            if label_len == 0 {
                return None;
            }
            dots += 1;
            label_len = 0;
            label_alpha = true;
            index += 1;
            continue;
        }
        if !bytes[index].is_ascii_alphabetic() {
            label_alpha = false;
        }
        label_len += 1;
        index += 1;
    }
    if dots < 1 || label_len < 2 || !label_alpha || bytes.get(index) == Some(&b':') {
        return None;
    }
    Some(Hit::Replace { end: index })
}

fn ssn(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if start > 0 && bytes[start - 1].is_ascii_digit() {
        return None;
    }
    let text = bytes.get(start..start + 11)?;
    if !(digits(text, 0, 3)
        && text[3] == b'-'
        && digits(text, 4, 2)
        && text[6] == b'-'
        && digits(text, 7, 4))
    {
        return None;
    }
    if bytes.get(start + 11).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(Hit::Replace { end: start + 11 })
}

fn card(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if start > 0 && bytes[start - 1].is_ascii_digit() {
        return None;
    }
    if let Some(end) = grouped_card(bytes, start) {
        return Some(Hit::Replace { end });
    }
    let end = start + 16;
    let text = bytes.get(start..end)?;
    if text.iter().all(u8::is_ascii_digit) && !bytes.get(end).is_some_and(u8::is_ascii_digit) {
        return Some(Hit::Replace { end });
    }
    None
}

fn phone(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    let end = paren_phone(bytes, start)
        .or_else(|| plus_phone(bytes, start))
        .or_else(|| grouped_phone(bytes, start))?;
    Some(Hit::Replace { end })
}

fn assignment_from(command: &str, start: usize, name_at: usize, any_case: bool) -> Option<Hit> {
    let bytes = command.as_bytes();
    let eq = if any_case {
        ident_eq(bytes, name_at)?
    } else if let Some(eq) = env_name_eq(bytes, name_at) {
        eq
    } else {
        sensitive_eq(bytes, name_at)?
    };
    let value_start = eq + 1;
    match classify_value(command, value_start) {
        Value::Keep => Some(Hit::Resume {
            resume: value_start,
        }),
        Value::Literal { end } if end > value_start => Some(Hit::ReplaceTail {
            keep: value_start,
            end,
        }),
        Value::Literal { .. } => None,
    }
    .filter(|hit| match hit {
        Hit::Resume { resume } => *resume > start,
        Hit::ReplaceTail { end, .. } => *end > start,
        Hit::Replace { .. } => true,
    })
}

enum Value {
    Keep,
    Literal { end: usize },
}

fn classify_value(text: &str, start: usize) -> Value {
    let bytes = text.as_bytes();
    let Some(byte) = bytes.get(start) else {
        return Value::Keep;
    };
    match byte {
        b'\'' | b'"' => Value::Literal {
            end: quoted_end(bytes, start),
        },
        b'$' if is_plain_expansion(text, start) => Value::Keep,
        b'$' if bytes.get(start + 1) == Some(&b'(') => Value::Keep,
        b'$' => match braced_end(bytes, start) {
            Some(end) => Value::Literal { end },
            None => Value::Literal {
                end: unquoted_end(bytes, start),
            },
        },
        _ if is_value_stop(*byte) => Value::Keep,
        _ => Value::Literal {
            end: unquoted_end(bytes, start),
        },
    }
}

fn flag_value(command: &str, flag_end: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    if bytes.get(flag_end) == Some(&b'=') {
        let value_start = flag_end + 1;
        return match classify_value(command, value_start) {
            Value::Literal { end } if end > value_start => Some(Hit::ReplaceTail {
                keep: value_start,
                end,
            }),
            _ => None,
        };
    }
    if !bytes.get(flag_end).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    let value_start = skip_ws(bytes, flag_end);
    match classify_value(command, value_start) {
        Value::Literal { end } if end > value_start => Some(Hit::ReplaceTail {
            keep: value_start,
            end,
        }),
        _ => None,
    }
}

fn in_assignment_position(bytes: &[u8], index: usize) -> bool {
    if !name_boundary(bytes, index) {
        return false;
    }
    let mut cursor = index;
    while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
        cursor -= 1;
    }
    if cursor == 0 || is_separator(bytes[cursor - 1]) {
        return true;
    }
    let word_end = cursor;
    while cursor > 0 && !bytes[cursor - 1].is_ascii_whitespace() && !is_separator(bytes[cursor - 1])
    {
        cursor -= 1;
    }
    let word = &bytes[cursor..word_end];
    word.contains(&b'=') && word.first().is_some_and(|byte| is_ident_start(*byte))
}

fn skip_shell_flags(bytes: &[u8], mut index: usize) -> usize {
    loop {
        index = skip_ws(bytes, index);
        if bytes.get(index) != Some(&b'-') {
            return index;
        }
        if bytes.get(index + 1) == Some(&b'-') {
            if bytes.get(index + 2).is_none_or(u8::is_ascii_whitespace) {
                return skip_ws(bytes, index + 2);
            }
            return index;
        }
        let mut end = index + 1;
        if !bytes.get(end).is_some_and(u8::is_ascii_alphabetic) {
            return index;
        }
        while bytes.get(end).is_some_and(u8::is_ascii_alphabetic) {
            end += 1;
        }
        index = end;
    }
}

fn ident_eq(bytes: &[u8], start: usize) -> Option<usize> {
    if !name_boundary(bytes, start) {
        return None;
    }
    let end = ident_end(bytes, start)?;
    if bytes.get(end) == Some(&b'=') {
        Some(end)
    } else {
        None
    }
}

fn env_name_eq(bytes: &[u8], start: usize) -> Option<usize> {
    if !name_boundary(bytes, start) {
        return None;
    }
    let first = *bytes.get(start)?;
    if !first.is_ascii_uppercase() && first != b'_' {
        return None;
    }
    let mut end = start + 1;
    while bytes
        .get(end)
        .is_some_and(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
    {
        end += 1;
    }
    if bytes.get(end).is_some_and(u8::is_ascii_lowercase) {
        return None;
    }
    if bytes.get(end) == Some(&b'=') {
        Some(end)
    } else {
        None
    }
}

fn sensitive_eq(bytes: &[u8], start: usize) -> Option<usize> {
    for name in SENSITIVE_NAMES {
        let end = start + name.len();
        if bytes.get(end) == Some(&b'=')
            && bytes.get(start..end)?.eq_ignore_ascii_case(name.as_bytes())
        {
            return Some(end);
        }
    }
    None
}

fn is_plain_expansion(text: &str, start: usize) -> bool {
    let Some(end) = plain_expansion_end(text.as_bytes(), start) else {
        return false;
    };
    let bytes = text.as_bytes();
    end == bytes.len() || is_value_stop(bytes[end])
}

fn plain_expansion_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    if bytes.get(start + 1) == Some(&b'{') {
        let name_end = ident_end(bytes, start + 2)?;
        if bytes.get(name_end) == Some(&b'}') {
            return Some(name_end + 1);
        }
        return None;
    }
    ident_end(bytes, start + 1)
}

fn braced_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'$') || bytes.get(start + 1) != Some(&b'{') {
        return None;
    }
    let mut depth = 0;
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if index + 1 < bytes.len() => index += 2,
            b'{' => {
                depth += 1;
                index += 1;
            }
            b'}' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    Some(bytes.len())
}

fn quoted_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        if quote == b'"' && bytes[index] == b'\\' && index + 1 < bytes.len() {
            index += 2;
            continue;
        }
        if bytes[index] == quote {
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

fn unquoted_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && !is_value_stop(bytes[index]) {
        index += 1;
    }
    index
}

fn grouped_card(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    for group in 0..4 {
        index = take_digits(bytes, index, 4)?;
        if group == 3 {
            break;
        }
        if !matches!(bytes.get(index), Some(b' ' | b'-')) {
            return None;
        }
        index += 1;
    }
    if bytes.get(index).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(index)
}

fn paren_phone(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'(') {
        return None;
    }
    let mut index = take_digits(bytes, start + 1, 3)?;
    if bytes.get(index) != Some(&b')') {
        return None;
    }
    index = skip_ws(bytes, index + 1);
    index = take_digits(bytes, index, 3)?;
    if !matches!(bytes.get(index), Some(b'-' | b'.' | b' ')) {
        return None;
    }
    index = take_digits(bytes, index + 1, 4)?;
    if bytes.get(index).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(index)
}

fn plus_phone(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'+') || start > 0 && bytes[start - 1].is_ascii_digit() {
        return None;
    }
    let mut index = start + 1;
    let mut digits = 0;
    while bytes.get(index).is_some_and(|byte| {
        byte.is_ascii_digit() || matches!(byte, b' ' | b'.' | b'-' | b'(' | b')')
    }) {
        if bytes[index].is_ascii_digit() {
            digits += 1;
        }
        index += 1;
    }
    if (11..=15).contains(&digits) {
        Some(index)
    } else {
        None
    }
}

fn grouped_phone(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && bytes[start - 1].is_ascii_digit() {
        return None;
    }
    let mut index = take_digits(bytes, start, 3)?;
    let sep = *bytes.get(index)?;
    if sep != b'-' && sep != b'.' {
        return None;
    }
    index = take_digits(bytes, index + 1, 3)?;
    if bytes.get(index) != Some(&sep) {
        return None;
    }
    index = take_digits(bytes, index + 1, 4)?;
    if bytes.get(index).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(index)
}

fn take_digits(bytes: &[u8], start: usize, count: usize) -> Option<usize> {
    let end = start + count;
    if bytes.get(start..end)?.iter().all(u8::is_ascii_digit) {
        Some(end)
    } else {
        None
    }
}

fn digits(text: &[u8], start: usize, count: usize) -> bool {
    text.get(start..start + count)
        .is_some_and(|slice| slice.iter().all(u8::is_ascii_digit))
}

fn token_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while bytes.get(index).is_some_and(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'-' | b'.' | b'~' | b'+' | b'/' | b'=')
    }) {
        index += 1;
    }
    index
}

fn ident_end(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start).is_some_and(|byte| is_ident_start(*byte)) {
        return None;
    }
    let mut end = start + 1;
    while bytes.get(end).is_some_and(|byte| is_ident_continue(*byte)) {
        end += 1;
    }
    Some(end)
}

fn word_end(bytes: &[u8], start: usize, word: &str) -> Option<usize> {
    if !name_boundary(bytes, start) {
        return None;
    }
    let end = start + word.len();
    if bytes.get(start..end)? != word.as_bytes() {
        return None;
    }
    if bytes.get(end).is_some_and(|byte| is_ident_continue(*byte)) {
        return None;
    }
    Some(end)
}

fn word_end_ignore_ascii(bytes: &[u8], start: usize, word: &str) -> Option<usize> {
    if !name_boundary(bytes, start) {
        return None;
    }
    let end = start + word.len();
    if !bytes.get(start..end)?.eq_ignore_ascii_case(word.as_bytes()) {
        return None;
    }
    if bytes.get(end).is_some_and(|byte| is_ident_continue(*byte)) {
        return None;
    }
    Some(end)
}

fn skip_ws(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

fn name_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || !is_ident_continue(bytes[index - 1])
}

fn scheme_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0
        || !bytes[index - 1].is_ascii_alphanumeric()
            && !matches!(bytes[index - 1], b'+' | b'-' | b'.')
}

fn flag_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || is_separator(bytes[index - 1]) || bytes[index - 1].is_ascii_whitespace()
}

fn is_value_stop(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b';' | b'&' | b'|' | b'(' | b')' | b'`' | b'<' | b'>' | b'{' | b'}' | b'"' | b'\''
        )
}

fn is_separator(byte: u8) -> bool {
    matches!(byte, b';' | b'&' | b'|' | b'(' | b'`' | b'{' | b'\n')
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_email_local(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'%' | b'+' | b'-')
}

#[cfg(test)]
mod tests {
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
}
