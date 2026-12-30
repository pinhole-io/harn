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
        Some(Command::Server {
            host,
            port,
            model,
            acp_lease,
        }) => {
            assert!(host.is_none());
            assert_eq!(port, Some(4097));
            assert!(model.is_none());
            assert!(!acp_lease);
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
