//! Attach stdio and a loopback listener to one SDK-owned runtime.
mod common;

use infx::{Error, Result};

#[tokio::main]
async fn main() {
    let code = match run().await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("acp: {error}");
            1
        }
    };
    // Exit here: a blocked stdin read would otherwise keep the runtime, and
    // the process, alive after Ctrl-C has shut everything down.
    use std::io::Write;
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

async fn run() -> Result<()> {
    let address = std::env::var("INFX_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:7788".into())
        .parse()
        .map_err(|_| Error::Invalid("INFX_LISTEN must be an IP address and port".into()))?;
    let harness = common::builder()?.build().await?;
    let result = async {
        let session = harness.session().await?;
        // Listen for Ctrl-C before the token file exists, so a failure here
        // cannot leave the file behind.
        let interrupted = common::interrupt()?;
        tokio::pin!(interrupted);
        let listener = harness.listen(address).await?;
        // Listener clients send this token first. Hand it over privately.
        let port = listener.local_addr().port();
        let token_file = harness.state_dir().join(format!("acp-{port}.token"));
        if let Err(error) = listener.write_token_file(&token_file) {
            let _ = listener.shutdown().await;
            return Err(error);
        }
        // stdout is reserved for ACP. Log SDK observations to stderr.
        eprintln!("ACP listening on {}", listener.local_addr());
        eprintln!("ACP token file: {}", token_file.display());
        eprintln!("SDK session: {}", session.id());
        let stdio = harness.serve_stdio();
        tokio::pin!(stdio);
        let mut stdio_open = true;
        let result = loop {
            tokio::select! {
                result = &mut interrupted => break result,
                result = &mut stdio, if stdio_open => {
                    // Stdio ending, by EOF or an error, detaches it while
                    // listener clients keep working.
                    match result {
                        // The engine itself is gone: nothing is left to serve.
                        Err(Error::Closed) => break Err(Error::Closed),
                        Err(error) => eprintln!("stdio ACP client ended: {error}"),
                        Ok(()) => {}
                    }
                    stdio_open = false;
                }
            }
        };
        let removed = listener.remove_token_file(&token_file);
        let detach = listener.shutdown().await;
        result.and(detach).and(removed)
    }
    .await;
    let shutdown = harness.shutdown().await;
    result.and(shutdown)
}
