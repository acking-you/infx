//! Stream assistant text, drain the final events, and cancel with Ctrl-C.
mod common;

use infx::{Event, MessageText, Result};
use std::io::{self, Write};

/// Prints one update: answer text to stdout, tool progress to stderr.
fn display(text: &mut MessageText, session_id: &str, event: &Event) -> Result<()> {
    // A turn can hold several messages, such as the text before a tool call
    // and the text after it; `MessageText` sets them one blank line apart.
    if let Some(part) = text.push(event) {
        print!("{part}");
        io::stdout().flush()?;
    } else if event.params["sessionId"] == session_id {
        let update = &event.params["update"];
        if let Some("tool_call" | "tool_call_update") = update["sessionUpdate"].as_str() {
            eprintln!("Tool: {}", update["title"]);
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let harness = common::builder()?.build().await?;
    let result = async {
        let session = harness.session().await?;
        // Subscribe first so that even the first chunk is observable.
        let mut events = harness.subscribe();
        // One joiner for each turn: a turn's first message needs no separator.
        let mut text = MessageText::new(session.id());
        let turn = session.prompt(common::prompt("Explain embedded agent harnesses."));
        tokio::pin!(turn);
        let interrupted = common::interrupt()?;
        tokio::pin!(interrupted);
        let mut cancelled = false;
        loop {
            tokio::select! {
                result = &mut turn => {
                    let turn = result?;
                    // A ready reply can race with already queued text events.
                    while let Some(event) = events.try_recv()? {
                        display(&mut text, session.id(), &event)?;
                    }
                    println!();
                    eprintln!("Stop reason: {}", turn.stop_reason);
                    break;
                }
                event = events.recv() => display(&mut text, session.id(), &event?)?,
                result = &mut interrupted, if !cancelled => {
                    result?;
                    session.cancel()?;
                    eprintln!("Cancelling turn...");
                    cancelled = true;
                    // Keep receiving until the native turn acknowledges cancellation.
                }
            }
        }
        Ok(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    result.and(shutdown)
}
