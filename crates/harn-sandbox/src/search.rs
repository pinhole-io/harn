//! Workspace search through the ripgrep library.
//!
//! This does not spawn `rg`. Bubblewrap does not need the host binary.
//!
//! The model chooses the pattern, the glob, and the path. The walk stays
//! under the canonical path. A symlink whose target leaves that path is
//! skipped. `/` is refused. A failure is a short string and does not include
//! file contents.

use std::path::{Path, PathBuf};

use grep::regex::RegexMatcherBuilder;
use grep::searcher::{BinaryDetection, MmapChoice, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

use super::SandboxError;
use super::{GrepMatch, GrepResult, MAX_FILE_BYTES, MAX_GREP_MATCHES};

pub(crate) fn find(
    path: &Path,
    pattern: &str,
    glob: Option<&str>,
) -> Result<GrepResult, SandboxError> {
    let root = canonicalize_start(path)?;
    let meta = std::fs::metadata(&root).map_err(|_| SandboxError::NotFound)?;
    if !meta.is_file() && !meta.is_dir() {
        return Err(SandboxError::NotFound);
    }
    let prefix = if meta.is_dir() {
        root.clone()
    } else {
        root.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or(SandboxError::InvalidPath)?
            .to_path_buf()
    };
    let matcher = RegexMatcherBuilder::new()
        .multi_line(true)
        .build(pattern)
        .map_err(|_| SandboxError::InvalidPattern)?;
    let mut walker = WalkBuilder::new(&root);
    walker
        .max_filesize(Some(u64::try_from(MAX_FILE_BYTES).unwrap_or(u64::MAX)))
        .follow_links(false)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true);
    if let Some(glob) = glob {
        let mut overrides = OverrideBuilder::new(&prefix);
        overrides.add(glob).map_err(|_| SandboxError::InvalidGlob)?;
        let overrides = overrides.build().map_err(|_| SandboxError::InvalidGlob)?;
        walker.overrides(overrides);
    }
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(0))
        .memory_map(MmapChoice::never())
        .line_number(true)
        .build();
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut bytes = 0_usize;
    for entry in walker.build() {
        if truncated || matches.len() >= MAX_GREP_MATCHES {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let file = entry.path();
        if !is_searchable_file(file, &prefix) {
            continue;
        }
        let file = file.to_path_buf();
        let stored = file.clone();
        let sink = UTF8(|line, text| {
            if matches.len() >= MAX_GREP_MATCHES {
                truncated = true;
                return Ok(false);
            }
            let text = text.trim_end_matches(['\r', '\n']);
            let entry_bytes = stored
                .as_os_str()
                .len()
                .saturating_add(text.len())
                .saturating_add(8);
            if bytes.saturating_add(entry_bytes) > MAX_FILE_BYTES {
                truncated = true;
                return Ok(false);
            }
            bytes = bytes.saturating_add(entry_bytes);
            if matches.len() == MAX_GREP_MATCHES {
                truncated = true;
                return Ok(false);
            }
            matches.push(GrepMatch {
                path: stored.clone(),
                line,
                text: text.to_string(),
            });
            Ok(true)
        });
        // A binary or non-UTF-8 file stops that file. The walk continues.
        let _ = searcher.search_path(&matcher, &file, sink);
    }
    Ok(GrepResult { matches, truncated })
}

fn canonicalize_start(path: &Path) -> Result<PathBuf, SandboxError> {
    match path.canonicalize() {
        Ok(path) if path == Path::new("/") => Err(SandboxError::InvalidPath),
        Ok(path) => Ok(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(SandboxError::NotFound),
        Err(_) => Err(SandboxError::Failed),
    }
}

fn is_searchable_file(path: &Path, prefix: &Path) -> bool {
    let Ok(kind) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !kind.file_type().is_file() && !kind.file_type().is_symlink() {
        return false;
    }
    let Ok(canon) = path.canonicalize() else {
        return false;
    };
    if canon != prefix && !canon.starts_with(prefix) {
        return false;
    }
    std::fs::metadata(&canon)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}
