//! One attachment's side of a conversation that the engine starts: requests
//! such as permission prompts go out to the peer and wait for its reply.
use crate::{
    Error, Result, RpcError,
    tool::{BoxFuture, ClientHandler},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{mpsc, oneshot};

/// Requests to one peer that wait for its reply at once.
const MAX_REPLIES: usize = 32;
type Replies = HashMap<u64, oneshot::Sender<Result<Value>>>;

pub(super) struct Peer {
    output: mpsc::Sender<Value>,
    /// `None` once the peer's input has ended, so no reply can arrive.
    replies: Mutex<Option<Replies>>,
    next_id: AtomicU64,
}
impl Peer {
    pub(super) fn new(output: mpsc::Sender<Value>) -> Self {
        Self {
            output,
            replies: Mutex::new(Some(HashMap::new())),
            next_id: AtomicU64::new(1),
        }
    }

    /// Queues a frame for this peer's writer.
    pub(super) async fn send(&self, message: Value) -> Result<()> {
        self.output.send(message).await.map_err(|_| Error::Closed)
    }

    /// Hands a reply from the peer to the request waiting for it. A reply
    /// nobody waits for, such as one with a null ID that a peer sends for a
    /// frame it could not read, is dropped.
    pub(super) fn resolve(&self, id: Option<Value>, message: &mut Value) {
        let Some(id) = id.and_then(|value| value.as_u64()) else {
            return;
        };
        let waiting = self
            .replies
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|replies| replies.remove(&id));
        if let Some(waiting) = waiting {
            let result = if message.get("error").is_some() {
                serde_json::from_value::<RpcError>(message["error"].take())
                    .map_err(|_| Error::Invalid("the peer's error reply is malformed".into()))
                    .and_then(|error| Err(Error::Rpc(error)))
            } else {
                Ok(message["result"].take())
            };
            let _ = waiting.send(result);
        }
    }

    /// The peer sends nothing more: requests waiting for its reply fail
    /// with [`Error::Closed`], and so do new ones.
    pub(super) fn close(&self) {
        self.replies.lock().unwrap().take();
    }
}
impl ClientHandler for Peer {
    fn request(&self, method: String, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = oneshot::channel();
            {
                let mut replies = self.replies.lock().unwrap();
                let replies = replies.as_mut().ok_or(Error::Closed)?;
                if replies.len() >= MAX_REPLIES {
                    return Err(Error::Busy);
                }
                replies.insert(id, tx);
            }
            let _guard = ReplyGuard { peer: self, id };
            self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .await?;
            rx.await.map_err(|_| Error::Closed)?
        })
    }
}

struct ReplyGuard<'a> {
    peer: &'a Peer,
    id: u64,
}
impl Drop for ReplyGuard<'_> {
    /// A request dropped before the peer replied, because fx gave up on it
    /// or the turn ended, is cancelled at the peer too, so a permission
    /// dialog does not stay open for nothing.
    fn drop(&mut self) {
        let abandoned = self
            .peer
            .replies
            .lock()
            .unwrap()
            .as_mut()
            .is_some_and(|replies| replies.remove(&self.id).is_some());
        if abandoned {
            let cancel =
                json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":self.id}});
            // A full output queue gets the notice once it has room.
            // (Nested rather than a let chain, which needs Rust 1.88.)
            if let Err(mpsc::error::TrySendError::Full(cancel)) = self.peer.output.try_send(cancel)
            {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let output = self.peer.output.clone();
                    runtime.spawn(async move {
                        let _ = output.send(cancel).await;
                    });
                }
            }
        }
    }
}
