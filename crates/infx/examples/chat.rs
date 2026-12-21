//! Chat with the native agent turn by turn: streamed answers, tool progress,
//! approvals on the terminal, and Ctrl-C to cancel a turn.
mod common;

use infx::{
    Error, Event, Harness, MessageText, Provider, Result, Session, Value, json,
    tool::{BoxFuture, ClientHandler},
};
use std::{
    io::{self, Write},
    sync::Arc,
};
use tokio::sync::{Mutex, mpsc};

const HELP: &str = "/model [ID]  show or select the model\n/mode [ID]   show or select the permission mode\n/status      show the provider and token usage\n/quit        leave (also end of input, or Ctrl-C at the prompt)\nAnything else is sent to the agent; Ctrl-C cancels a running turn.";

/// Terminal lines, shared by the prompt loop and the approval handler. Only
/// one of them waits at a time: approvals are asked while a turn runs.
type Lines = Arc<Mutex<mpsc::Receiver<String>>>;

fn terminal_lines() -> Lines {
    let (sender, receiver) = mpsc::channel(16);
    // A plain thread: a blocked terminal read must not keep the runtime, and
    // the process, alive after the chat has ended.
    std::thread::spawn(move || {
        for line in io::stdin().lines() {
            let Ok(line) = line else { break };
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    Arc::new(Mutex::new(receiver))
}

/// What a terminal line asks for.
#[derive(Debug, PartialEq)]
enum Input<'a> {
    Empty,
    Quit,
    Help,
    Status,
    /// Show a session option, or select the given value for it.
    Option(&'a str, Option<&'a str>),
    Prompt(&'a str),
}

/// Other slash commands, such as `/compact`, are fx's own and go to the agent.
fn parse(line: &str) -> Input<'_> {
    let line = line.trim();
    let (command, argument) = match line.split_once(char::is_whitespace) {
        Some((command, rest)) => (command, Some(rest.trim())),
        None => (line, None),
    };
    match command {
        "" => Input::Empty,
        "/quit" | "/exit" => Input::Quit,
        "/help" => Input::Help,
        "/status" => Input::Status,
        "/model" | "/mode" => Input::Option(&command[1..], argument),
        _ => Input::Prompt(line),
    }
}

/// The option a terminal answer selects: its number in the list, from one.
fn chosen<'a>(options: &'a [Value], answer: &str) -> Option<&'a str> {
    let index = answer.trim().parse::<usize>().ok()?.checked_sub(1)?;
    options.get(index)?["optionId"].as_str()
}

/// Asks on the terminal before the agent acts. Nothing is allowed unless the
/// person at the terminal picks an allow option.
struct Approvals(Lines);

impl ClientHandler for Approvals {
    fn request(&self, method: String, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            if method != "session/request_permission" {
                return Err(Error::Invalid(format!("No host handler for {method}")));
            }
            let options = params["options"].as_array().cloned().unwrap_or_default();
            let title = params["toolCall"]["title"]
                .as_str()
                .unwrap_or("a tool call");
            eprintln!("\nPermission needed: {title}");
            for (number, option) in options.iter().enumerate() {
                eprintln!(
                    "  {}. {}",
                    number + 1,
                    option["name"].as_str().unwrap_or("?")
                );
            }
            eprint!("Choose a number (anything else declines): ");
            // A cancelled turn drops this future, and the wait with it.
            let answer = self.0.lock().await.recv().await.unwrap_or_default();
            Ok(match chosen(&options, &answer) {
                Some(id) => json!({"outcome":{"outcome":"selected","optionId":id}}),
                None => json!({"outcome":{"outcome":"cancelled"}}),
            })
        })
    }
}

/// Prints one update of this session: answer text to stdout, progress to stderr.
fn display(text: &mut MessageText, session_id: &str, event: Result<Event>) -> Result<()> {
    let event = match event {
        Ok(event) => event,
        // A slow terminal loses events, not the turn: mark the gap and go on.
        Err(Error::Lagged(missed)) => {
            eprintln!("[{missed} events missed]");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    // A turn's messages, such as the text before a tool call and the text
    // after it, come one blank line apart.
    if let Some(part) = text.push(&event) {
        print!("{part}");
        return Ok(io::stdout().flush()?);
    }
    if event.params["sessionId"] != session_id {
        return Ok(());
    }
    let update = &event.params["update"];
    match update["sessionUpdate"].as_str() {
        Some("tool_call") => eprintln!("[tool] {}", update["title"].as_str().unwrap_or("?")),
        Some("tool_call_update") if update["status"] == "failed" => {
            eprintln!("[tool failed] {}", update["title"].as_str().unwrap_or("?"));
        }
        _ => {}
    }
    Ok(())
}

/// Runs one turn to its end and streams it. Ctrl-C cancels the turn, not the chat.
async fn turn(session: &Session, text: &str) -> Result<()> {
    // Subscribe first so that even the first chunk is observable.
    let mut events = session.harness().subscribe();
    // One joiner for each turn: a turn's first message needs no separator.
    let mut answer = MessageText::new(session.id());
    let turn = session.prompt(text);
    tokio::pin!(turn);
    let interrupted = common::interrupt()?;
    tokio::pin!(interrupted);
    let mut cancelled = false;
    loop {
        tokio::select! {
            result = &mut turn => {
                let turn = result?;
                // A ready reply can race with already queued text events.
                while let Some(event) = events.try_recv().transpose() {
                    display(&mut answer, session.id(), event)?;
                }
                println!();
                if turn.stop_reason != "end_turn" {
                    eprintln!("Stop reason: {}", turn.stop_reason);
                }
                return Ok(());
            }
            event = events.recv() => display(&mut answer, session.id(), event)?,
            result = &mut interrupted, if !cancelled => {
                result?;
                session.cancel()?;
                eprintln!("\nCancelling turn...");
                cancelled = true;
                // Keep receiving until the native turn acknowledges cancellation.
            }
        }
    }
}

/// Prints a session option's current value and the values it accepts.
fn describe(options: &Value, key: &str) {
    let all = options["configOptions"].as_array();
    let Some(option) = all.and_then(|all| all.iter().find(|option| option["id"] == key)) else {
        eprintln!("This session has no {key} option");
        return;
    };
    let choices: Vec<_> = option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|choice| choice["value"].as_str())
        .collect();
    let current = option["currentValue"].as_str().unwrap_or("?");
    eprintln!("{key}: {current} (available: {})", choices.join(", "));
}

async fn status(harness: &Harness) -> Result<()> {
    let provider = harness.provider_status().await?;
    let usage = harness.provider_usage().await?;
    eprintln!(
        "Provider {} with model {}, signed in: {}",
        provider["provider"], provider["model"], provider["authenticated"]
    );
    let usage = &usage["snapshot"];
    eprintln!(
        "{} requests, {} input and {} output tokens",
        usage["requestCount"], usage["inputTokens"], usage["outputTokens"]
    );
    Ok(())
}

/// The next terminal line, or `None` at the end of input or on Ctrl-C.
async fn next_line(lines: &Lines) -> Result<Option<String>> {
    let interrupted = common::interrupt()?;
    eprint!("\n> ");
    let mut lines = lines.lock().await;
    tokio::select! {
        line = lines.recv() => Ok(line),
        result = interrupted => result.map(|()| None),
    }
}

/// Activates a subscription whose login is saved in this profile.
async fn activate(harness: &Harness, provider: Provider, name: &str) -> Result<()> {
    match harness.switch_provider(provider).await {
        Ok(_) => Ok(()),
        Err(Error::Rpc(error)) => Err(Error::Invalid(format!(
            "{} Sign in first with the same INFX_STATE_DIR: cargo run -p infx --example oauth -- {name}",
            error.message
        ))),
        Err(error) => Err(error),
    }
}

/// Reads lines until the chat ends. A failed turn is reported and the chat
/// goes on; a stopped engine ends it.
async fn chat(harness: &Harness, lines: &Lines, model: Option<String>) -> Result<()> {
    let session = harness.session().await?;
    // `ask` sends every change to `Approvals`; fx's default reviews them itself.
    let mode = std::env::var("INFX_MODE").unwrap_or_else(|_| "ask".into());
    let mut options = session.set_option("mode", mode).await?;
    if let Some(model) = model {
        options = session.set_option("model", model).await?;
    }
    eprintln!("Session: {}", session.id());
    describe(&options, "model");
    eprintln!("Type a message, or /help.");
    while let Some(line) = next_line(lines).await? {
        match parse(&line) {
            Input::Empty => {}
            Input::Quit => break,
            Input::Help => eprintln!("{HELP}"),
            Input::Status => status(harness).await?,
            Input::Option(key, None) => describe(&options, key),
            Input::Option(key, Some(value)) => match session.set_option(key, value).await {
                Ok(changed) => {
                    options = changed;
                    describe(&options, key);
                }
                Err(error) => eprintln!("{key} not changed: {error}"),
            },
            Input::Prompt(text) => match turn(&session, text).await {
                Ok(()) => {}
                Err(Error::Closed) => return Err(Error::Closed),
                Err(error) => eprintln!("Turn failed: {error}"),
            },
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let name = std::env::args().nth(1).unwrap_or_else(|| "gateway".into());
    let provider = match name.as_str() {
        "gateway" => Provider::Gateway,
        "codex" => Provider::Codex,
        "grok" => Provider::Grok,
        _ => return Err(Error::Invalid("Usage: chat [gateway|codex|grok]".into())),
    };
    let builder = match provider {
        Provider::Gateway => common::builder()?,
        // A subscription needs only the profile its login was saved in.
        _ => Harness::builder(std::env::current_dir()?)
            .state_dir(common::required("INFX_STATE_DIR")?),
    };
    let lines = terminal_lines();
    // Unlike the other examples, this agent has fx's file and shell tools.
    let harness = builder
        .native_tools(true)
        .client_handler(Approvals(lines.clone()))
        .build()
        .await?;
    let result = async {
        let mut model = None;
        if provider != Provider::Gateway {
            activate(&harness, provider, &name).await?;
            // Optional here: the subscription has a default model.
            model = std::env::var("INFX_MODEL").ok();
        }
        chat(&harness, &lines, model).await
    }
    .await;
    let shutdown = harness.shutdown().await;
    result.and(shutdown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_commands_options_or_prompts() {
        assert_eq!(parse("  "), Input::Empty);
        assert_eq!(parse("/quit"), Input::Quit);
        assert_eq!(parse(" /exit "), Input::Quit);
        assert_eq!(parse("/model"), Input::Option("model", None));
        assert_eq!(
            parse("/model  grok-4 "),
            Input::Option("model", Some("grok-4"))
        );
        assert_eq!(parse("/mode ask"), Input::Option("mode", Some("ask")));
        // fx's own commands and ordinary text reach the agent whole.
        assert_eq!(parse("/compact"), Input::Prompt("/compact"));
        assert_eq!(parse(" list the files "), Input::Prompt("list the files"));
    }

    #[test]
    fn only_a_listed_number_selects_an_option() {
        let options = [
            json!({"optionId":"allow_once","name":"Allow"}),
            json!({"optionId":"reject_once","name":"Reject"}),
        ];
        assert_eq!(chosen(&options, "1\n"), Some("allow_once"));
        assert_eq!(chosen(&options, " 2 "), Some("reject_once"));
        for declined in ["", "0", "3", "y", "allow_once", "-1"] {
            assert_eq!(chosen(&options, declined), None, "{declined:?}");
        }
    }
}
