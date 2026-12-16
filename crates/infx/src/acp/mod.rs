//! ACP attachments to an existing harness. Listener framing is the same
//! newline-delimited JSON-RPC used by stdio, carried over loopback TCP,
//! after a first line that carries the listener's token. The socket is a
//! local control interface that grants the whole harness, tool execution
//! included, to whoever holds the token.
mod auth;
mod bridge;
mod frames;
mod listener;
mod peer;

pub use bridge::bridge_stdio;
pub use listener::Listener;

/// Reads a listener token from a file, such as one written by
/// [`Listener::write_token_file`]. Surrounding whitespace is ignored.
pub fn read_token_file(path: impl AsRef<std::path::Path>) -> Result<String> {
    auth::read_token_file(path.as_ref())
}

use crate::{Error, Harness, Result};
use frames::{read_frame, write_frames};
use peer::Peer;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};

/// Frames queued for one attachment's writer.
const OUTPUT_QUEUE: usize = 128;
/// Requests from one attachment that run at once.
const MAX_REQUESTS: usize = 64;
/// How long a peer's `session/cancel` waits for room in a busy engine.
const CANCEL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const CANCEL_RETRY: std::time::Duration = std::time::Duration::from_millis(10);

/// What ended an attachment's first phase.
enum Ended {
    /// The peer's input ended, cleanly or not.
    Input(Result<()>),
    /// The writer failed or the harness closed.
    Output(Result<()>),
}

impl Harness {
    /// Attach a byte stream.
    ///
    /// When the peer ends its input, INFX still answers the requests it
    /// already sent and writes their replies before returning; requests that
    /// wait for the peer's own reply, such as permission prompts, fail. A
    /// failed read or write disconnects the peer and cancels its pending
    /// prompts, while saved sessions, provider state, and other attachments
    /// remain live.
    ///
    /// A TCP client that exits closes its side cleanly, which reads as the
    /// end of its input: its requests keep running, with no time limit,
    /// until they finish or a write to the gone client fails.
    ///
    /// A peer that reads so slowly that it misses events (the harness keeps
    /// the latest 512) is disconnected with [`Error::Lagged`], since its view
    /// of the turn would have a gap.
    pub async fn serve_acp<R, W>(&self, read: R, write: W) -> Result<()>
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send,
    {
        self.serve_acp_until(read, write, std::future::pending())
            .await
    }

    /// Serves an attachment as [`serve_acp`](Self::serve_acp) does until
    /// `stop` resolves, then cancels its requests and waits for their
    /// answers. A turn one of them started is cancelled but may still be
    /// draining when this returns.
    pub(crate) async fn serve_acp_until<R, W>(
        &self,
        read: R,
        write: W,
        stop: impl Future<Output = ()>,
    ) -> Result<()>
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send,
    {
        tokio::pin!(stop);
        let (output, outgoing) = mpsc::channel::<Value>(OUTPUT_QUEUE);
        let peer = Arc::new(Peer::new(output));
        let (finish, finishing) = watch::channel(false);
        let writer = write_frames(write, outgoing, self.subscribe(), finishing);
        tokio::pin!(writer);
        let mut tasks = JoinSet::new();
        let mut closed = self.closed();
        let ended = tokio::select! {
            result = self.read_frames(read, &peer, &mut tasks) => Ended::Input(result),
            result = &mut writer => Ended::Output(result),
            _ = closed.wait_for(|done| *done) => Ended::Output(Ok(())),
            () = &mut stop => Ended::Output(Ok(())),
        };
        let result = match ended {
            Ended::Input(Ok(())) => {
                peer.close();
                tokio::select! {
                    result = &mut writer => result,
                    () = settle(&mut tasks, &finish) => unreachable!("settle never returns"),
                    _ = closed.wait_for(|done| *done) => Ok(()),
                    () = &mut stop => Ok(()),
                }
            }
            Ended::Input(result) | Ended::Output(result) => result,
        };
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        peer.close();
        match result {
            // The writer can see the harness close before the closed signal
            // does; either way the attachment ended cleanly.
            Err(Error::Closed) if *self.closed().borrow() => Ok(()),
            result => result,
        }
    }

    pub async fn serve_stdio(&self) -> Result<()> {
        self.serve_acp(tokio::io::stdin(), tokio::io::stdout())
            .await
    }

    /// Reads the peer's frames until its input ends. Requests run as tasks
    /// in `tasks`; replies to the engine's requests go back to their caller.
    async fn read_frames(
        &self,
        read: impl AsyncRead + Unpin + Send,
        peer: &Arc<Peer>,
        tasks: &mut JoinSet<()>,
    ) -> Result<()> {
        let mut reader = BufReader::new(read);
        let mut initialized = false;
        while let Some(mut message) = read_frame(&mut reader).await? {
            while tasks.try_join_next().is_some() {}
            if message["jsonrpc"] != "2.0" {
                return Err(Error::Invalid("expected JSON-RPC 2.0".into()));
            }
            let id = message.get("id").cloned();
            let Some(method) = message["method"].as_str().map(str::to_owned) else {
                peer.resolve(id, &mut message)?;
                continue;
            };
            if method.starts_with("_infx/") {
                return Err(Error::Invalid("private control method".into()));
            }
            if method == auth::METHOD {
                // A token line after the handshake, or on stdio, which has
                // none, stays here: fx never sees the token.
                if let Some(id) = id {
                    let refused = Err(Error::Invalid(
                        "authentication is handled by the transport".into(),
                    ));
                    peer.send(response(id, refused)).await?;
                }
                continue;
            }
            let params = message["params"].take();
            match id {
                Some(id) => {
                    let call = Call { id, method, params };
                    self.answer(peer, tasks, &mut initialized, call).await?;
                }
                None if initialized => self.forward(&method, params).await?,
                None => {}
            }
        }
        Ok(())
    }

    /// Answers `initialize` and refusals at once; runs anything else as a
    /// task that replies when it is done.
    async fn answer(
        &self,
        peer: &Arc<Peer>,
        tasks: &mut JoinSet<()>,
        initialized: &mut bool,
        call: Call,
    ) -> Result<()> {
        let Call { id, method, params } = call;
        if !(id.is_string() || id.is_i64()) {
            return Err(Error::Invalid("invalid request ID".into()));
        }
        let immediate = if method == "initialize" {
            Some(self.accept_initialize(initialized, &params))
        } else if !*initialized {
            Some(Err(Error::Invalid("initialize first".into())))
        } else if tasks.len() >= MAX_REQUESTS {
            Some(Err(Error::Busy))
        } else {
            None
        };
        if let Some(result) = immediate {
            return peer.send(response(id, result)).await;
        }
        let harness = self.clone();
        let handler = peer.clone();
        let (queued, frame_queued) = oneshot::channel();
        tasks.spawn(async move {
            let result = harness
                .request_from(&method, params, Some(handler.clone()), Some(queued))
                .await;
            let _ = handler.send(response(id, result)).await;
        });
        // Keep the peer's later messages, such as a cancel, behind this
        // request's frame, as the peer sent them. A prompt sent while a
        // dropped turn is still ending in fx waits here for it, at most 30
        // seconds, so a cancel cannot end the old turn in its place.
        let _ = frame_queued.await;
        Ok(())
    }

    /// Passes a peer's notification to fx. A notification has no reply to
    /// carry a refusal, so a busy engine drops it rather than the peer. A
    /// `session/cancel` instead waits up to `CANCEL_WAIT` for room, then
    /// ends the attachment as busy: that cancels the peer's turns, and the
    /// peer learns its cancel was not taken.
    async fn forward(&self, method: &str, params: Value) -> Result<()> {
        let cancel = method == "session/cancel";
        let deadline = tokio::time::Instant::now() + CANCEL_WAIT;
        loop {
            match self.notify(method, params.clone()) {
                Err(Error::Busy) if !cancel => return Ok(()),
                Err(Error::Busy) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(CANCEL_RETRY).await;
                }
                result => return result,
            }
        }
    }

    fn accept_initialize(&self, initialized: &mut bool, params: &Value) -> Result<Value> {
        if *initialized {
            Err(Error::Invalid("already initialized".into()))
        } else if params["protocolVersion"] != 1 {
            Err(Error::Invalid("protocolVersion must be 1".into()))
        } else {
            *initialized = true;
            Ok(self.capabilities())
        }
    }
}

/// A request from the peer.
struct Call {
    id: Value,
    method: String,
    params: Value,
}

/// Waits for the peer's requests to finish, then tells the writer to stop
/// once their replies are written. Never returns, so the writer decides
/// when the attachment ends.
async fn settle(tasks: &mut JoinSet<()>, finish: &watch::Sender<bool>) {
    while tasks.join_next().await.is_some() {}
    finish.send_replace(true);
    std::future::pending::<()>().await
}

fn response(id: Value, result: Result<Value>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error.rpc()}),
    }
}
