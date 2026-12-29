use super::*;

pub(super) fn optional_glob(arguments: &serde_json::Value) -> Result<Option<&str>, String> {
    match arguments.get("glob").and_then(serde_json::Value::as_str) {
        Some(glob) if !glob.is_empty() => {
            if glob.contains('\0') || glob.contains('\n') {
                return Err("invalid glob".to_string());
            }
            Ok(Some(glob))
        }
        Some(_) => Err("invalid glob".to_string()),
        None => Ok(None),
    }
}

pub(super) fn grep_value(root: &Path, result: harn_sandbox::GrepResult) -> serde_json::Value {
    let matches: Vec<_> = result
        .matches
        .into_iter()
        .map(|item| {
            serde_json::json!({
                "path": display_path(root, &item.path),
                "line": item.line,
                "text": item.text,
            })
        })
        .collect();
    serde_json::json!({
        "ok": true,
        "matches": matches,
        "truncated": result.truncated,
    })
}

pub(super) async fn write_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let arguments = arguments.clone();
            blocking_io(move || write_off(&root, &arguments)).await?;
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let path = resolve_mutable_arg(root, arguments)?;
            let content = required_str(arguments, "content")?;
            if content.len() > MAX_FILE_BYTES as usize {
                return Err("file too large".to_string());
            }
            harn_sandbox::write(&path, content).await?;
        }
        harn_sandbox::SandboxType::Host => {
            let _path = resolve_mutable_arg(root, arguments)?;
            let content = required_str(arguments, "content")?;
            if content.len() > MAX_FILE_BYTES as usize {
                return Err("file too large".to_string());
            }
            return Err("sandbox unavailable".to_string());
        }
    }
    Ok(serde_json::json!({"ok": true}))
}

pub(super) fn write_off(root: &Path, arguments: &serde_json::Value) -> Result<(), String> {
    let path = resolve_mutable_arg(root, arguments)?;
    let content = required_str(arguments, "content")?;
    if content.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    write_host(&path, content)
}

pub(super) fn write_host(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|err| io_message(&err))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = options.open(path).map_err(|err| io_message(&err))?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(|err| io_message(&err))?;
    Ok(())
}

pub(super) async fn delete_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let arguments = arguments.clone();
            blocking_io(move || delete_off(&root, &arguments)).await?;
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let path = resolve_mutable_arg(root, arguments)?;
            harn_sandbox::delete(&path).await?;
        }
        harn_sandbox::SandboxType::Host => {
            let _path = resolve_mutable_arg(root, arguments)?;
            return Err("sandbox unavailable".to_string());
        }
    }
    Ok(serde_json::json!({"ok": true}))
}

pub(super) fn delete_off(root: &Path, arguments: &serde_json::Value) -> Result<(), String> {
    let path = resolve_mutable_arg(root, arguments)?;
    let meta = std::fs::metadata(&path).map_err(|err| io_message(&err))?;
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    std::fs::remove_file(&path).map_err(|err| io_message(&err))
}

pub(super) fn resolve_arg(root: &Path, arguments: &serde_json::Value) -> Result<PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    path::resolve(root, raw).map_err(ToString::to_string)
}

pub(super) fn resolve_mutable_arg(
    root: &Path,
    arguments: &serde_json::Value,
) -> Result<PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    path::resolve_mutable(root, raw).map_err(ToString::to_string)
}

pub(super) fn display_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => path.to_string_lossy().into_owned(),
    }
}

pub(super) fn optional_u64(
    arguments: &serde_json::Value,
    key: &str,
) -> Result<Option<u64>, String> {
    match arguments.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|number| *number > 0)
            .map(Some)
            .ok_or_else(|| "invalid arguments".to_string()),
    }
}

pub(crate) fn required_str<'a>(
    arguments: &'a serde_json::Value,
    key: &str,
) -> Result<&'a str, String> {
    match arguments.get(key).and_then(serde_json::Value::as_str) {
        Some(value) => Ok(value),
        None => Err("invalid arguments".to_string()),
    }
}

pub(in super::super) async fn blocking_io<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(_) => Err(harn_sandbox::SandboxError::Failed.into()),
    }
}

pub(super) fn io_message(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::AlreadyExists => "already exists".to_string(),
        _ => crate::fault::safe_error(err),
    }
}
