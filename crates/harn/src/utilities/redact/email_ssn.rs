use super::end::grouped_card;
use super::phone_flag::{digits, is_email_local};
use super::*;

pub(super) fn email(command: &str, start: usize) -> Option<Hit> {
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

pub(super) fn ssn(command: &str, start: usize) -> Option<Hit> {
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

pub(super) fn card(command: &str, start: usize) -> Option<Hit> {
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

pub(super) enum Value {
    Keep,
    Literal { end: usize },
}
