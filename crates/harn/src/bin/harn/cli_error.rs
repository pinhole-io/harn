use super::*;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error(transparent)]
    Serve(#[from] ServeError),
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("tui client is missing: {0}")]
    TuiMissing(PathBuf),
    #[error("bun is not on PATH")]
    BunMissing,
    #[error("failed to start the tui: {0}")]
    TuiSpawn(#[source] std::io::Error),
    #[error("failed to read skill body: {0}")]
    SkillBody(#[source] std::io::Error),
    #[error("skill id is required")]
    SkillIdRequired,
    #[error("{0}")]
    Acp(String),
    #[error("lua tests failed")]
    LuaTests,
    #[error("{0}")]
    Behavior(String),
}

pub(crate) fn run_lua_tests() -> Result<(), CliError> {
    let config = Config::load(CliOverrides::default())?;
    let dirs = config.lua_dirs();
    if dirs.iter().all(|dir| !dir.is_dir()) {
        println!("no lua tests");
        return Ok(());
    }
    let results =
        harn_lua::run_tests(&dirs).map_err(|error| ConfigError::Lua(error.to_string()))?;
    if results.is_empty() {
        println!("no lua tests");
        return Ok(());
    }
    let mut failed = false;
    for result in results {
        if result.passed {
            println!("pass {} {}", result.file, result.name);
        } else {
            failed = true;
            println!("fail {} {}: {}", result.file, result.name, result.message);
        }
    }
    if failed {
        Err(CliError::LuaTests)
    } else {
        Ok(())
    }
}

pub(crate) fn accept_habit(id: &str) -> Result<(), CliError> {
    let proposal = proposal_path(id)?;
    let Some(user_home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) else {
        return Err(CliError::Behavior(
            "skill target is unavailable".to_string(),
        ));
    };
    let targets = harn::habits::skill_targets(&harn::behavior::home(), Path::new(&user_home));
    harn::habits::accept_skill(&proposal, &targets).map_err(CliError::Behavior)?;
    println!("{id}");
    Ok(())
}

pub(crate) fn proposal_path(id: &str) -> Result<PathBuf, CliError> {
    harn::behavior::proposal_dir(&harn::behavior::home(), id)
        .map_err(|error| CliError::Behavior(error.to_string()))
}
