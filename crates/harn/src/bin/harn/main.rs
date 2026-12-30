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

mod behavior_tui;
mod cli_error;
mod skill;

#[cfg(test)]
use behavior_tui::{launch_tui_at, tui_package_dir};
#[cfg(test)]
use cli_error::CliError;
use skill::dispatch;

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
        /// Stop when the last `harn acp` client exits.
        #[arg(long, hide = true)]
        acp_lease: bool,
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

#[cfg(test)]
mod tests;
