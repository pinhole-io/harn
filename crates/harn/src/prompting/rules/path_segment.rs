use super::rule_front::unquote;
use super::*;

pub(super) fn parse_paths(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let raw = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<String>>(trimmed).unwrap_or_default()
    } else if trimmed.is_empty() {
        Vec::new()
    } else {
        vec![unquote(trimmed).to_string()]
    };
    raw.into_iter()
        .filter(|pattern| {
            !pattern.is_empty() && pattern.len() <= 256 && !pattern.chars().any(|c| c.is_control())
        })
        .take(MAX_PATHS)
        .collect()
}

pub(super) fn label_or(raw: Option<&str>, fallback: &str) -> Option<String> {
    if let Some(raw) = raw
        && let Some(label) = safe_label(raw)
    {
        return Some(label);
    }
    safe_label(fallback)
}

pub(super) fn safe_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LABEL {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

impl Catalog {
    pub(super) fn always_rules(&self) -> Vec<&Rule> {
        self.rules
            .values()
            .filter(|rule| rule.always_apply)
            .collect()
    }

    pub(super) fn choice_rules(&self) -> Vec<&Rule> {
        self.rules
            .values()
            .filter(|rule| {
                !rule.always_apply && rule.paths.is_empty() && !rule.description.is_empty()
            })
            .collect()
    }

    pub(super) fn matched_rules(&self, user_text: &str) -> Vec<&Rule> {
        let mentions = mentions(user_text);
        self.rules
            .values()
            .filter(|rule| !rule.always_apply)
            .filter(|rule| {
                rule.paths
                    .iter()
                    .any(|pattern| mentions.iter().any(|path| path_matches(pattern, path)))
            })
            .collect()
    }
}

pub(super) fn mentions(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'@' && (index == 0 || bytes[index - 1].is_ascii_whitespace()) {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            if end > start {
                let token = &text[start..end];
                if !out.iter().any(|seen| seen == token) {
                    out.push(token.to_string());
                }
            }
            index = end;
        } else {
            index += 1;
        }
        if out.len() >= 32 {
            break;
        }
    }
    out
}

pub(super) fn path_matches(pattern: &str, path: &str) -> bool {
    if pattern.is_empty() || path.is_empty() {
        return false;
    }
    if !pattern.contains('*') && !pattern.contains('?') {
        return path.contains(pattern);
    }
    let pat: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let text: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let mut budget = 256u32;
    segments(&pat, &text, &mut budget)
}

pub(super) fn segments(pat: &[&str], text: &[&str], budget: &mut u32) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if pat.is_empty() {
        return text.is_empty();
    }
    if pat[0] == "**" {
        if segments(&pat[1..], text, budget) {
            return true;
        }
        return !text.is_empty() && segments(pat, &text[1..], budget);
    }
    if text.is_empty() {
        return false;
    }
    segment_match(pat[0], text[0]) && segments(&pat[1..], &text[1..], budget)
}

pub(super) fn segment_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut budget = 128u32;
    chars(&pat, &text, &mut budget)
}

pub(super) fn chars(pat: &[char], text: &[char], budget: &mut u32) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if pat.is_empty() {
        return text.is_empty();
    }
    if pat[0] == '*' {
        if chars(&pat[1..], text, budget) {
            return true;
        }
        return !text.is_empty() && chars(pat, &text[1..], budget);
    }
    if text.is_empty() {
        return false;
    }
    (pat[0] == '?' || pat[0] == text[0]) && chars(&pat[1..], &text[1..], budget)
}

pub(super) fn require_paths(paths: &[String]) -> Result<Vec<String>, RuleWriteError> {
    let mut kept = Vec::new();
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_PATH_LEN
            || trimmed.chars().any(char::is_control)
        {
            return Err(RuleWriteError::InvalidPaths);
        }
        kept.push(trimmed.to_string());
        if kept.len() > MAX_PATHS {
            return Err(RuleWriteError::InvalidPaths);
        }
    }
    if kept.is_empty() {
        return Err(RuleWriteError::InvalidPaths);
    }
    Ok(kept)
}
