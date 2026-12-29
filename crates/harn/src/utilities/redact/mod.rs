//! Sensitive spans inside a stored shell command.
//!
//! The command text stays. A span becomes `[REDACTED]` when it is an
//! environment assignment, a credential, or common personal data.

mod email_ssn;
mod end;
mod phone_flag;

#[cfg(test)]
use email_ssn::Value;
use email_ssn::{card, email, ssn};
#[cfg(test)]
use end::{braced_end, ident_end, plain_expansion_end, quoted_end, unquoted_end};
use end::{name_boundary, scheme_boundary, skip_ws, token_end, word_end, word_end_ignore_ascii};
use phone_flag::{
    assignment_from, flag_boundary, flag_value, in_assignment_position, is_ident_continue, phone,
    skip_shell_flags,
};
#[cfg(test)]
use phone_flag::{
    classify_value, env_name_eq, is_ident_start, is_plain_expansion, is_separator, plus_phone,
};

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

#[cfg(test)]
mod tests;
