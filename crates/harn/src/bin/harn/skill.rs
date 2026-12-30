use super::behavior_tui::{
    accept_behavior, eval_behavior, fail_behavior, launch_tui, propose_behavior, resolve_url,
    show_behavior,
};
use super::cli_error::{CliError, accept_habit, run_lua_tests};
use super::*;

pub(crate) async fn dispatch(command: Command, debug: bool) -> Result<(), CliError> {
    match command {
        Command::Tui { url, conversation } => {
            launch_tui(&resolve_url(url.url)?, conversation.as_deref(), debug)
        }
        Command::Acp { url } => harn::acp::run(resolve_url(url.url)?, debug)
            .await
            .map_err(CliError::Acp),
        Command::Server {
            host,
            port,
            model,
            acp_lease,
        } => {
            let config = Config::load(CliOverrides {
                host: host.as_deref(),
                port,
                model: model.as_deref(),
            })?;
            if acp_lease {
                harn::serve_leased_config(&config).await?;
            } else {
                serve_config(&config).await?;
            }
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

pub(crate) async fn dispatch_skill(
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

pub(crate) fn read_skill_body(path: Option<&Path>) -> Result<String, CliError> {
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

pub(crate) async fn dispatch_session(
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

pub(crate) async fn dispatch_event(
    url: Option<String>,
    command: EventCommand,
) -> Result<(), CliError> {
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
