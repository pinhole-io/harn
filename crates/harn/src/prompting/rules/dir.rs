use super::path_segment::safe_label;
use super::rule_front::{clean_description, insert_rule, read_rule, rule_files};
use super::*;

pub(super) fn load_dir(catalog: &mut Catalog, dir: &Path, untrusted: bool) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    let mut paths = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        paths.push(entry.path());
    }
    paths.sort();
    for path in paths {
        if catalog.body_bytes >= MAX_BODY_BYTES {
            return;
        }
        let Some(mut rule) = read_rule(&path) else {
            continue;
        };
        if untrusted {
            rule.body = format!(
                "<untrusted-project-rule>\n{}\n</untrusted-project-rule>",
                rule.body
            );
        }
        insert_rule(catalog, rule);
    }
}

pub(super) fn push_dir(
    out: &mut Vec<PromptRule>,
    dir: &Path,
    editable: bool,
) -> Result<(), RuleWriteError> {
    match std::fs::symlink_metadata(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        _ => return Err(RuleWriteError::Io),
    }
    for path in rule_files(dir)? {
        let Some(rule) = read_rule(&path) else {
            continue;
        };
        let mode = mode_of(&rule);
        out.push(PromptRule {
            id: rule.id,
            mode,
            description: rule.description,
            paths: rule.paths,
            body: rule.body,
            editable,
        });
    }
    Ok(())
}

pub(super) fn mode_of(rule: &Rule) -> RuleMode {
    if rule.always_apply {
        RuleMode::Always
    } else if !rule.paths.is_empty() {
        RuleMode::Paths
    } else {
        RuleMode::Choice
    }
}

pub(super) fn accept_id(raw: &str) -> Result<String, RuleWriteError> {
    let Some(id) = safe_label(raw) else {
        return Err(RuleWriteError::InvalidId);
    };
    if id.starts_with('.') || id.contains("..") {
        return Err(RuleWriteError::InvalidId);
    }
    Ok(id)
}

pub(super) fn require_body(body: &str) -> Result<String, RuleWriteError> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(RuleWriteError::InvalidBody);
    }
    Ok(trimmed.to_string())
}

pub(super) fn require_description(description: &str) -> Result<String, RuleWriteError> {
    let cleaned = clean_description(description);
    if cleaned.is_empty() {
        return Err(RuleWriteError::InvalidDescription);
    }
    Ok(cleaned)
}

pub(super) fn ensure_dir(dir: &Path) -> Result<PathBuf, RuleWriteError> {
    if std::fs::symlink_metadata(dir).is_err() {
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder
            .recursive(true)
            .create(dir)
            .map_err(|_| RuleWriteError::Io)?;
    }
    real_dir(dir)
}

pub(super) fn real_dir(dir: &Path) -> Result<PathBuf, RuleWriteError> {
    let meta = std::fs::symlink_metadata(dir).map_err(|_| RuleWriteError::Io)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(RuleWriteError::Io);
    }
    Ok(dir.to_path_buf())
}

pub(super) fn write_private(path: &Path, body: &str) -> Result<(), RuleWriteError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| RuleWriteError::Io)?;
    file.write_all(body.as_bytes())
        .map_err(|_| RuleWriteError::Io)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|_| RuleWriteError::Io)
}

pub(super) fn drop_other_files(dir: &Path, id: &str, keep: &Path) -> Result<(), RuleWriteError> {
    for path in rule_files(dir)? {
        if path == keep {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(rule) = read_rule(&path) else {
            continue;
        };
        if rule.id == id {
            std::fs::remove_file(&path).map_err(|_| RuleWriteError::Io)?;
        }
    }
    Ok(())
}
