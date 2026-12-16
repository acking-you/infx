mod notebook;

use infx::{Error, Event, Harness, Result, Session, acp::Listener};
use notebook::Notebook;
use std::{
    io::{self, Write},
    path::PathBuf,
};

fn required(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid(format!("Set {name}; see README.md")))
}

fn display(session: &Session, event: Event) -> Result<()> {
    if event.params["sessionId"] == session.id()
        && event.params["update"]["sessionUpdate"] == "agent_message_chunk"
    {
        if let Some(text) = event.params["update"]["content"]["text"].as_str() {
            print!("{text}");
            io::stdout().flush()?;
        }
    }
    Ok(())
}

async fn ask(session: &Session, question: String) -> Result<()> {
    let mut events = session.harness().subscribe();
    let turn = session.prompt(question);
    tokio::pin!(turn);
    loop {
        tokio::select! {
            result = &mut turn => {
                let turn = result?;
                while let Some(event) = events.try_recv()? {
                    display(session, event)?;
                }
                println!();
                eprintln!("Stop reason: {}", turn.stop_reason);
                return Ok(());
            }
            event = events.recv() => display(session, event?)?,
        }
    }
}

/// Opens the ACP listener that `INFX_LISTEN` names, if it is set, and writes
/// its token to `acp-<PORT>.token` in the state directory.
async fn listen(harness: &Harness) -> Result<Option<(Listener, PathBuf)>> {
    let Ok(address) = std::env::var("INFX_LISTEN") else {
        return Ok(None);
    };
    let address = address
        .parse()
        .map_err(|_| Error::Invalid("Invalid INFX_LISTEN address".into()))?;
    let listener = harness.listen(address).await?;
    // Listener clients send this token first. Hand it over privately.
    let port = listener.local_addr().port();
    let token_file = harness.state_dir().join(format!("acp-{port}.token"));
    if let Err(error) = listener.write_token_file(&token_file) {
        let _ = listener.shutdown().await;
        return Err(error);
    }
    eprintln!("ACP listening on {}", listener.local_addr());
    eprintln!("ACP token file: {}", token_file.display());
    Ok(Some((listener, token_file)))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !(2..=3).contains(&args.len()) {
        return Err(Error::Invalid(
            "Usage: infx-notebook <notes-directory> <question> [session-id]".into(),
        ));
    }
    let directory = PathBuf::from(&args[0]).canonicalize()?;
    let notebook = Notebook::load(&directory)?;
    let profile = std::env::var_os("INFX_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| directory.join(".infx-state"));
    let harness = Harness::builder(&directory)
        .state_dir(profile)
        .model(required("INFX_MODEL")?)
        .base_url(required("INFX_BASE_URL")?)
        .api_key(required("INFX_API_KEY")?)
        .instructions(notebook.instructions())
        .native_tools(false)
        .tool(notebook)
        .build()
        .await?;
    let result = async {
        let session = match args.get(2) {
            Some(id) => harness.load_session(id).await?,
            None => harness.session().await?,
        };
        eprintln!("Session: {}", session.id());
        eprintln!("Native revision: {}", harness.native_revision());
        let listener = listen(&harness).await?;
        let result = ask(&session, args[1].clone()).await;
        let detach = match listener {
            Some((listener, token_file)) => {
                let removed = listener.remove_token_file(&token_file);
                let detach = listener.shutdown().await;
                detach.and(removed)
            }
            None => Ok(()),
        };
        result.and(detach)
    }
    .await;
    let shutdown = harness.shutdown().await;
    result.and(shutdown)
}
