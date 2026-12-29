use super::cli_error::{CliError, proposal_path};
use super::*;

pub(crate) fn propose_behavior(
    id: &str,
    file: &str,
    body_file: Option<PathBuf>,
) -> Result<(), CliError> {
    let mut text = String::new();
    if let Some(path) = body_file {
        text = std::fs::read_to_string(&path).map_err(|source| {
            CliError::Behavior(format!("failed to read {}: {source}", path.display()))
        })?;
    } else {
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|source| CliError::Behavior(format!("failed to read stdin: {source}")))?;
    }
    if text.len() > 64 * 1024 {
        return Err(CliError::Behavior("behavior file is invalid".to_string()));
    }
    harn::behavior::write_behavior(&proposal_path(id)?, file, &text)
        .map_err(|error| CliError::Behavior(error.to_string()))
}

pub(crate) fn show_behavior(id: &str) -> Result<(), CliError> {
    let view = harn::behavior::read_proposer(&proposal_path(id)?)
        .map_err(|error| CliError::Behavior(error.to_string()))?;
    println!("conversation_id={}", view.conversation_id);
    println!("command_id={}", view.command_id);
    println!("verifier={}", view.verifier);
    println!("file={}", view.file);
    println!("action={}", view.action);
    println!("{}", view.source);
    Ok(())
}

pub(crate) fn fail_behavior(
    id: &str,
    conversation: &str,
    command_id: &str,
    file: &str,
    action: &str,
    verifier: &str,
) -> Result<(), CliError> {
    let proposal = proposal_path(id)?;
    harn::behavior::store_failure(
        &proposal,
        &harn::behavior::FailureRecord {
            conversation_id: conversation.to_string(),
            command_id: command_id.to_string(),
            verifier: verifier.to_string(),
            action: action.to_string(),
            file: file.to_string(),
        },
    )
    .map_err(|error| CliError::Behavior(error.to_string()))
}

pub(crate) fn eval_behavior(id: &str) -> Result<(), CliError> {
    let proposal = proposal_path(id)?;
    let workspace = harn_workspace()?;
    let status = Process::new("cargo")
        .arg("test")
        .arg("-p")
        .arg("harn")
        .arg("--lib")
        .arg("--")
        .arg("turns::evals::behavior_edit_applies_after_turns_evals")
        .arg("--exact")
        .current_dir(&workspace)
        .env("HARN_BEHAVIOR_STAMP", id)
        .status()
        .map_err(|_| CliError::Behavior("turns/evals is not available".to_string()))?;
    if !status.success() {
        return Err(CliError::Behavior("turns/evals has not passed".to_string()));
    }
    let text = std::fs::read_to_string(proposal.join("eval.json"))
        .map_err(|_| CliError::Behavior("turns/evals has not passed".to_string()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| CliError::Behavior("turns/evals has not passed".to_string()))?;
    let suite = value.get("suite").and_then(|item| item.as_str());
    let passed = value.get("passed").and_then(|item| item.as_bool());
    if suite != Some(harn_lua::EVAL_SUITE) || passed != Some(true) {
        return Err(CliError::Behavior("turns/evals has not passed".to_string()));
    }
    Ok(())
}

pub(crate) fn harn_workspace() -> Result<PathBuf, CliError> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Some(workspace) = manifest.parent().and_then(Path::parent) else {
        return Err(CliError::Behavior(
            "turns/evals is not available".to_string(),
        ));
    };
    if !workspace.join("Cargo.toml").is_file() {
        return Err(CliError::Behavior(
            "turns/evals is not available".to_string(),
        ));
    }
    Ok(workspace.to_path_buf())
}

pub(crate) fn accept_behavior(id: &str) -> Result<(), CliError> {
    let config = Config::load(CliOverrides::default())?;
    let Some(lua_dir) = config.user_lua_dir() else {
        return Err(CliError::Behavior("lua directory is missing".to_string()));
    };
    harn::behavior::accept_behavior(lua_dir, &proposal_path(id)?)
        .map_err(|error| CliError::Behavior(error.to_string()))
}

pub(crate) fn resolve_url(url: Option<String>) -> Result<String, CliError> {
    if let Some(url) = url {
        return Ok(url);
    }
    Ok(Config::load(CliOverrides::default())?.url())
}

pub(crate) fn tui_package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../harn-tui")
}

/// Replace this process with the terminal client.
///
/// The script path is the sibling `harn-tui` package. Arguments are passed
/// without a shell.
pub(crate) fn launch_tui(
    url: &str,
    conversation: Option<&str>,
    debug: bool,
) -> Result<(), CliError> {
    launch_tui_at(&tui_package_dir(), url, conversation, debug)
}

pub(crate) fn launch_tui_at(
    dir: &Path,
    url: &str,
    conversation: Option<&str>,
    debug: bool,
) -> Result<(), CliError> {
    let entry = dir.join("src/index.tsx");
    if !entry.is_file() {
        return Err(CliError::TuiMissing(entry));
    }
    let mut command = Process::new("bun");
    command.arg("run").arg(&entry).arg("--url").arg(url);
    if let Some(conversation) = conversation {
        command.arg("--conversation").arg(conversation);
    }
    if debug && std::env::var_os("HARN_TUI_LOG").is_none() {
        command.env("HARN_TUI_LOG", "debug");
    }
    let err = command.exec();
    if err.kind() == ErrorKind::NotFound {
        return Err(CliError::BunMissing);
    }
    Err(CliError::TuiSpawn(err))
}
