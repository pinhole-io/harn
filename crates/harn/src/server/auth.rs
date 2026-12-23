//! Per-run bearer token and loopback host checks.

#[cfg(not(test))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;

use axum::http::{HeaderMap, StatusCode, header};

use super::serve::ServeError;

#[cfg(test)]
pub(crate) const TEST_BEARER: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[cfg_attr(test, allow(dead_code))]
const TOKEN_BYTES: usize = 32;
#[cfg_attr(test, allow(dead_code))]
const TOKEN_FILE: &str = "server.token";

/// Bearer token for one server process.
pub(crate) struct ServerAuth {
    token: String,
    path: Mutex<Option<PathBuf>>,
}

impl ServerAuth {
    pub(crate) fn issue() -> Result<Self, ServeError> {
        let token = issue_token()?;
        Ok(Self {
            token,
            path: Mutex::new(None),
        })
    }

    /// Write the token where local clients can read it.
    pub(crate) fn persist(&self) -> Result<(), ServeError> {
        #[cfg(test)]
        {
            Ok(())
        }
        #[cfg(not(test))]
        {
            let path = harn_home().join(TOKEN_FILE);
            write_token(&path, &self.token)?;
            match self.path.lock() {
                Ok(mut slot) => *slot = Some(path),
                Err(_) => {
                    return Err(ServeError::Config(
                        "server token is unavailable".to_string(),
                    ));
                }
            }
            Ok(())
        }
    }

    pub(crate) fn clear_file(&self) {
        let path = match self.path.lock() {
            Ok(mut slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(crate) fn authorize(&self, headers: &HeaderMap) -> bool {
        let Some(value) = headers.get(header::AUTHORIZATION) else {
            return false;
        };
        let Ok(value) = value.to_str() else {
            return false;
        };
        let Some(token) = value.strip_prefix("Bearer ") else {
            return false;
        };
        constant_time_eq(self.token.as_bytes(), token.as_bytes())
    }
}

#[cfg_attr(test, allow(dead_code))]
pub(crate) fn harn_home() -> PathBuf {
    if let Ok(value) = std::env::var("HARN_HOME") {
        let value = value.trim();
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim();
        if !home.is_empty() {
            return PathBuf::from(home).join(".harn");
        }
    }
    std::env::temp_dir().join("harn")
}

pub(crate) fn read_bearer() -> Result<String, &'static str> {
    #[cfg(test)]
    {
        Ok(TEST_BEARER.to_string())
    }
    #[cfg(not(test))]
    {
        let text = std::fs::read_to_string(harn_home().join(TOKEN_FILE))
            .map_err(|_| "server token is missing")?;
        let token = text.trim();
        if token.len() != TOKEN_BYTES * 2 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("server token is invalid");
        }
        Ok(token.to_string())
    }
}

pub(crate) fn host_is_loopback(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    let name = if let Some(name) = host.strip_prefix('[') {
        let Some((name, rest)) = name.split_once(']') else {
            return false;
        };
        if !rest.is_empty() && !rest.starts_with(':') {
            return false;
        }
        name
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if port.chars().all(|ch| ch.is_ascii_digit()) => name,
            Some(_) => return false,
            None => host,
        }
    };
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "::1"
}

pub(crate) fn browser_origin(headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| !value.trim().is_empty())
}

pub(crate) fn reject_transport(headers: &HeaderMap) -> Option<StatusCode> {
    if browser_origin(headers) {
        return Some(StatusCode::FORBIDDEN);
    }
    if let Some(host) = headers.get(header::HOST) {
        let Ok(host) = host.to_str() else {
            return Some(StatusCode::BAD_REQUEST);
        };
        if !host_is_loopback(host) {
            return Some(StatusCode::MISDIRECTED_REQUEST);
        }
    }
    None
}

fn issue_token() -> Result<String, ServeError> {
    #[cfg(test)]
    {
        Ok(TEST_BEARER.to_string())
    }
    #[cfg(not(test))]
    {
        let mut bytes = [0u8; TOKEN_BYTES];
        let mut file = std::fs::File::open("/dev/urandom")
            .map_err(|_| ServeError::Config("server token is unavailable".to_string()))?;
        std::io::Read::read_exact(&mut file, &mut bytes)
            .map_err(|_| ServeError::Config("server token is unavailable".to_string()))?;
        Ok(hex_encode(&bytes))
    }
}

fn constant_time_eq(expected: &[u8], provided: &[u8]) -> bool {
    let mut diff = expected.len() ^ provided.len();
    for (index, byte) in expected.iter().enumerate() {
        let other = provided.get(index).copied().unwrap_or(0);
        diff |= usize::from(*byte ^ other);
    }
    diff == 0
}

#[cfg(not(test))]
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(not(test))]
fn write_token(path: &Path, token: &str) -> Result<(), ServeError> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

    let Some(parent) = path.parent() else {
        return Err(ServeError::Config(
            "server token is unavailable".to_string(),
        ));
    };
    if let Ok(meta) = std::fs::symlink_metadata(parent)
        && meta.file_type().is_symlink()
    {
        return Err(ServeError::Config(
            "server token is unavailable".to_string(),
        ));
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| ServeError::Config("server token is unavailable".to_string()))?;
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
        .map_err(|_| ServeError::Config("server token is unavailable".to_string()))?;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(ServeError::Config(
            "server token is unavailable".to_string(),
        ));
    }
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(0x20000);
    let mut file = options
        .open(path)
        .map_err(|_| ServeError::Config("server token is unavailable".to_string()))?;
    file.write_all(token.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all())
        .map_err(|_| ServeError::Config("server token is unavailable".to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{browser_origin, constant_time_eq, host_is_loopback};
    use axum::http::HeaderMap;

    #[test]
    fn loopback_hosts_pass() {
        assert!(host_is_loopback("localhost"));
        assert!(host_is_loopback("localhost:4219"));
        assert!(host_is_loopback("127.0.0.1:4219"));
        assert!(host_is_loopback("[::1]:4219"));
    }

    #[test]
    fn public_hosts_fail() {
        assert!(!host_is_loopback("evil.example"));
        assert!(!host_is_loopback("127.0.0.1.evil.example"));
        assert!(!host_is_loopback(""));
    }

    #[test]
    fn token_compare_rejects_a_different_value() {
        let expected = b"0123456789abcdef";
        assert!(constant_time_eq(expected, expected));
        assert!(!constant_time_eq(expected, b"0123456789abcdee"));
        assert!(!constant_time_eq(expected, b"short"));
    }

    #[test]
    fn any_origin_is_a_browser() {
        let mut headers = HeaderMap::new();
        assert!(!browser_origin(&headers));
        headers.insert(
            "origin",
            "http://127.0.0.1"
                .parse()
                .unwrap_or_else(|error| panic!("origin: {error:?}")),
        );
        assert!(browser_origin(&headers));
    }
}
