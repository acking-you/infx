//! The loopback TCP listener: accepts connections, checks each one's token,
//! and serves it as an independent ACP attachment to the same harness.
use super::auth;
use crate::{Error, Harness, Result};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::BufReader,
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
    task::JoinSet,
};

/// Attachments served at once; later connections are closed at once.
const MAX_CONNECTIONS: usize = 32;
/// Pause after a failed accept. Running out of file descriptors fails every
/// accept until one is freed, so retrying at once would spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// How long a new connection has to send its token.
const HANDSHAKE_WAIT: Duration = Duration::from_secs(10);

impl Harness {
    /// Bind a loopback listener. Use port 0 for an OS-selected port.
    ///
    /// Each connection must first send the listener's [token](Listener::token)
    /// as `{"jsonrpc":"2.0","method":"infx/authenticate","params":{"token":"..."}}`
    /// on one line, within 10 seconds; otherwise it is closed. Other local
    /// users can reach a loopback port, so the token is what keeps them from
    /// controlling the harness. [`bridge_stdio`](super::bridge_stdio) sends it.
    ///
    /// A failed accept, such as running out of file descriptors, does not
    /// stop the listener: it retries shortly and existing attachments stay.
    pub async fn listen(&self, address: SocketAddr) -> Result<Listener> {
        if !address.ip().is_loopback() {
            return Err(Error::Invalid(
                "ACP listener must bind a loopback address".into(),
            ));
        }
        let token: Arc<str> = auth::new_token()?.into();
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let (stop, stopping) = oneshot::channel();
        let attach = Attach {
            harness: self.clone(),
            token: token.clone(),
        };
        let task = tokio::spawn(accept_loop(attach, listener, stopping, self.closed()));
        Ok(Listener {
            address,
            token,
            stop: Some(stop),
            task: Some(task),
        })
    }
}

/// Runs until the listener is stopped or the harness closes, then detaches
/// every connection.
async fn accept_loop(
    attach: Attach,
    listener: TcpListener,
    mut stopping: oneshot::Receiver<()>,
    mut closed: watch::Receiver<bool>,
) -> Result<()> {
    let mut connections = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            _ = &mut stopping => break,
            _ = closed.wait_for(|done| *done) => break,
            _ = connections.join_next(), if !connections.is_empty() => continue,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((socket, _)) => admit(&attach, &mut connections, socket),
            // A failed accept concerns that connection or a passing
            // shortage, never the listening socket, so keep serving.
            Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    Ok(())
}

/// What every connection needs: the harness to attach to and the token
/// that proves it may.
#[derive(Clone)]
struct Attach {
    harness: Harness,
    token: Arc<str>,
}

fn admit(attach: &Attach, connections: &mut JoinSet<Result<()>>, socket: TcpStream) {
    if connections.len() >= MAX_CONNECTIONS {
        return;
    }
    // Nagle only adds latency; a socket that refuses the option still works.
    let _ = socket.set_nodelay(true);
    connections.spawn(serve(attach.clone(), socket));
}

/// Serves one connection once its first line carries the token.
async fn serve(attach: Attach, socket: TcpStream) -> Result<()> {
    let (read, write) = socket.into_split();
    let mut read = BufReader::new(read);
    let first = tokio::time::timeout(HANDSHAKE_WAIT, auth::read_line(&mut read)).await;
    match first {
        Ok(Ok(Some(line))) if auth::accepts(&line, &attach.token) => {
            attach.harness.serve_acp(read, write).await
        }
        _ => Err(Error::Invalid("ACP client did not authenticate".into())),
    }
}

pub struct Listener {
    address: SocketAddr,
    token: Arc<str>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}
impl Listener {
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }
    /// The secret a client sends first. It is new for every listener.
    pub fn token(&self) -> &str {
        &self.token
    }
    /// Writes the token to a new file at `path` that only the current user
    /// can read (mode 0600 on Unix; on Windows the file takes the folder's
    /// permissions). A file already at `path` is replaced. Pass the path to
    /// `infx acp --connect --token-file`, or read it with
    /// [`read_token_file`](super::read_token_file).
    pub fn write_token_file(&self, path: impl AsRef<Path>) -> Result<()> {
        auth::write_token_file(path.as_ref(), &self.token)
    }
    pub async fn shutdown(mut self) -> Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task
            .take()
            .unwrap()
            .await
            .map_err(|error| Error::Invalid(error.to_string()))?
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}
