//! Read Lua sources from the user config directory.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::LuaError;

const MAX_FILE_BYTES: usize = 64 * 1024;

/// `true` when the directory contains a Lua file Harn loads.
pub fn has_sources(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    if dir.join("config.lua").is_file() {
        return true;
    }
    dir_has_lua(&dir.join("middleware"))
        || dir_has_lua(&dir.join("automations"))
        || dir_has_lua(&dir.join("tools"))
        || dir_has_lua(&dir.join("behavior"))
        || dir_has_lua(&dir.join("behavior").join("middleware"))
}

pub(super) fn read_files(dir: &Path) -> Result<Vec<(PathBuf, String)>, LuaError> {
    if !dir.is_dir() {
        return Err(LuaError::Message(format!(
            "{} is not a config directory",
            dir.display()
        )));
    }
    let mut files = Vec::new();
    let config = dir.join("config.lua");
    if config.is_file() {
        files.push(read_source(&config)?);
    }
    for relative in ["middleware", "automations", "tools"] {
        let folder = dir.join(relative);
        if folder.is_dir() {
            files.extend(read_folder(&folder)?);
        }
    }
    files.extend(read_behavior(dir)?);
    Ok(files)
}

fn read_behavior(dir: &Path) -> Result<Vec<(PathBuf, String)>, LuaError> {
    let root = dir.join("behavior");
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for name in ["prompt.lua", "roles.lua"] {
        let path = root.join(name);
        if path.is_file() {
            let (path, text) = read_source(&path)?;
            crate::behavior::require_behavior(&text)?;
            files.push((path, text));
        }
    }
    let folder = root.join("middleware");
    if folder.is_dir() {
        for (path, text) in read_folder(&folder)? {
            crate::behavior::require_behavior(&text)?;
            files.push((path, text));
        }
    }
    Ok(files)
}

/// Lua files in `dir/tests`. Symlinks and oversized files fail the read.
pub(super) fn read_tests(dir: &Path) -> Result<Vec<(PathBuf, String)>, LuaError> {
    let folder = dir.join("tests");
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    read_folder(&folder)
}

fn read_folder(folder: &Path) -> Result<Vec<(PathBuf, String)>, LuaError> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(folder).map_err(|source| LuaError::Io {
        path: folder.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| LuaError::Io {
            path: folder.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "lua") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        files.push(read_source(&path)?);
    }
    Ok(files)
}

fn dir_has_lua(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|ext| ext == "lua") {
            return true;
        }
    }
    false
}

fn read_source(path: &Path) -> Result<(PathBuf, String), LuaError> {
    let meta = fs::symlink_metadata(path).map_err(|source| LuaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Err(LuaError::Message(format!(
            "{} is a symlink",
            path.display()
        )));
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(LuaError::Message(format!(
            "{} is larger than 64 KiB",
            path.display()
        )));
    }
    let text = fs::read_to_string(path).map_err(|source| LuaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if text.len() > MAX_FILE_BYTES {
        return Err(LuaError::Message(format!(
            "{} is larger than 64 KiB",
            path.display()
        )));
    }
    Ok((path.to_path_buf(), text))
}
