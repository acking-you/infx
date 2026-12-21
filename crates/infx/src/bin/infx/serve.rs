//! `infx acp`: serves ACP on stdio, a loopback listener, or both.

use crate::{options::Options, stop::Stops};
use infx::{Harness, Result, acp};
use std::{net::SocketAddr, path::PathBuf};

/// Serves ACP on stdio, a loopback listener, or both, until a stop or
/// until the native engine stops. A started listener is left in `listener`
/// for the shutdown to stop.
pub async fn serve(
    harness: &Harness,
    options: &Options,
    listener: &mut Option<(acp::Listener, PathBuf)>,
    stops: &mut Stops,
) -> Result<()> {
    if let Some(address) = options.listen {
        let token_file = options.token_file.clone();
        *listener = Some(start_listener(harness, address, token_file).await?);
    }
    // An engine that stops by itself ends the CLI; its exit status is
    // reported by the shutdown that follows.
    let stopped = async {
        tokio::select! {
            _ = stops.next() => {},
            () = harness.wait_closed() => {},
        }
    };
    tokio::pin!(stopped);
    if !options.stdio && listener.is_some() {
        stopped.await;
        return Ok(());
    }
    tokio::select! {
        result = harness.serve_stdio() => match (result, listener.is_some()) {
            // Listener clients keep working after stdio detaches.
            (Err(error), true) => {
                eprintln!("stdio attachment closed: {error}");
                stopped.await;
                Ok(())
            }
            (Ok(()), true) => {
                stopped.await;
                Ok(())
            }
            (result, false) => result,
        },
        () = &mut stopped => Ok(()),
    }
}

/// Binds the listener and hands its token over through a private file,
/// by default one per port in the state directory.
async fn start_listener(
    harness: &Harness,
    address: SocketAddr,
    token_file: Option<PathBuf>,
) -> Result<(acp::Listener, PathBuf)> {
    let listener = harness.listen(address).await?;
    let port = listener.local_addr().port();
    let path = token_file.unwrap_or_else(|| harness.state_dir().join(format!("acp-{port}.token")));
    if let Err(error) = listener.write_token_file(&path) {
        let _ = listener.shutdown().await;
        return Err(error);
    }
    eprintln!("ACP listening on {}", listener.local_addr());
    eprintln!("ACP token file: {}", path.display());
    Ok((listener, path))
}
