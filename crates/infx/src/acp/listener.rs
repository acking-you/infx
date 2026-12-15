//! The loopback TCP listener: accepts connections and serves each one as
//! an independent ACP attachment to the same harness.
use crate::{Error, Harness, Result};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
    task::JoinSet,
};

/// Attachments served at once; later connections are closed at once.
const MAX_CONNECTIONS: usize = 32;
/// Pause after a failed accept. Running out of file descriptors fails every
/// accept until one is freed, so retrying at once would spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

impl Harness {
    /// Bind a trusted loopback listener. Use port 0 for an OS-selected port.
    ///
    /// A failed accept, such as running out of file descriptors, does not
    /// stop the listener: it retries shortly and existing attachments stay.
    pub async fn listen(&self, address: SocketAddr) -> Result<Listener> {
        if !address.ip().is_loopback() {
            return Err(Error::Invalid(
                "ACP listener must bind a loopback address".into(),
            ));
        }
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(accept_loop(self.clone(), listener, stopping, self.closed()));
        Ok(Listener {
            address,
            stop: Some(stop),
            task: Some(task),
        })
    }
}

/// Runs until the listener is stopped or the harness closes, then detaches
/// every connection.
async fn accept_loop(
    harness: Harness,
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
            Ok((socket, _)) => admit(&harness, &mut connections, socket),
            // A failed accept concerns that connection or a passing
            // shortage, never the listening socket, so keep serving.
            Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    Ok(())
}

fn admit(harness: &Harness, connections: &mut JoinSet<Result<()>>, socket: TcpStream) {
    if connections.len() >= MAX_CONNECTIONS {
        return;
    }
    // Nagle only adds latency; a socket that refuses the option still works.
    let _ = socket.set_nodelay(true);
    let harness = harness.clone();
    connections.spawn(async move {
        let (read, write) = socket.into_split();
        harness.serve_acp(read, write).await
    });
}

pub struct Listener {
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}
impl Listener {
    pub fn local_addr(&self) -> SocketAddr {
        self.address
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
