//! The loopback TCP listener: accepts connections, checks each one's token,
//! and serves it as an independent ACP attachment to the same harness.
use super::auth::{self, First};
use crate::{Error, Harness, Result};
use std::{
    collections::VecDeque, future::Future, net::SocketAddr, path::Path, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{oneshot, watch},
    task::{AbortHandle, JoinSet},
};

/// Authenticated attachments served at once; later ones are told so and
/// closed.
const MAX_CONNECTIONS: usize = 32;
/// Connections held at a time without being served: waiting for their
/// token or being refused. Past this, the one held longest is closed (a
/// busy refusal counts from when it is refused), so idle connections cannot
/// keep a client that sends its token at once from getting in, and refused
/// ones cannot use up file descriptors.
const MAX_HELD: usize = 64;
/// Pause after a failed accept. Running out of file descriptors fails every
/// accept until one is freed, so retrying at once would spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// How long a new connection has to send its token.
const HANDSHAKE_WAIT: Duration = Duration::from_secs(3);
/// How long a refused connection's input is read and dropped, so closing
/// it does not reset the connection before the client reads the refusal.
const REFUSAL_DRAIN: Duration = Duration::from_secs(1);
/// The most input read from a refused connection.
const REFUSAL_DRAIN_BYTES: u64 = 64 * 1024;

impl Harness {
    /// Bind a loopback listener. Use port 0 for an OS-selected port.
    ///
    /// Each connection must first send the listener's [token](Listener::token)
    /// as `{"jsonrpc":"2.0","method":"infx/authenticate","params":{"token":"..."}}`
    /// on one line, within 3 seconds; a connection that does not finish
    /// that line in time is closed. A connection whose first line is not
    /// the right token, or is longer than 1 KiB, gets one JSON-RPC error
    /// with a `null` ID before it is closed, and so does an authenticated
    /// connection past the 32 served at once. At most 64 connections at a
    /// time wait for their token or are being refused; past that, the one
    /// held longest is closed (a refusal for being busy counts from when it
    /// is refused). Other local users can reach a loopback port, so the
    /// token is what keeps them from controlling the harness.
    /// [`bridge_stdio`](super::bridge_stdio) sends it.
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
        let acceptor = Acceptor::new(self.clone(), token.clone());
        let closed = self.closed();
        let task =
            tokio::spawn(async move { acceptor.run(|| listener.accept(), stopping, closed).await });
        Ok(Listener {
            address,
            token,
            stop: Some(stop),
            task: Some(task),
        })
    }
}

/// A connection that sent the right token, ready for ACP.
type Authenticated = (BufReader<OwnedReadHalf>, OwnedWriteHalf);

/// What woke the accept loop.
enum Step {
    Accepted(std::io::Result<(TcpStream, SocketAddr)>),
    Authenticated(Authenticated),
    Idle,
}

/// The accept loop's state: the harness to attach to, the token, the
/// served attachments, and the connections not served yet: waiting for
/// their token or being refused.
struct Acceptor {
    harness: Harness,
    token: Arc<str>,
    connections: JoinSet<Result<()>>,
    /// Set once the listener stops, so each attachment cancels its requests
    /// and waits for them before it ends.
    detach: watch::Sender<bool>,
    /// Connections not served yet; an authenticated one comes back to be
    /// served.
    held: JoinSet<Option<Authenticated>>,
    /// Abort handles of the tasks in `held`, held longest first; handles of
    /// finished tasks are pruned on the next [`hold`](Self::hold).
    by_age: VecDeque<AbortHandle>,
}
impl Acceptor {
    fn new(harness: Harness, token: Arc<str>) -> Self {
        Self {
            harness,
            token,
            connections: JoinSet::new(),
            detach: watch::channel(false).0,
            held: JoinSet::new(),
            by_age: VecDeque::new(),
        }
    }

    /// Runs until the listener is stopped or the harness closes, then
    /// detaches every connection and waits for its requests to end.
    async fn run<F>(
        mut self,
        mut accept: impl FnMut() -> F,
        mut stopping: oneshot::Receiver<()>,
        mut closed: watch::Receiver<bool>,
    ) -> Result<()>
    where
        F: Future<Output = std::io::Result<(TcpStream, SocketAddr)>>,
    {
        loop {
            let step = tokio::select! {
                _ = &mut stopping => break,
                _ = closed.wait_for(|done| *done) => break,
                _ = self.connections.join_next(), if !self.connections.is_empty() => Step::Idle,
                done = self.held.join_next(), if !self.held.is_empty() => match done {
                    Some(Ok(Some(authenticated))) => Step::Authenticated(authenticated),
                    _ => Step::Idle,
                },
                accepted = accept() => Step::Accepted(accepted),
            };
            match step {
                Step::Accepted(Ok((socket, _))) => self.greet(socket),
                // A connection that failed before it was accepted leaves the
                // listener fine; try the next one at once.
                Step::Accepted(Err(error)) if passing(&error) => {}
                // Other failures are most often a shortage, such as running
                // out of file descriptors. Keep serving and retry shortly.
                Step::Accepted(Err(_)) => tokio::select! {
                    _ = &mut stopping => break,
                    _ = closed.wait_for(|done| *done) => break,
                    _ = tokio::time::sleep(ACCEPT_RETRY) => {}
                },
                Step::Authenticated(authenticated) => self.attach(authenticated),
                Step::Idle => {}
            }
        }
        self.held.abort_all();
        self.detach.send_replace(true);
        while self.held.join_next().await.is_some() {}
        while self.connections.join_next().await.is_some() {}
        Ok(())
    }

    /// Starts waiting for a new connection's token.
    fn greet(&mut self, socket: TcpStream) {
        // Nagle only adds latency; a socket that refuses the option works.
        let _ = socket.set_nodelay(true);
        self.hold(handshake(socket, self.token.clone()));
    }

    fn attach(&mut self, (read, write): Authenticated) {
        // Count only attachments still served, not ones that ended but
        // were not yet collected.
        while self.connections.try_join_next().is_some() {}
        if self.connections.len() >= MAX_CONNECTIONS {
            self.hold(async move {
                refuse((read, write), auth::BUSY).await;
                None
            });
            return;
        }
        let harness = self.harness.clone();
        let mut detach = self.detach.subscribe();
        self.connections.spawn(async move {
            let stop = async move {
                let _ = detach.wait_for(|stop| *stop).await;
            };
            harness.serve_acp_until(read, write, stop).await
        });
    }

    /// Runs `task` for a connection not served yet, one waiting for its
    /// token or being refused. When [`MAX_HELD`] are already held, first
    /// closes the one held longest.
    fn hold(&mut self, task: impl Future<Output = Option<Authenticated>> + Send + 'static) {
        self.by_age.retain(|handle| !handle.is_finished());
        if self.by_age.len() >= MAX_HELD {
            if let Some(oldest) = self.by_age.pop_front() {
                oldest.abort();
            }
        }
        let handle = self.held.spawn(task);
        self.by_age.push_back(handle);
    }
}

/// Whether a failed accept concerns only the connection being accepted.
fn passing(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionReset, Interrupted};
    matches!(
        error.kind(),
        ConnectionAborted | ConnectionReset | Interrupted
    )
}

/// Reads a connection's first line. Returns the connection when it carries
/// the token; tells a client that sent anything else, then closes it.
async fn handshake(socket: TcpStream, token: Arc<str>) -> Option<Authenticated> {
    let (read, write) = socket.into_split();
    let mut read = BufReader::new(read);
    match tokio::time::timeout(HANDSHAKE_WAIT, auth::read_line(&mut read)).await {
        Ok(Ok(First::Line(line))) if auth::accepts(&line, &token) => Some((read, write)),
        Ok(Ok(First::Line(_) | First::TooLong)) => {
            refuse((read, write), auth::REFUSAL).await;
            None
        }
        _ => None,
    }
}

/// Sends `line`, closes the connection's output, and reads and drops its
/// input briefly, so closing it does not reset the connection before the
/// client reads the line.
async fn refuse((mut read, mut write): Authenticated, line: &[u8]) {
    let _ = write.write_all(line).await;
    let _ = write.shutdown().await;
    let mut rest = (&mut read).take(REFUSAL_DRAIN_BYTES);
    let mut sink = tokio::io::sink();
    let drain = tokio::io::copy(&mut rest, &mut sink);
    let _ = tokio::time::timeout(REFUSAL_DRAIN, drain).await;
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
    /// can read (mode 0600 on Unix). On Windows the file takes the folder's
    /// permissions, so pick a folder that only the current user can read.
    /// A file or link already at `path` is replaced in one rename, so a
    /// reader never sees a partial token and a link is not written
    /// through. Pass the path to
    /// `infx acp --connect --token-file`, or read it with
    /// [`read_token_file`](super::read_token_file).
    pub fn write_token_file(&self, path: impl AsRef<Path>) -> Result<()> {
        auth::write_token_file(path.as_ref(), &self.token)
    }
    /// Removes the token file at `path` if it still holds this listener's
    /// token, so a file another listener has since written stays. Two
    /// listeners that share one path can still race: a token written
    /// between the check and the removal is removed too.
    pub fn remove_token_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        match auth::read_token_file(path) {
            Ok(token) if token == *self.token => Ok(std::fs::remove_file(path)?),
            _ => Ok(()),
        }
    }
    /// Stops accepting and ends every attachment. Their requests have ended
    /// when this returns, unanswered, and a turn a peer started has been
    /// told to cancel. Such a turn may still be draining: a new prompt waits
    /// for it to end (up to 30 seconds) rather than being refused.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Value, json};
    use tokio::{io::AsyncBufReadExt, time::Instant};

    #[tokio::test]
    async fn listener_recovers_after_accept_error() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let root = tempfile::tempdir().unwrap();
            let harness = Harness::builder(root.path()).native_tools(false).build().await.unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let listener = &listener;
            let (stop, stopping) = oneshot::channel();
            let token: Arc<str> = auth::new_token().unwrap().into();
            let acceptor = Acceptor::new(harness.clone(), token.clone());
            let retry_at = std::cell::Cell::new(None);
            let accept = || async {
                if let Some(deadline) = retry_at.get() {
                    assert!(Instant::now() >= deadline, "accept retried without backoff");
                    listener.accept().await
                } else {
                    retry_at.set(Some(Instant::now() + ACCEPT_RETRY));
                    Err(std::io::Error::other("injected accept failure"))
                }
            };
            let client = async {
                let (read, mut write) = TcpStream::connect(address).await.unwrap().into_split();
                let token = json!({"jsonrpc": "2.0", "method": "infx/authenticate", "params": {"token": token.as_ref()}});
                let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}});
                write.write_all(format!("{token}\n{initialize}\n").as_bytes()).await.unwrap();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let response: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(response["id"], 1);
                assert_eq!(response["result"]["protocolVersion"], 1, "{response}");
                stop.send(()).unwrap();
            };
            let (result, ()) = tokio::join!(acceptor.run(accept, stopping, harness.closed()), client);
            result.unwrap();
            harness.shutdown().await.unwrap();
        }).await.expect("ACP listener recovery timed out");
    }
}
