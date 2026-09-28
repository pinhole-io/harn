use std::net::SocketAddr;

use clap::{Parser, Subcommand};

use harn::{
    BindError, ClientError, DEFAULT_SOURCE, ServeError, consume_event, fetch_info, follow_events,
    init_tracing, parse_bind, parse_meta, post_hello, post_ping, post_send, serve,
};

const DEFAULT_URL: &str = "http://127.0.0.1:4097";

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
    /// Listen on a loopback address.
    Server {
        /// Loopback IP address to bind.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// TCP port to bind.
        #[arg(long, default_value_t = 4097)]
        port: u16,
    },
    /// Print server info.
    Info {
        /// Server base URL.
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
    },
    /// Send hello.
    Hello {
        /// Server base URL.
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Send ping.
    Ping {
        /// Server base URL.
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Send one named event.
    Send {
        /// Server base URL.
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        /// Name stored as the event origin.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
        /// Metadata pair. Repeat for more than one pair.
        #[arg(long = "meta", value_name = "KEY=VALUE")]
        meta: Vec<String>,
        /// Event name. Letters, digits, and `-` are typical. No spaces.
        name: String,
    },
    /// Print one event, then exit.
    Consume {
        /// Server base URL.
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        /// Read an event with a sequence greater than this value.
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    /// Print events, then follow the live stream.
    Events {
        /// Server base URL.
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        /// Replay frames with a sequence greater than this value.
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error(transparent)]
    Bind(#[from] BindError),
    #[error(transparent)]
    Serve(#[from] ServeError),
    #[error(transparent)]
    Client(#[from] ClientError),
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

async fn dispatch(command: Command) -> Result<(), CliError> {
    match command {
        Command::Server { host, port } => {
            let addr: SocketAddr = parse_bind(&host, port)?;
            serve(addr).await?;
            Ok(())
        }
        Command::Info { url } => {
            println!("{}", fetch_info(&url).await?);
            Ok(())
        }
        Command::Hello { url, source } => {
            println!("{}", post_hello(&url, &source).await?);
            Ok(())
        }
        Command::Ping { url, source } => {
            println!("{}", post_ping(&url, &source).await?);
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
            println!("{}", post_send(&url, &name, &source, &pairs).await?);
            Ok(())
        }
        Command::Consume { url, after } => {
            if let Some(line) = consume_event(&url, after).await? {
                println!("{line}");
            }
            Ok(())
        }
        Command::Events { url, after } => {
            follow_events(&url, after).await?;
            Ok(())
        }
    }
}
