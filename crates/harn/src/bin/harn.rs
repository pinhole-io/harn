use clap::{Parser, Subcommand};

use harn::{
    CliOverrides, ClientError, Config, ConfigError, DEFAULT_SOURCE, ServeError, chat,
    consume_event, fetch_info, follow_events, init_tracing, parse_meta, plugin_report, post_cancel,
    post_hello, post_ping, post_send, post_submit, serve,
};

#[derive(Parser)]
#[command(name = "harn", about = "Harn server and client")]
struct Cli {
    /// Write debug logs to stderr.
    #[arg(long, global = true)]
    debug: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    init_tracing(cli.debug);
    if let Err(err) = dispatch(cli.command).await {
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

async fn dispatch(command: Command) -> Result<(), CliError> {
    match command {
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
        Command::Submit { url, source, text } => {
            println!("{}", post_submit(&resolve_url(url)?, &text, &source).await?);
            Ok(())
        }
        Command::Cancel { url } => {
            println!("{}", post_cancel(&resolve_url(url)?, DEFAULT_SOURCE).await?);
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
