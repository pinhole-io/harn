use super::email_ssn::Value;
use super::end::{braced_end, ident_end, plain_expansion_end, quoted_end, unquoted_end};
use super::*;

pub(super) fn phone(command: &str, start: usize) -> Option<Hit> {
    let bytes = command.as_bytes();
    let end = paren_phone(bytes, start)
        .or_else(|| plus_phone(bytes, start))
        .or_else(|| grouped_phone(bytes, start))?;
    Some(Hit::Replace { end })
}

pub(super) fn assignment_from(
    command: &str,
    start: usize,
    name_at: usize,
    any_case: bool,
) -> Option<Hit> {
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

pub(super) fn classify_value(text: &str, start: usize) -> Value {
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

pub(super) fn flag_value(command: &str, flag_end: usize) -> Option<Hit> {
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

pub(super) fn in_assignment_position(bytes: &[u8], index: usize) -> bool {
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

pub(super) fn skip_shell_flags(bytes: &[u8], mut index: usize) -> usize {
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

pub(super) fn ident_eq(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn env_name_eq(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn sensitive_eq(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn is_plain_expansion(text: &str, start: usize) -> bool {
    let Some(end) = plain_expansion_end(text.as_bytes(), start) else {
        return false;
    };
    let bytes = text.as_bytes();
    end == bytes.len() || is_value_stop(bytes[end])
}

pub(super) fn paren_phone(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn plus_phone(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn grouped_phone(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn take_digits(bytes: &[u8], start: usize, count: usize) -> Option<usize> {
    let end = start + count;
    if bytes.get(start..end)?.iter().all(u8::is_ascii_digit) {
        Some(end)
    } else {
        None
    }
}

pub(super) fn digits(text: &[u8], start: usize, count: usize) -> bool {
    text.get(start..start + count)
        .is_some_and(|slice| slice.iter().all(u8::is_ascii_digit))
}

pub(super) fn flag_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || is_separator(bytes[index - 1]) || bytes[index - 1].is_ascii_whitespace()
}

pub(super) fn is_value_stop(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b';' | b'&' | b'|' | b'(' | b')' | b'`' | b'<' | b'>' | b'{' | b'}' | b'"' | b'\''
        )
}

pub(super) fn is_separator(byte: u8) -> bool {
    matches!(byte, b';' | b'&' | b'|' | b'(' | b'`' | b'{' | b'\n')
}

pub(super) fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

pub(super) fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub(super) fn is_email_local(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'%' | b'+' | b'-')
}
