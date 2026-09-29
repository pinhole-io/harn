//! Line-at-a-time chat against a running server.
//!
//! The prompt is on stderr. The reply is on stdout. `/quit`, end of input, or
//! Ctrl-C leaves. Ctrl-C also cancels the active turn.

use std::io::{self, Write};
use std::time::Duration;

use harn_protocol::v1::{self, AgentEventEnvelope};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::client::{
    ClientError, EventStream, create_conversation, fetch_server_info, post_cancel,
    post_conversation_cancel, submit_ack, unattended_submit_conversation_ack,
};

/// Read prompts until `/quit`, end of input, or Ctrl-C. Print each reply.
pub async fn chat(base_url: &str, source: &str) -> Result<(), ClientError> {
    let stop = CancellationToken::new();
    let watch = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            watch.cancel();
        }
    });
    let mut lines = stdin_lines();
    loop {
        prompt()?;
        let line = tokio::select! {
            biased;
            () = stop.cancelled() => {
                let _ = writeln!(io::stderr());
                return Ok(());
            }
            line = lines.recv() => line,
        };
        let Some(line) = line.flatten() else {
            return Ok(());
        };
        match classify_line(&line) {
            Line::Quit => return Ok(()),
            Line::Empty => continue,
            Line::Text(text) => {
                if play_turn(base_url, source, &text, &stop, Target::Root).await? == Step::Exit {
                    return Ok(());
                }
            }
        }
    }
}

/// Run one query without interactive input and print its reply.
pub async fn run_query(base_url: &str, source: &str, text: &str) -> Result<(), ClientError> {
    let stop = CancellationToken::new();
    let watch = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            watch.cancel();
        }
    });
    let conversation_id = create_conversation(base_url, true).await?;
    let _ = play_turn(
        base_url,
        source,
        text,
        &stop,
        Target::Internal(&conversation_id),
    )
    .await?;
    Ok(())
}

fn stdin_lines() -> mpsc::UnboundedReceiver<Option<String>> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        loop {
            let mut line = String::new();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(None);
                    break;
                }
                Ok(_) => {
                    if tx.send(Some(line)).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

enum Line {
    Quit,
    Empty,
    Text(String),
}

fn classify_line(line: &str) -> Line {
    let text = line.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        Line::Empty
    } else if text == "/quit" {
        Line::Quit
    } else {
        Line::Text(text.to_string())
    }
}

enum View<'a> {
    Ignore,
    Delta(&'a str),
    Assistant(&'a str),
    Error(&'a str),
}

fn view_event<'a>(event: &'a AgentEventEnvelope, command_id: &str) -> View<'a> {
    match event.event.as_ref().and_then(|body| body.event.as_ref()) {
        Some(v1::agent_event::Event::Delta(delta)) if delta.command_id == command_id => {
            View::Delta(&delta.text)
        }
        Some(v1::agent_event::Event::Assistant(reply)) if reply.command_id == command_id => {
            View::Assistant(&reply.text)
        }
        Some(v1::agent_event::Event::Error(error)) => View::Error(&error.message),
        Some(v1::agent_event::Event::Tool(_)) => View::Ignore,
        Some(v1::agent_event::Event::Reasoning(_)) => View::Ignore,
        _ => View::Ignore,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Next,
    Exit,
}

#[derive(Clone, Copy)]
enum Target<'a> {
    Root,
    Internal(&'a str),
}

async fn play_turn(
    base_url: &str,
    source: &str,
    text: &str,
    stop: &CancellationToken,
    target: Target<'_>,
) -> Result<Step, ClientError> {
    if stop.is_cancelled() {
        return Ok(Step::Exit);
    }
    let mut live = tokio::select! {
        () = stop.cancelled() => return Ok(Step::Exit),
        live = open_target_stream(base_url, target) => live?,
    };
    let ack = tokio::select! {
        () = stop.cancelled() => return Ok(Step::Exit),
        ack = submit_target(base_url, target, text, source) => ack?,
    };
    if !ack.accepted {
        let reason = if ack.error.is_empty() {
            "rejected"
        } else {
            &ack.error
        };
        eprintln!("error: {}", plain(reason));
        return Ok(Step::Next);
    }
    let mut wrote = false;
    loop {
        let batch = tokio::select! {
            biased;
            () = stop.cancelled() => {
                cancel_turn(base_url, source, target).await;
                if wrote {
                    end_line()?;
                }
                return Ok(Step::Exit);
            }
            batch = live.next_batch() => batch?,
        };
        let Some(events) = batch else {
            if wrote {
                end_line()?;
            }
            return Ok(Step::Next);
        };
        for event in events {
            match view_event(&event, &ack.command_id) {
                View::Ignore => {}
                View::Delta(text) => {
                    write_text(text)?;
                    wrote = true;
                }
                View::Assistant(text) => {
                    if !wrote {
                        write_text(text)?;
                    }
                    if wrote || !text.ends_with('\n') {
                        end_line()?;
                    }
                    return Ok(Step::Next);
                }
                View::Error(message) => {
                    if wrote {
                        end_line()?;
                    }
                    eprintln!("error: {}", plain(message));
                    return Ok(if stop.is_cancelled() {
                        Step::Exit
                    } else {
                        Step::Next
                    });
                }
            }
        }
    }
}

async fn open_target_stream(
    base_url: &str,
    target: Target<'_>,
) -> Result<EventStream, ClientError> {
    match target {
        Target::Root => {
            let info = fetch_server_info(base_url).await?;
            EventStream::open(base_url, info.last_event_seq).await
        }
        Target::Internal(conversation_id) => {
            EventStream::open_conversation(base_url, conversation_id, 0).await
        }
    }
}

async fn submit_target(
    base_url: &str,
    target: Target<'_>,
    text: &str,
    source: &str,
) -> Result<harn_protocol::v1::CommandAck, ClientError> {
    match target {
        Target::Root => submit_ack(base_url, text, source).await,
        Target::Internal(conversation_id) => {
            unattended_submit_conversation_ack(base_url, conversation_id, text, source).await
        }
    }
}

async fn cancel_turn(base_url: &str, source: &str, target: Target<'_>) {
    tokio::select! {
        _ = cancel_target(base_url, source, target) => {}
        () = tokio::time::sleep(Duration::from_secs(1)) => {}
    }
}

async fn cancel_target(base_url: &str, source: &str, target: Target<'_>) {
    match target {
        Target::Root => {
            let _ = post_cancel(base_url, source).await;
        }
        Target::Internal(conversation_id) => {
            let _ = post_conversation_cancel(base_url, conversation_id, source).await;
        }
    }
}

fn prompt() -> Result<(), ClientError> {
    let mut err = io::stderr().lock();
    write!(err, "> ").map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    err.flush()
        .map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    Ok(())
}

fn write_text(text: &str) -> Result<(), ClientError> {
    let mut out = io::stdout().lock();
    write!(out, "{text}").map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    out.flush()
        .map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    Ok(())
}

fn end_line() -> Result<(), ClientError> {
    let mut out = io::stdout().lock();
    writeln!(out).map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    out.flush()
        .map_err(|err| ClientError::Write(crate::fault::safe_error(&err)))?;
    Ok(())
}

fn plain(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Line, View, classify_line, view_event};
    use harn_protocol::{assistant_event, delta_event, envelope, error_event};

    #[test]
    fn quit_and_blank_lines_do_not_submit() {
        assert!(matches!(classify_line("/quit\n"), Line::Quit));
        assert!(matches!(classify_line("\n"), Line::Empty));
        match classify_line("hello\n") {
            Line::Text(text) => assert_eq!(text, "hello"),
            Line::Quit | Line::Empty => panic!("hello was not text"),
        }
    }

    #[test]
    fn only_this_turn_is_printed() {
        let delta = envelope(3, "server", delta_event("Hi", "c1"));
        assert!(matches!(view_event(&delta, "c1"), View::Delta("Hi")));
        assert!(matches!(view_event(&delta, "other"), View::Ignore));

        let reply = envelope(4, "server", assistant_event("Hi", "c1"));
        assert!(matches!(view_event(&reply, "c1"), View::Assistant("Hi")));

        let error = envelope(5, "server", error_event("turn failed"));
        assert!(matches!(
            view_event(&error, "c1"),
            View::Error("turn failed")
        ));
    }
}
