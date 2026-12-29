use super::*;

pub(super) fn parse_opts<'a>(
    args: &'a [String],
    opts: &[Opt],
) -> Result<(Vec<Parsed>, &'a [String]), SandboxError> {
    let mut index = 0;
    let mut parsed = Vec::new();
    while index < args.len() {
        if parsed.len() == 32 {
            return Err(SandboxError::DockerRefused);
        }
        let arg = args[index].as_str();
        if arg == "--" {
            return Ok((parsed, &args[index + 1..]));
        }
        if arg == "-" || !arg.starts_with('-') {
            return Ok((parsed, &args[index..]));
        }
        if let Some(body) = arg.strip_prefix("--") {
            parsed.push(parse_long(body, args, opts, &mut index)?);
            index += 1;
            continue;
        }
        parsed.extend(parse_short(arg, args, opts, &mut index)?);
        index += 1;
    }
    Ok((parsed, &[]))
}

pub(super) fn parse_long(
    body: &str,
    args: &[String],
    opts: &[Opt],
    index: &mut usize,
) -> Result<Parsed, SandboxError> {
    let (name, inline) = match body.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (body, None),
    };
    let Some(opt) = opts.iter().find(|item| item.long == name) else {
        return Err(SandboxError::DockerRefused);
    };
    if opt.value {
        let value = if let Some(value) = inline {
            value.to_string()
        } else {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or(SandboxError::DockerRefused)?
        };
        if !valid_flag_value(&value) {
            return Err(SandboxError::DockerRefused);
        }
        return Ok(Parsed {
            long: opt.long,
            value: Some(value),
        });
    }
    if inline.is_some() {
        return Err(SandboxError::DockerRefused);
    }
    Ok(Parsed {
        long: opt.long,
        value: None,
    })
}

pub(super) fn parse_short(
    arg: &str,
    args: &[String],
    opts: &[Opt],
    index: &mut usize,
) -> Result<Vec<Parsed>, SandboxError> {
    let body = arg.strip_prefix('-').ok_or(SandboxError::DockerRefused)?;
    let mut chars = body.chars();
    let Some(first) = chars.next() else {
        return Err(SandboxError::DockerRefused);
    };
    let rest: String = chars.collect();
    let Some(opt) = opts.iter().find(|item| item.short == Some(first)) else {
        return Err(SandboxError::DockerRefused);
    };
    if opt.value {
        let value = if rest.is_empty() {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or(SandboxError::DockerRefused)?
        } else {
            rest
        };
        if !valid_flag_value(&value) {
            return Err(SandboxError::DockerRefused);
        }
        return Ok(vec![Parsed {
            long: opt.long,
            value: Some(value),
        }]);
    }
    if rest.is_empty() {
        return Ok(vec![Parsed {
            long: opt.long,
            value: None,
        }]);
    }
    let mut cluster = String::new();
    cluster.push(first);
    cluster.push_str(&rest);
    let mut parsed = Vec::new();
    for ch in cluster.chars() {
        let Some(item) = opts
            .iter()
            .find(|item| item.short == Some(ch) && !item.value)
        else {
            return Err(SandboxError::DockerRefused);
        };
        parsed.push(Parsed {
            long: item.long,
            value: None,
        });
    }
    Ok(parsed)
}

pub(super) fn valid_flag_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_VALUE && !value.starts_with('-') && !has_control(value)
}

pub(super) fn valid_command_arg(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_VALUE && !has_control(value)
}

pub(super) fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

pub(super) fn valid_image(image: &str) -> bool {
    let Some(first) = image.chars().next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && image.len() <= 512
        && !image.contains("..")
        && image
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '/' | '-' | '@'))
}

pub(super) fn valid_target(value: &str) -> bool {
    let Some(first) = value.chars().next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && value.len() <= 128
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

pub(super) fn valid_platform(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.'))
}

pub(super) fn valid_assignment(value: &str, require_value: bool) -> bool {
    let Some((key, rest)) = value.split_once('=') else {
        return false;
    };
    if require_value && rest.is_empty() {
        return false;
    }
    valid_name(key)
}

pub(super) fn valid_env(value: &str) -> bool {
    match value.split_once('=') {
        Some((key, _)) => valid_name(key),
        None => valid_name(value),
    }
}

pub(super) fn valid_name(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(ch) if ch == '_' || ch.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

pub(super) fn valid_user(value: &str) -> bool {
    if value == "0" || value.eq_ignore_ascii_case("root") || value.starts_with("0:") {
        return false;
    }
    let numeric = !value.is_empty()
        && value.matches(':').count() <= 1
        && value
            .split(':')
            .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()));
    numeric || valid_name(value)
}

pub(super) fn cwd_arg(cwd: &Path) -> Result<String, SandboxError> {
    path_text(cwd)
}

pub(super) fn mount_source(cwd: &Path) -> Result<String, SandboxError> {
    let text = path_text(cwd)?;
    if text.contains(',') || text.contains('=') || text.contains(':') {
        return Err(SandboxError::InvalidPath);
    }
    Ok(text)
}

pub(super) fn path_text(cwd: &Path) -> Result<String, SandboxError> {
    let Some(text) = cwd.to_str() else {
        return Err(SandboxError::InvalidPath);
    };
    if text.is_empty() || has_control(text) {
        return Err(SandboxError::InvalidPath);
    }
    Ok(text.to_string())
}

pub(super) fn host_user() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?;
            rest.split_whitespace().next().map(str::to_string)
        })
    };
    match (field("Uid:"), field("Gid:")) {
        (Some(uid), Some(gid)) => format!("{uid}:{gid}"),
        _ => "65534:65534".to_string(),
    }
}

pub(super) fn container_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("harn-{}-{n}", std::process::id())
}

pub(super) fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

pub(super) fn child_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string()
    })
}

pub(super) async fn capture(
    program: &Path,
    cwd: &Path,
    config_dir: &Path,
    args: &[String],
    limits: &Limits,
) -> Result<std::process::Output, SandboxError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", child_path())
        .env("DOCKER_CONFIG", config_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = None;
    for attempt in 0..5 {
        match cmd.spawn() {
            Ok(spawned) => {
                child = Some(spawned);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SandboxError::DockerUnavailable);
            }
            // A just-written stand-in for `docker` can still be busy to execute.
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 4 => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(_) => return Err(SandboxError::DockerFailed),
        }
    }
    let mut child = child.ok_or(SandboxError::DockerFailed)?;
    let mut stdout = child.stdout.take().ok_or(SandboxError::DockerFailed)?;
    let mut stderr = child.stderr.take().ok_or(SandboxError::DockerFailed)?;
    let max_output = limits.max_output;
    let run = async {
        let (stdout, stderr) = tokio::try_join!(
            read_bounded(&mut stdout, max_output),
            read_bounded(&mut stderr, max_output),
        )?;
        let status = child.wait().await.map_err(|_| SandboxError::DockerFailed)?;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    };
    match tokio::time::timeout(limits.timeout, run).await {
        Ok(result) => result,
        Err(_) => Err(SandboxError::TimedOut),
    }
}

pub(super) async fn read_bounded<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_output: usize,
) -> Result<Vec<u8>, SandboxError> {
    let mut output = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let count = reader
            .read(&mut chunk)
            .await
            .map_err(|_| SandboxError::DockerFailed)?;
        if count == 0 {
            return Ok(output);
        }
        let room = max_output.saturating_sub(output.len());
        if count > room {
            return Err(SandboxError::OutputTooLarge);
        }
        output.extend_from_slice(&chunk[..count]);
    }
}
