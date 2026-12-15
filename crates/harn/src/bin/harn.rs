use std::io::{ErrorKind, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use clap::{Args, Parser, Subcommand};

use harn::{
    CliOverrides, ClientError, Config, ConfigError, DEFAULT_SOURCE, ServeError, SkillTierArg,
    consume_event, delete_skill,
    examples::chat::{chat, run_query},
    fetch_info, fetch_session, fetch_skill, fetch_skills, follow_events, init_tracing, parse_meta,
    plugin_report, post_branch, post_cancel, post_compact, post_fork, post_hello, post_new_session,
    post_ping, post_send, post_skill, post_submit, put_skill, serve_config,
};

#[derive(Parser)]
#[command(
    name = "harn",
    about = "Harn server and client",
    after_help = "With no command, harn opens the terminal client."
)]
struct Cli {
    /// Write debug logs to stderr.
    #[arg(long, global = true)]
    debug: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Args)]
struct UrlArgs {
    /// Server base URL. Default is the config listen address.
    #[arg(long, global = true)]
    url: Option<String>,
}

#[derive(Debug, Args)]
struct SourceArgs {
    /// Name stored as the event origin.
    #[arg(long, default_value = DEFAULT_SOURCE)]
    source: String,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the terminal client.
    Tui {
        #[command(flatten)]
        url: UrlArgs,
        /// Open this conversation.
        #[arg(long)]
        conversation: Option<String>,
    },
    /// List built-in plugins and whether config enables them.
    Plugins,
    /// Run Lua behavior commands.
    Lua {
        #[command(subcommand)]
        command: LuaCommand,
    },
    /// Review agent logs and store a skill or a Harn behavior proposal.
    Habits {
        #[command(subcommand)]
        command: Option<HabitsCommand>,
    },
    /// Speak Agent Client Protocol on stdio.
    Acp {
        #[command(flatten)]
        url: UrlArgs,
    },
    /// Listen on a loopback address.
    Server {
        /// Loopback IP address to bind. Default comes from config.
        #[arg(long)]
        host: Option<String>,
        /// TCP port to bind. Default comes from config.
        #[arg(long)]
        port: Option<u16>,
        /// Model ref. Default comes from config.
        #[arg(long)]
        model: Option<String>,
    },
    /// Print server info.
    Info {
        #[command(flatten)]
        url: UrlArgs,
    },
    /// Read prompts and print replies.
    Chat {
        #[command(flatten)]
        url: UrlArgs,
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Run one query without interactive user input.
    Run {
        #[command(flatten)]
        url: UrlArgs,
        #[command(flatten)]
        source: SourceArgs,
        /// Query text. Quote the text when it contains spaces.
        query: String,
    },
    /// Start one model turn.
    Submit {
        #[command(flatten)]
        url: UrlArgs,
        #[command(flatten)]
        source: SourceArgs,
        /// Prompt text. Quote the text when it contains spaces.
        text: String,
    },
    /// List skill ids and descriptions.
    Skills {
        #[command(flatten)]
        url: UrlArgs,
    },
    /// Show, set, delete, or invoke a skill.
    Skill {
        #[command(flatten)]
        url: UrlArgs,
        #[command(flatten)]
        source: SourceArgs,
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// Cancel the active turn.
    Cancel {
        #[command(flatten)]
        url: UrlArgs,
    },
    /// Inspect or change the active session.
    Session {
        #[command(flatten)]
        url: UrlArgs,
        #[command(subcommand)]
        command: Option<SessionCommand>,
    },
    /// Send or follow protocol events.
    Event {
        #[command(flatten)]
        url: UrlArgs,
        #[command(subcommand)]
        command: EventCommand,
    },
}

#[derive(Debug, Subcommand)]
enum SkillCommand {
    /// Print one skill body and tier.
    Show {
        /// Skill id from `harn skills`.
        id: String,
    },
    /// Create or replace a skill file.
    Set {
        /// Skill id. Lowercase letters, digits, and `-`.
        id: String,
        /// Write target: `user` or `project`.
        #[arg(long, value_enum)]
        tier: SkillTierArg,
        /// One-line description stored in front matter.
        #[arg(long, default_value = "")]
        description: String,
        /// Read the body from this file. Omit to read stdin.
        #[arg(long, value_name = "PATH")]
        body_file: Option<PathBuf>,
    },
    /// Delete a skill at one tier.
    Rm {
        /// Skill id from `harn skills`.
        id: String,
        /// Delete target: `user` or `project`.
        #[arg(long, value_enum)]
        tier: SkillTierArg,
    },
    /// Expand a skill and start one model turn.
    #[command(external_subcommand)]
    Invoke(Vec<String>),
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// Print the active session id and entry count.
    Show,
    /// Start an empty session. The previous file stays on disk.
    New {
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Summarize older messages on the active path.
    Compact {
        #[command(flatten)]
        source: SourceArgs,
        /// Optional focus for the summary.
        instructions: Option<String>,
    },
    /// Copy the active path into a new session file.
    Fork {
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Continue from an earlier entry.
    Branch {
        #[command(flatten)]
        source: SourceArgs,
        /// Entry id to continue from.
        entry_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum EventCommand {
    /// Send hello.
    Hello {
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Send ping.
    Ping {
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Send one named event.
    Send {
        #[command(flatten)]
        source: SourceArgs,
        /// Metadata pair. Repeat for more than one pair.
        #[arg(long = "meta", value_name = "KEY=VALUE")]
        meta: Vec<String>,
        /// Event name. Letters, digits, and `-` are typical. No spaces.
        name: String,
    },
    /// Print one event, then exit.
    Consume {
        /// Read an event with a sequence greater than this value.
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    /// Print events, then follow the live stream.
    Follow {
        /// Replay frames with a sequence greater than this value.
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
}

#[derive(Debug, Subcommand)]
enum HabitsCommand {
    /// Copy one skill proposal into each user skill directory.
    Accept {
        /// Proposal id.
        #[arg(long)]
        id: String,
    },
    /// Write the daily Mancer automation.
    Enable,
    /// Remove the daily Mancer automation.
    Disable,
}

#[derive(Debug, Subcommand)]
enum LuaCommand {
    /// Run `tests/*.lua` in the user directory and in opted-in packages.
    Test,
    /// Write one behavior file into a proposal.
    Propose {
        /// Proposal id.
        #[arg(long)]
        id: String,
        /// `prompt.lua`, `roles.lua`, or `middleware/<name>.lua`.
        #[arg(long)]
        file: String,
        /// Read the body from this file. Omit to read stdin.
        #[arg(long)]
        body_file: Option<PathBuf>,
    },
    /// Print the failure record and the one behavior file it names.
    Show {
        /// Proposal id.
        #[arg(long)]
        id: String,
    },
    /// Copy behavior Lua after `turns/evals` passes.
    Accept {
        /// Proposal id.
        #[arg(long)]
        id: String,
    },
    /// Write the failure record for one behavior file.
    Failure {
        /// Proposal id.
        #[arg(long)]
        id: String,
        /// Conversation id.
        #[arg(long)]
        conversation: String,
        /// Command id inside that conversation.
        #[arg(long)]
        command_id: String,
        /// `prompt.lua`, `roles.lua`, or `middleware/<name>.lua`.
        #[arg(long)]
        file: String,
        /// One line that names what the agent did.
        #[arg(long)]
        action: String,
        /// `fail` or `pass`.
        #[arg(long, default_value = "fail")]
        verifier: String,
    },
    /// Run `turns/evals` and stamp the proposal when the suite passes.
    Eval {
        /// Proposal id.
        #[arg(long)]
        id: String,
    },
}

#[derive(Debug, thiserror::Error)]
enum CliError {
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

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let acp = matches!(cli.command, Some(Command::Acp { .. }));
    if !acp {
        init_tracing(cli.debug);
    }
    let command = cli.command.unwrap_or(Command::Tui {
        url: UrlArgs { url: None },
        conversation: None,
    });
    if let Err(err) = dispatch(command, cli.debug).await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run_lua_tests() -> Result<(), CliError> {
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

fn accept_habit(id: &str) -> Result<(), CliError> {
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

fn proposal_path(id: &str) -> Result<PathBuf, CliError> {
    harn::behavior::proposal_dir(&harn::behavior::home(), id)
        .map_err(|error| CliError::Behavior(error.to_string()))
}

fn propose_behavior(id: &str, file: &str, body_file: Option<PathBuf>) -> Result<(), CliError> {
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

fn show_behavior(id: &str) -> Result<(), CliError> {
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

fn fail_behavior(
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

fn eval_behavior(id: &str) -> Result<(), CliError> {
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

fn harn_workspace() -> Result<PathBuf, CliError> {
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

fn accept_behavior(id: &str) -> Result<(), CliError> {
    let config = Config::load(CliOverrides::default())?;
    let Some(lua_dir) = config.user_lua_dir() else {
        return Err(CliError::Behavior("lua directory is missing".to_string()));
    };
    harn::behavior::accept_behavior(lua_dir, &proposal_path(id)?)
        .map_err(|error| CliError::Behavior(error.to_string()))
}

fn resolve_url(url: Option<String>) -> Result<String, CliError> {
    if let Some(url) = url {
        return Ok(url);
    }
    Ok(Config::load(CliOverrides::default())?.url())
}

fn tui_package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../harn-tui")
}

/// Replace this process with the terminal client.
///
/// The script path is the sibling `harn-tui` package. Arguments are passed
/// without a shell.
fn launch_tui(url: &str, conversation: Option<&str>, debug: bool) -> Result<(), CliError> {
    launch_tui_at(&tui_package_dir(), url, conversation, debug)
}

fn launch_tui_at(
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

async fn dispatch(command: Command, debug: bool) -> Result<(), CliError> {
    match command {
        Command::Tui { url, conversation } => {
            launch_tui(&resolve_url(url.url)?, conversation.as_deref(), debug)
        }
        Command::Acp { url } => harn::acp::run(resolve_url(url.url)?, debug)
            .await
            .map_err(CliError::Acp),
        Command::Server { host, port, model } => {
            let config = Config::load(CliOverrides {
                host: host.as_deref(),
                port,
                model: model.as_deref(),
            })?;
            serve_config(&config).await?;
            Ok(())
        }
        Command::Lua { command } => match command {
            LuaCommand::Test => run_lua_tests(),
            LuaCommand::Propose {
                id,
                file,
                body_file,
            } => propose_behavior(&id, &file, body_file),
            LuaCommand::Show { id } => show_behavior(&id),
            LuaCommand::Accept { id } => accept_behavior(&id),
            LuaCommand::Failure {
                id,
                conversation,
                command_id,
                file,
                action,
                verifier,
            } => fail_behavior(&id, &conversation, &command_id, &file, &action, &verifier),
            LuaCommand::Eval { id } => eval_behavior(&id),
        },
        Command::Habits { command } => match command {
            None => {
                let text = harn::habits::review().await.map_err(CliError::Behavior)?;
                println!("{text}");
                Ok(())
            }
            Some(HabitsCommand::Accept { id }) => accept_habit(&id),
            Some(HabitsCommand::Enable) => {
                harn::habits::enable_daily(&harn::habits::mancer_config_dir())
                    .map_err(CliError::Behavior)
            }
            Some(HabitsCommand::Disable) => {
                harn::habits::disable_daily(&harn::habits::mancer_config_dir())
                    .map_err(CliError::Behavior)
            }
        },
        Command::Plugins => {
            let config = Config::load(CliOverrides::default())?;
            let report = plugin_report(&config.plugins);
            for plugin in report.known {
                println!("id={} enabled={}", plugin.id, plugin.enabled);
                if !plugin.description.is_empty() {
                    println!("  {}", plugin.description);
                }
            }
            for id in report.unknown {
                println!("unknown={id}");
            }
            Ok(())
        }
        Command::Info { url } => {
            println!("{}", fetch_info(&resolve_url(url.url)?).await?);
            Ok(())
        }
        Command::Chat { url, source } => {
            chat(&resolve_url(url.url)?, &source.source).await?;
            Ok(())
        }
        Command::Run { url, source, query } => {
            run_query(&resolve_url(url.url)?, &source.source, &query).await?;
            Ok(())
        }
        Command::Submit { url, source, text } => {
            println!(
                "{}",
                post_submit(&resolve_url(url.url)?, &text, &source.source).await?
            );
            Ok(())
        }
        Command::Skills { url } => {
            println!("{}", fetch_skills(&resolve_url(url.url)?).await?);
            Ok(())
        }
        Command::Skill {
            url,
            source,
            command,
        } => dispatch_skill(url.url, source.source, command).await,
        Command::Cancel { url } => {
            println!(
                "{}",
                post_cancel(&resolve_url(url.url)?, DEFAULT_SOURCE).await?
            );
            Ok(())
        }
        Command::Session { url, command } => dispatch_session(url.url, command).await,
        Command::Event { url, command } => dispatch_event(url.url, command).await,
    }
}

async fn dispatch_skill(
    url: Option<String>,
    source: String,
    command: SkillCommand,
) -> Result<(), CliError> {
    let url = resolve_url(url)?;
    match command {
        SkillCommand::Show { id } => {
            println!("{}", fetch_skill(&url, &id).await?);
            Ok(())
        }
        SkillCommand::Set {
            id,
            tier,
            description,
            body_file,
        } => {
            let body = read_skill_body(body_file.as_deref())?;
            println!("{}", put_skill(&url, &id, tier, &description, &body).await?);
            Ok(())
        }
        SkillCommand::Rm { id, tier } => {
            println!("{}", delete_skill(&url, &id, tier).await?);
            Ok(())
        }
        SkillCommand::Invoke(parts) => {
            let mut parts = parts.into_iter();
            let id = parts.next().ok_or(CliError::SkillIdRequired)?;
            let args = parts.collect::<Vec<_>>().join(" ");
            println!("{}", post_skill(&url, &id, &args, &source).await?);
            Ok(())
        }
    }
}

fn read_skill_body(path: Option<&Path>) -> Result<String, CliError> {
    match path {
        Some(path) if path.as_os_str() != "-" => {
            std::fs::read_to_string(path).map_err(CliError::SkillBody)
        }
        _ => {
            use std::io::Read as _;
            let mut body = String::new();
            std::io::stdin()
                .read_to_string(&mut body)
                .map_err(CliError::SkillBody)?;
            Ok(body)
        }
    }
}

async fn dispatch_session(
    url: Option<String>,
    command: Option<SessionCommand>,
) -> Result<(), CliError> {
    let url = resolve_url(url)?;
    match command.unwrap_or(SessionCommand::Show) {
        SessionCommand::Show => {
            println!("{}", fetch_session(&url).await?);
            Ok(())
        }
        SessionCommand::New { source } => {
            println!("{}", post_new_session(&url, &source.source).await?);
            Ok(())
        }
        SessionCommand::Compact {
            source,
            instructions,
        } => {
            let text = instructions.unwrap_or_default();
            println!("{}", post_compact(&url, &text, &source.source).await?);
            Ok(())
        }
        SessionCommand::Fork { source } => {
            println!("{}", post_fork(&url, "", &source.source).await?);
            Ok(())
        }
        SessionCommand::Branch { source, entry_id } => {
            println!("{}", post_branch(&url, &entry_id, &source.source).await?);
            Ok(())
        }
    }
}

async fn dispatch_event(url: Option<String>, command: EventCommand) -> Result<(), CliError> {
    let url = resolve_url(url)?;
    match command {
        EventCommand::Hello { source } => {
            println!("{}", post_hello(&url, &source.source).await?);
            Ok(())
        }
        EventCommand::Ping { source } => {
            println!("{}", post_ping(&url, &source.source).await?);
            Ok(())
        }
        EventCommand::Send { source, meta, name } => {
            let meta = parse_meta(&meta)?;
            let pairs: Vec<(&str, &str)> = meta
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            println!("{}", post_send(&url, &name, &source.source, &pairs).await?);
            Ok(())
        }
        EventCommand::Consume { after } => {
            if let Some(line) = consume_event(&url, after).await? {
                println!("{line}");
            }
            Ok(())
        }
        EventCommand::Follow { after } => {
            follow_events(&url, after).await?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Cli, CliError, Command, DEFAULT_SOURCE, EventCommand, SessionCommand, SkillCommand,
        SkillTierArg, launch_tui_at,
    };
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        match Cli::try_parse_from(args) {
            Ok(cli) => cli,
            Err(err) => panic!("parse: {err}"),
        }
    }

    #[test]
    fn no_args_means_tui() {
        let cli = parse(&["harn"]);
        assert!(cli.command.is_none());
        assert!(!cli.debug);
    }

    #[test]
    fn debug_flag_without_command_means_tui() {
        let cli = parse(&["harn", "--debug"]);
        assert!(cli.command.is_none());
        assert!(cli.debug);
    }

    #[test]
    fn tui_command_accepts_url() {
        let cli = parse(&[
            "harn",
            "tui",
            "--conversation",
            "18f4a2",
            "--url",
            "http://127.0.0.1:4097",
        ]);
        match cli.command {
            Some(Command::Tui { url, conversation }) => {
                assert_eq!(url.url.as_deref(), Some("http://127.0.0.1:4097"));
                assert_eq!(conversation.as_deref(), Some("18f4a2"));
            }
            Some(_) => panic!("expected tui"),
            None => panic!("expected tui"),
        }
    }

    #[test]
    fn run_command_accepts_a_query() {
        let cli = parse(&["harn", "run", "inspect the repository"]);
        match cli.command {
            Some(Command::Run { url, source, query }) => {
                assert!(url.url.is_none());
                assert_eq!(source.source, DEFAULT_SOURCE);
                assert_eq!(query, "inspect the repository");
            }
            Some(_) => panic!("expected run"),
            None => panic!("expected run"),
        }
    }

    #[test]
    fn server_command_still_parses() {
        let cli = parse(&["harn", "server", "--port", "4097"]);
        match cli.command {
            Some(Command::Server { host, port, model }) => {
                assert!(host.is_none());
                assert_eq!(port, Some(4097));
                assert!(model.is_none());
            }
            Some(_) => panic!("expected server"),
            None => panic!("expected server"),
        }
    }

    #[test]
    fn skill_show_set_and_invoke_parse() {
        let show = parse(&["harn", "skill", "show", "debug"]);
        match show.command {
            Some(Command::Skill { command, .. }) => match command {
                SkillCommand::Show { id } => assert_eq!(id, "debug"),
                other => panic!("expected show: {other:?}"),
            },
            other => panic!("expected skill: {other:?}"),
        }

        let set = parse(&[
            "harn",
            "skill",
            "set",
            "debug",
            "--tier",
            "project",
            "--description",
            "Local",
            "--body-file",
            "skill.md",
        ]);
        match set.command {
            Some(Command::Skill { command, .. }) => match command {
                SkillCommand::Set {
                    id,
                    tier,
                    description,
                    body_file,
                } => {
                    assert_eq!(id, "debug");
                    assert_eq!(tier, SkillTierArg::Project);
                    assert_eq!(description, "Local");
                    assert_eq!(
                        body_file
                            .as_deref()
                            .map(|path| path.to_string_lossy().into_owned()),
                        Some("skill.md".into())
                    );
                }
                other => panic!("expected set: {other:?}"),
            },
            other => panic!("expected skill: {other:?}"),
        }

        let invoke = parse(&["harn", "skill", "debug", "focus on tests"]);
        match invoke.command {
            Some(Command::Skill { command, .. }) => match command {
                SkillCommand::Invoke(parts) => {
                    assert_eq!(parts, ["debug", "focus on tests"]);
                }
                other => panic!("expected invoke: {other:?}"),
            },
            other => panic!("expected skill: {other:?}"),
        }
    }

    #[test]
    fn session_with_no_subcommand_means_show() {
        let cli = parse(&["harn", "session"]);
        match cli.command {
            Some(Command::Session { url, command }) => {
                assert!(url.url.is_none());
                assert!(command.is_none());
            }
            Some(_) => panic!("expected session"),
            None => panic!("expected session"),
        }
    }

    #[test]
    fn session_branch_parses_under_session() {
        let cli = parse(&[
            "harn",
            "session",
            "branch",
            "entry-1",
            "--url",
            "http://127.0.0.1:4097",
        ]);
        match cli.command {
            Some(Command::Session { url, command }) => {
                assert_eq!(url.url.as_deref(), Some("http://127.0.0.1:4097"));
                match command {
                    Some(SessionCommand::Branch { source, entry_id }) => {
                        assert_eq!(source.source, DEFAULT_SOURCE);
                        assert_eq!(entry_id, "entry-1");
                    }
                    other => panic!("expected branch: {other:?}"),
                }
            }
            Some(_) => panic!("expected session"),
            None => panic!("expected session"),
        }
    }

    #[test]
    fn event_send_parses_under_event() {
        let cli = parse(&["harn", "event", "send", "ping-custom", "--meta", "k=v"]);
        match cli.command {
            Some(Command::Event { command, .. }) => match command {
                EventCommand::Send { name, meta, source } => {
                    assert_eq!(name, "ping-custom");
                    assert_eq!(meta, vec!["k=v"]);
                    assert_eq!(source.source, DEFAULT_SOURCE);
                }
                other => panic!("expected send: {other:?}"),
            },
            Some(_) => panic!("expected event"),
            None => panic!("expected event"),
        }
    }

    #[test]
    fn tui_entry_exists() {
        let entry = super::tui_package_dir().join("src/index.tsx");
        assert!(entry.is_file(), "missing {}", entry.display());
    }

    #[test]
    fn missing_tui_entry_is_an_error() {
        let dir = std::env::temp_dir().join(format!("harn-tui-missing-{}", std::process::id()));
        if let Err(err) = std::fs::create_dir_all(&dir) {
            panic!("temp dir: {err}");
        }
        let result = launch_tui_at(&dir, "http://127.0.0.1:4097", Some("18f4a2"), false);
        let _ = std::fs::remove_dir_all(&dir);
        match result {
            Err(CliError::TuiMissing(_)) => {}
            Ok(()) => panic!("expected missing tui"),
            Err(err) => panic!("expected missing tui: {err}"),
        }
    }
}
