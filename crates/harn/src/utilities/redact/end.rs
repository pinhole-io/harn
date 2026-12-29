use super::phone_flag::{is_ident_start, is_value_stop, take_digits};
use super::*;

pub(super) fn plain_expansion_end(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn braced_end(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn quoted_end(bytes: &[u8], start: usize) -> usize {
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

pub(super) fn unquoted_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && !is_value_stop(bytes[index]) {
        index += 1;
    }
    index
}

pub(super) fn grouped_card(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn token_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while bytes.get(index).is_some_and(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'-' | b'.' | b'~' | b'+' | b'/' | b'=')
    }) {
        index += 1;
    }
    index
}

pub(super) fn ident_end(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start).is_some_and(|byte| is_ident_start(*byte)) {
        return None;
    }
    let mut end = start + 1;
    while bytes.get(end).is_some_and(|byte| is_ident_continue(*byte)) {
        end += 1;
    }
    Some(end)
}

pub(super) fn word_end(bytes: &[u8], start: usize, word: &str) -> Option<usize> {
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

pub(super) fn word_end_ignore_ascii(bytes: &[u8], start: usize, word: &str) -> Option<usize> {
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

pub(super) fn skip_ws(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

pub(super) fn name_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || !is_ident_continue(bytes[index - 1])
}

pub(super) fn scheme_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0
        || !bytes[index - 1].is_ascii_alphanumeric()
            && !matches!(bytes[index - 1], b'+' | b'-' | b'.')
}
