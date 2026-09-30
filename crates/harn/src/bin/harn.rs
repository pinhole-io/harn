use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use clap::{Parser, Subcommand};

use harn::{
    CliOverrides, ClientError, Config, ConfigError, DEFAULT_SOURCE, ServeError, consume_event,
    examples::chat::{chat, run_query},
    fetch_info, fetch_session, follow_events, init_tracing, parse_meta, plugin_report, post_branch,
    post_cancel, post_compact, post_fork, post_hello, post_new_session, post_ping, post_send,
    post_submit, serve,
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

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the terminal client.
    Tui {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
    },
    /// List built-in plugins and whether config enables them.
    Plugins,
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
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
    },
    /// Send hello.
    Hello {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Send ping.
    Ping {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Send one named event.
    Send {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
        /// Metadata pair. Repeat for more than one pair.
        #[arg(long = "meta", value_name = "KEY=VALUE")]
        meta: Vec<String>,
        /// Event name. Letters, digits, and `-` are typical. No spaces.
        name: String,
    },
    /// Read prompts and print replies.
    Chat {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Run one query without interactive user input.
    Run {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
        /// Query text. Quote the text when it contains spaces.
        query: String,
    },
    /// Start one model turn.
    Submit {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
        /// Prompt text. Quote the text when it contains spaces.
        text: String,
    },
    /// Cancel the active turn.
    Cancel {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
    },
    /// Print the active session id and entry count.
    Session {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
    },
    /// Start an empty session. The previous file stays on disk.
    New {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Summarize older messages on the active path.
    Compact {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
        /// Optional focus for the summary.
        instructions: Option<String>,
    },
    /// Copy the active path into a new session file.
    Fork {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Continue from an earlier entry.
    Branch {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
        /// Entry id to continue from.
        entry_id: String,
    },
    /// Print one event, then exit.
    Consume {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Read an event with a sequence greater than this value.
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    /// Print events, then follow the live stream.
    Events {
        /// Server base URL. Default is the config listen address.
        #[arg(long)]
        url: Option<String>,
        /// Replay frames with a sequence greater than this value.
        #[arg(long, default_value_t = 0)]
        after: u64,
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
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    init_tracing(cli.debug);
    let command = cli.command.unwrap_or(Command::Tui { url: None });
    if let Err(err) = dispatch(command, cli.debug).await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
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
/// The script path is the sibling `harn-tui` package. `url` is one argv
/// element. This function does not use a shell.
fn launch_tui(url: &str, debug: bool) -> Result<(), CliError> {
    launch_tui_at(&tui_package_dir(), url, debug)
}

fn launch_tui_at(dir: &Path, url: &str, debug: bool) -> Result<(), CliError> {
    let entry = dir.join("src/index.tsx");
    if !entry.is_file() {
        return Err(CliError::TuiMissing(entry));
    }
    let mut command = Process::new("bun");
    command.arg("run").arg(&entry).arg("--url").arg(url);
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
        Command::Tui { url } => launch_tui(&resolve_url(url)?, debug),
        Command::Server { host, port, model } => {
            let config = Config::load(CliOverrides {
                host: host.as_deref(),
                port,
                model: model.as_deref(),
            })?;
            serve(
                config.listen,
                &config.model,
                &config.plugins,
                &config.thinking,
                config.max_tool_rounds,
                &config.capabilities,
            )
            .await?;
            Ok(())
        }
        Command::Plugins => {
            let config = Config::load(CliOverrides::default())?;
            let report = plugin_report(&config.plugins);
            for plugin in report.known {
                println!("id={} enabled={}", plugin.id, plugin.enabled);
            }
            for id in report.unknown {
                println!("unknown={id}");
            }
            Ok(())
        }
        Command::Info { url } => {
            println!("{}", fetch_info(&resolve_url(url)?).await?);
            Ok(())
        }
        Command::Hello { url, source } => {
            println!("{}", post_hello(&resolve_url(url)?, &source).await?);
            Ok(())
        }
        Command::Ping { url, source } => {
            println!("{}", post_ping(&resolve_url(url)?, &source).await?);
            Ok(())
        }
        Command::Send {
            url,
            source,
            meta,
            name,
        } => {
            let meta = parse_meta(&meta)?;
            let pairs: Vec<(&str, &str)> = meta
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            println!(
                "{}",
                post_send(&resolve_url(url)?, &name, &source, &pairs).await?
            );
            Ok(())
        }
        Command::Chat { url, source } => {
            chat(&resolve_url(url)?, &source).await?;
            Ok(())
        }
        Command::Run { url, source, query } => {
            run_query(&resolve_url(url)?, &source, &query).await?;
            Ok(())
        }
        Command::Submit { url, source, text } => {
            println!("{}", post_submit(&resolve_url(url)?, &text, &source).await?);
            Ok(())
        }
        Command::Cancel { url } => {
            println!("{}", post_cancel(&resolve_url(url)?, DEFAULT_SOURCE).await?);
            Ok(())
        }
        Command::Session { url } => {
            println!("{}", fetch_session(&resolve_url(url)?).await?);
            Ok(())
        }
        Command::New { url, source } => {
            println!("{}", post_new_session(&resolve_url(url)?, &source).await?);
            Ok(())
        }
        Command::Compact {
            url,
            source,
            instructions,
        } => {
            let text = instructions.unwrap_or_default();
            println!(
                "{}",
                post_compact(&resolve_url(url)?, &text, &source).await?
            );
            Ok(())
        }
        Command::Fork { url, source } => {
            println!("{}", post_fork(&resolve_url(url)?, "", &source).await?);
            Ok(())
        }
        Command::Branch {
            url,
            source,
            entry_id,
        } => {
            println!(
                "{}",
                post_branch(&resolve_url(url)?, &entry_id, &source).await?
            );
            Ok(())
        }
        Command::Consume { url, after } => {
            if let Some(line) = consume_event(&resolve_url(url)?, after).await? {
                println!("{line}");
            }
            Ok(())
        }
        Command::Events { url, after } => {
            follow_events(&resolve_url(url)?, after).await?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cli, CliError, Command, DEFAULT_SOURCE, launch_tui_at};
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
        let cli = parse(&["harn", "tui", "--url", "http://127.0.0.1:4097"]);
        match cli.command {
            Some(Command::Tui { url }) => assert_eq!(url.as_deref(), Some("http://127.0.0.1:4097")),
            Some(_) => panic!("expected tui"),
            None => panic!("expected tui"),
        }
    }

    #[test]
    fn run_command_accepts_a_query() {
        let cli = parse(&["harn", "run", "inspect the repository"]);
        match cli.command {
            Some(Command::Run { url, source, query }) => {
                assert!(url.is_none());
                assert_eq!(source, DEFAULT_SOURCE);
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
        let result = launch_tui_at(&dir, "http://127.0.0.1:4097", false);
        let _ = std::fs::remove_dir_all(&dir);
        match result {
            Err(CliError::TuiMissing(_)) => {}
            Ok(()) => panic!("expected missing tui"),
            Err(err) => panic!("expected missing tui: {err}"),
        }
    }
}
