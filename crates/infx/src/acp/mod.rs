//! ACP attachments to an existing harness. Listener framing is the same
//! newline-delimited JSON-RPC used by stdio, carried over loopback TCP.
//! The socket is a trusted local control interface, including tool execution.
mod bridge;
mod listener;

pub use bridge::bridge_stdio;
pub use listener::Listener;

use crate::{
    Error, Harness, Result, RpcError,
    runtime::{MAX_FRAME, MAX_OUTPUT_FRAME},
    tool::{BoxFuture, ClientHandler},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
    task::JoinSet,
};

struct Peer {
    output: mpsc::Sender<Value>,
    replies: Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>,
    next_id: AtomicU64,
}
impl ClientHandler for Peer {
    fn request(&self, method: String, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = oneshot::channel();
            {
                let mut replies = self.replies.lock().unwrap();
                if replies.len() >= 32 {
                    return Err(Error::Busy);
                }
                replies.insert(id, tx);
            }
            let _guard = ReplyGuard { peer: self, id };
            self.output
                .send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .await
                .map_err(|_| Error::Closed)?;
            rx.await.map_err(|_| Error::Closed)?
        })
    }
}
struct ReplyGuard<'a> {
    peer: &'a Peer,
    id: u64,
}
impl Drop for ReplyGuard<'_> {
    fn drop(&mut self) {
        self.peer.replies.lock().unwrap().remove(&self.id);
    }
}

/// Reads a bounded frame without allocating an unbounded `read_line` buffer.
async fn frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Value>> {
    let mut data = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if data.is_empty() {
                Ok(None)
            } else {
                Err(Error::Invalid("truncated ACP frame".into()))
            };
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(available.len(), |index| index + 1);
        if data.len() + count > MAX_FRAME + 1 {
            return Err(Error::Invalid("ACP frame exceeds 8 MiB".into()));
        }
        data.extend_from_slice(&available[..count]);
        reader.consume(count);
        if end.is_some() {
            if data.iter().all(u8::is_ascii_whitespace) {
                data.clear();
                continue;
            }
            return Ok(Some(serde_json::from_slice(&data)?));
        }
    }
}

impl Harness {
    /// Attach a byte stream. Disconnecting cancels that peer's pending prompts,
    /// while saved sessions, provider state, and other attachments remain live.
    pub async fn serve_acp<R, W>(&self, read: R, mut write: W) -> Result<()>
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send,
    {
        let (output, mut outgoing) = mpsc::channel::<Value>(128);
        let peer = Arc::new(Peer {
            output,
            replies: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        });
        let mut events = self.subscribe();
        let mut reader = BufReader::new(read);
        let mut tasks = JoinSet::new();
        let mut closed = self.closed();
        let read_loop = async {
            let mut initialized = false;
            while let Some(mut message) = frame(&mut reader).await? {
                while tasks.try_join_next().is_some() {}
                if message["jsonrpc"] != "2.0" {
                    return Err(Error::Invalid("expected JSON-RPC 2.0".into()));
                }
                let id = message.get("id").cloned();
                if let Some(method) = message["method"].as_str().map(str::to_owned) {
                    if method.starts_with("_infx/") {
                        return Err(Error::Invalid("private control method".into()));
                    }
                    let params = message["params"].take();
                    if let Some(id) = id {
                        if !(id.is_string() || id.is_i64()) {
                            return Err(Error::Invalid("invalid request ID".into()));
                        }
                        if method == "initialize" {
                            let result = if initialized {
                                Err(Error::Invalid("already initialized".into()))
                            } else if params["protocolVersion"] != 1 {
                                Err(Error::Invalid("protocolVersion must be 1".into()))
                            } else {
                                initialized = true;
                                Ok(self.capabilities())
                            };
                            peer.output
                                .send(response(id, result))
                                .await
                                .map_err(|_| Error::Closed)?;
                            continue;
                        }
                        if !initialized {
                            peer.output
                                .send(response(id, Err(Error::Invalid("initialize first".into()))))
                                .await
                                .map_err(|_| Error::Closed)?;
                            continue;
                        }
                        if tasks.len() >= 64 {
                            peer.output
                                .send(response(id, Err(Error::Busy)))
                                .await
                                .map_err(|_| Error::Closed)?;
                            continue;
                        }
                        let harness = self.clone();
                        let peer = peer.clone();
                        let (queued, frame_queued) = tokio::sync::oneshot::channel();
                        tasks.spawn(async move {
                            let result = harness
                                .request_from(&method, params, Some(peer.clone()), Some(queued))
                                .await;
                            let _ = peer.output.send(response(id, result)).await;
                        });
                        // Keep the peer's later messages, such as a cancel,
                        // behind this request's frame, as the peer sent them.
                        let _ = frame_queued.await;
                    } else if initialized {
                        self.notify(&method, params)?;
                    }
                } else if let Some(id) = id.and_then(|value| value.as_u64()) {
                    let tx = peer.replies.lock().unwrap().remove(&id);
                    if let Some(tx) = tx {
                        let result = if message.get("error").is_some() {
                            Err(Error::Rpc(serde_json::from_value::<RpcError>(
                                message["error"].take(),
                            )?))
                        } else {
                            Ok(message["result"].take())
                        };
                        let _ = tx.send(result);
                    }
                } else {
                    return Err(Error::Invalid("invalid ACP message".into()));
                }
            }
            Ok(())
        };
        let write_loop = async {
            loop {
                let message = tokio::select! {
                    response = outgoing.recv() => response.ok_or(Error::Closed)?,
                    event = events.recv() => {
                        let event = event?;
                        json!({"jsonrpc":"2.0","method":event.method,"params":event.params})
                    }
                };
                let mut bytes = serde_json::to_vec(&message)?;
                if bytes.len() > MAX_OUTPUT_FRAME {
                    return Err(Error::Invalid("ACP output exceeds 64 MiB".into()));
                }
                bytes.push(b'\n');
                write.write_all(&bytes).await?;
                write.flush().await?;
            }
        };
        let result = tokio::select! {
            result = read_loop => result,
            result = write_loop => result,
            _ = closed.wait_for(|done| *done) => Ok(()),
        };
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        peer.replies.lock().unwrap().clear();
        result
    }

    pub async fn serve_stdio(&self) -> Result<()> {
        self.serve_acp(tokio::io::stdin(), tokio::io::stdout())
            .await
    }
}

fn response(id: Value, result: Result<Value>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error.rpc()}),
    }
}
