use super::*;

pub(super) async fn path_exists(
    path: &Path,
    sandbox: harn_sandbox::SandboxType,
) -> Result<bool, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let path = path.to_path_buf();
            super::super::file::blocking_io(move || Ok(path.exists())).await
        }
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
        harn_sandbox::SandboxType::Bubblewrap => match harn_sandbox::read_all(path).await {
            Ok(_) => Ok(true),
            Err(harn_sandbox::SandboxError::NotFound) => Ok(false),
            Err(harn_sandbox::SandboxError::NotAFile) => Ok(true),
            Err(error) => Err(error.into()),
        },
    }
}

pub(super) async fn write_path(
    root: &Path,
    path: &Path,
    content: &str,
    create_only: bool,
    sandbox: harn_sandbox::SandboxType,
) -> Result<(), String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let path = path.to_path_buf();
            let content = content.to_string();
            super::super::file::blocking_io(move || write_host(&root, &path, &content, create_only))
                .await
        }
        harn_sandbox::SandboxType::Bubblewrap if create_only => {
            harn_sandbox::create(path, content).await?;
            Ok(())
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            harn_sandbox::write(path, content).await?;
            Ok(())
        }
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
    }
}

pub(super) async fn delete_path(
    path: &Path,
    sandbox: harn_sandbox::SandboxType,
) -> Result<(), String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let path = path.to_path_buf();
            super::super::file::blocking_io(move || {
                let meta = std::fs::metadata(&path).map_err(io_message)?;
                if !meta.is_file() {
                    return Err("not a file".to_string());
                }
                std::fs::remove_file(&path).map_err(io_message)
            })
            .await
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            harn_sandbox::delete(path).await?;
            Ok(())
        }
        harn_sandbox::SandboxType::Host => Err(harn_sandbox::SandboxError::Unavailable.into()),
    }
}

pub(super) fn read_host(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(io_message)?;
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    std::fs::read_to_string(path).map_err(io_message)
}

pub(super) fn write_host(
    root: &Path,
    path: &Path,
    content: &str,
    create_only: bool,
) -> Result<(), String> {
    let root = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    let raw = path.to_str().ok_or_else(|| "invalid path".to_string())?;
    let path = path::contain(&root, raw).map_err(ToString::to_string)?;
    if path == root || !inside_workspace(&root, &path) {
        return Err("path rejected".to_string());
    }
    let parent = path.parent().ok_or_else(|| "path rejected".to_string())?;
    if !inside_workspace(&root, parent) {
        return Err("path rejected".to_string());
    }
    std::fs::create_dir_all(parent).map_err(io_message)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if create_only {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    let mut file = options.open(&path).map_err(io_message)?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(io_message)
}

/// `true` when `path` is `root` or a path under `root` with no `..` component.
pub(super) fn inside_workspace(root: &Path, path: &Path) -> bool {
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return false;
    }
    path.starts_with(root)
}

pub(super) fn io_message(err: std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::AlreadyExists => "already exists".to_string(),
        _ => crate::fault::safe_error(&err),
    }
}
