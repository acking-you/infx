//! The shared harness: one native engine, its pending requests, the active
//! turn, and the event stream. `builder` starts the engine and `transport`
//! moves frames between it and the harness.

mod builder;
mod transport;

pub use builder::{Builder, PermissionMode};
use transport::{queue, send};

use crate::{
    Error, Result,
    tool::{ClientHandler, Tool},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, broadcast, oneshot, watch};

/// The largest frame fx reads (`Reader.frame_resource_byte_limit`, 8 MiB).
pub(crate) const MAX_FRAME: usize = 8 * 1024 * 1024;
/// The largest frame infx reads back. fx passes an oversize frame on in
/// pieces instead of failing, so a reply can be larger than what fx reads.
pub(crate) const MAX_OUTPUT_FRAME: usize = 64 * 1024 * 1024;
pub(crate) const MAX_PENDING: usize = 128;
/// Waiting requests by ID; a reply comes with the sequence number the next
/// event will get, so every event before it is numbered below it.
type Pending = HashMap<u64, oneshot::Sender<Reply>>;
/// fx's reply and the sequence number that follows it.
type Reply = (Result<Value>, u64);

/// A frame for the writer thread, with a channel for the write's result when
/// the sender waits for it.
struct Outgoing {
    frame: Vec<u8>,
    written: Option<oneshot::Sender<Result<()>>>,
    /// The id of a prompt frame, so a write that fails can free its slot.
    prompt: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Gateway,
    Codex,
    Grok,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub method: String,
    pub params: Value,
}

pub struct Events {
    receiver: broadcast::Receiver<Event>,
    closed: watch::Receiver<bool>,
}
impl Events {
    /// Returns the next queued event without waiting.
    pub fn try_recv(&mut self) -> Result<Option<Event>> {
        match self.receiver.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(broadcast::error::TryRecvError::Empty) if !*self.closed.borrow() => Ok(None),
            Err(broadcast::error::TryRecvError::Lagged(n)) => Err(Error::Lagged(n)),
            Err(_) => Err(Error::Closed),
        }
    }
    /// How many events wait to be received.
    pub(crate) fn queued(&self) -> usize {
        self.receiver.len()
    }
    /// Slow subscribers get an explicit gap error and can continue receiving.
    pub async fn recv(&mut self) -> Result<Event> {
        if let Some(event) = self.try_recv()? {
            return Ok(event);
        }
        let received = tokio::select! {
            event = self.receiver.recv() => Some(event.map_err(|error| match error {
                broadcast::error::RecvError::Closed => Error::Closed,
                broadcast::error::RecvError::Lagged(n) => Error::Lagged(n),
            })),
            _ = self.closed.wait_for(|closed| *closed) => None,
        };
        received.unwrap_or_else(|| self.try_recv()?.ok_or(Error::Closed))
    }
}

struct Active {
    id: u64,
    session_id: String,
    handler: Arc<dyn ClientHandler>,
    /// The prompt's future was dropped and its cancel queued; fx still runs
    /// the turn until it replies to the prompt, and refuses a new one.
    draining: bool,
}

/// How long a new prompt waits for a cancelled turn to end in fx.
const DRAIN_WAIT: Duration = Duration::from_secs(30);
/// Frames the writer may hold before a request or notification is refused
/// as busy. A request's pending slot frees when its caller gives up, while
/// its frame stays queued until the writer reaches it, so `MAX_PENDING`
/// alone does not bound the queue.
const MAX_QUEUED: usize = 1024;
/// A cancel, `session/cancel` or a peer's `$/cancel_request`, gets room
/// beyond `MAX_QUEUED`, so a busy queue does not keep work from being
/// cancelled.
const MAX_QUEUED_CANCELS: usize = 2 * MAX_QUEUED;

struct Waiting {
    session_id: String,
    cancelled: bool,
}

/// What a caller of `request_from` learns once the request is queued.
pub(crate) struct Queued {
    /// The ID fx knows the request by.
    pub(crate) id: u64,
    /// The sequence number the next event gets. A prompt's turn is claimed
    /// by then, so events from an earlier turn on the session have lower
    /// numbers.
    pub(crate) sequence: u64,
}

/// fx's requests to the host that are being answered, by fx's ID as JSON
/// text, and fx's cancels that came before their request.
#[derive(Default)]
pub(crate) struct Callbacks {
    pub(crate) running: HashMap<String, oneshot::Sender<()>>,
    /// Cancels that matched no running request: fx can write a cancel
    /// before the request it takes back. The `MAX_PENDING` highest IDs are
    /// kept; fx numbers its requests in order, so the oldest go first.
    pub(crate) early: BTreeSet<u64>,
}

/// How a prompt's wait for the turn slot ended.
enum Claim {
    Claimed,
    /// A cancel for its session came while it waited.
    Cancelled,
}

pub(crate) struct Inner {
    native: Arc<infx_sys::Runtime>,
    writer: std::sync::mpsc::Sender<Outgoing>,
    pending: Mutex<Pending>,
    next_id: AtomicU64,
    sequence: AtomicU64,
    events: broadcast::Sender<Event>,
    closed: watch::Sender<bool>,
    tools: HashMap<String, Arc<dyn Tool>>,
    handler: Arc<dyn ClientHandler>,
    active: Mutex<Option<Active>>,
    turn_changed: watch::Sender<u64>,
    /// Prompts listed in `request_from` until they are queued, by id, with
    /// their session and whether a cancel for that session came meanwhile,
    /// while they waited for the turn slot or after.
    waiting: Mutex<HashMap<u64, Waiting>>,
    /// fx's requests to the host that are being answered, so fx's
    /// `$/cancel_request` can end the right one.
    callbacks: Mutex<Callbacks>,
    /// Wakes the prompts in `waiting` when one of them is cancelled.
    cancelled: Notify,
    /// Frames in the writer's queue.
    queued: Arc<AtomicUsize>,
    initialized: Mutex<Value>,
    workspace: PathBuf,
    home: PathBuf,
}
impl Inner {
    /// Cancels the prompts of `session_id` that wait for the turn slot or
    /// hold it but are not queued yet.
    fn cancel_waiting(&self, waiting: &mut HashMap<u64, Waiting>, session_id: &str) {
        let mut found = false;
        for waiting in waiting.values_mut() {
            if waiting.session_id == session_id {
                waiting.cancelled = true;
                found = true;
            }
        }
        if found {
            self.cancelled.notify_waiters();
        }
    }
}

/// Lists a prompt in `Inner::waiting` until it is queued, so a cancel that
/// comes while it waits for the turn slot, or before it is queued, is seen.
/// A later cancel is queued behind the prompt.
struct WaitingGuard<'a> {
    inner: &'a Inner,
    id: u64,
}
impl<'a> WaitingGuard<'a> {
    fn enter(inner: &'a Inner, id: u64, session_id: &str) -> Self {
        let waiting = Waiting {
            session_id: session_id.into(),
            cancelled: false,
        };
        inner.waiting.lock().unwrap().insert(id, waiting);
        Self { inner, id }
    }
}
impl Drop for WaitingGuard<'_> {
    fn drop(&mut self) {
        self.inner.waiting.lock().unwrap().remove(&self.id);
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.native.close();
    }
}

/// Cheap clones share one native engine, loaded session, and provider state.
#[derive(Clone)]
pub struct Harness(pub(crate) Arc<Inner>);
impl Harness {
    pub fn builder(workspace: impl Into<PathBuf>) -> Builder {
        Builder::new(workspace)
    }
    pub fn subscribe(&self) -> Events {
        Events {
            receiver: self.0.events.subscribe(),
            closed: self.0.closed.subscribe(),
        }
    }
    pub fn workspace(&self) -> &Path {
        &self.0.workspace
    }
    pub fn state_dir(&self) -> &Path {
        &self.0.home
    }
    pub fn capabilities(&self) -> Value {
        self.0.initialized.lock().unwrap().clone()
    }
    pub fn native_revision(&self) -> &'static str {
        infx_sys::revision()
    }
    pub(crate) fn closed(&self) -> watch::Receiver<bool> {
        self.0.closed.subscribe()
    }
    /// Resolves once the native engine has stopped, whether it exited by
    /// itself or through [`shutdown`](Self::shutdown).
    pub async fn wait_closed(&self) {
        let _ = self.closed().wait_for(|closed| *closed).await;
    }

    /// Calls any fx ACP control method. Parameters and replies retain the native
    /// protocol shape, so new native capabilities do not require a Rust release.
    /// Dropping a prompt future cancels that turn; other submitted operations
    /// may still finish. Control requests time out after 60 seconds; one that
    /// times out before fx has taken it is never sent, while one fx has taken
    /// may still take effect.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.request_from(method, params, None, None, None).await
    }

    /// `queued` gets the ID fx knows the request by, and where its events
    /// start, once its frame is queued, or is dropped when the request ends
    /// before that, so a caller can keep later frames behind it. `answered`
    /// gets the sequence number that follows fx's reply: every event
    /// numbered below it came before the reply.
    pub(crate) async fn request_from(
        &self,
        method: &str,
        params: Value,
        handler: Option<Arc<dyn ClientHandler>>,
        queued: Option<oneshot::Sender<Queued>>,
        answered: Option<oneshot::Sender<u64>>,
    ) -> Result<Value> {
        if *self.0.closed.borrow() {
            return Err(Error::Closed);
        }
        let (id, rx) = self.register()?;
        let mut guard = RequestGuard {
            inner: &self.0,
            id,
            turn: false,
            complete: false,
        };
        let listed = (method == "session/prompt").then(|| {
            let session_id = params["sessionId"].as_str().unwrap_or_default();
            WaitingGuard::enter(&self.0, id, session_id)
        });
        if listed.is_some() {
            let handler = handler.unwrap_or_else(|| self.0.handler.clone());
            if let Claim::Cancelled = self.claim_turn(id, handler).await? {
                // fx never saw it, so it ends as a cancelled turn would.
                return Ok(json!({"stopReason":"cancelled"}));
            }
            guard.turn = true;
        }
        let (written, write_result) = oneshot::channel();
        let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        // fx cannot answer before reading the frame, so every event of this
        // request comes at or after this number.
        let sequence = self.0.sequence.load(Ordering::Acquire);
        let queued_frame = self.queue_request(id, &frame, written, guard.turn);
        if let (Ok(true), Some(queued)) = (&queued_frame, queued) {
            let _ = queued.send(Queued { id, sequence });
        }
        drop(listed);
        // fx never saw the request, so there is nothing to cancel; the
        // guard frees a prompt's turn slot.
        match queued_frame {
            Ok(true) => {}
            Ok(false) => {
                guard.complete = true;
                return Ok(json!({"stopReason":"cancelled"}));
            }
            Err(error) => {
                guard.complete = true;
                return Err(error);
            }
        }
        let reply = async {
            write_result.await.unwrap_or(Err(Error::Closed))?;
            let (result, sequence) = rx.await.map_err(|_| Error::Closed)?;
            if let Some(answered) = answered {
                let _ = answered.send(sequence);
            }
            result
        };
        // A control request's 60 s include the wait for fx to take the frame.
        let result = if guard.turn {
            reply.await
        } else {
            tokio::time::timeout(Duration::from_secs(60), reply)
                .await
                .map_err(|_| Error::Timeout)?
        };
        // A prompt whose write failed or that fx answered needs no cancel.
        guard.complete = true;
        result
    }

    /// Queues request `id`'s frame. A prompt (`turn`) cancelled after it
    /// took the turn slot is not queued and gives `Ok(false)`.
    fn queue_request(
        &self,
        id: u64,
        frame: &Value,
        written: oneshot::Sender<Result<()>>,
        turn: bool,
    ) -> Result<bool> {
        // A cancel holds this lock while it marks waiting prompts and queues
        // its frame, so it either cancels this prompt here or reaches fx
        // after it.
        let waiting = self.0.waiting.lock().unwrap();
        if turn && waiting[&id].cancelled {
            return Ok(false);
        }
        if self.0.queued.load(Ordering::Acquire) >= MAX_QUEUED {
            return Err(Error::Busy);
        }
        queue(&self.0, frame, Some(written), turn.then_some(id))?;
        Ok(true)
    }

    /// Gives a new request its ID and the receiver of its reply.
    fn register(&self) -> Result<(u64, oneshot::Receiver<Reply>)> {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let mut pending = self.0.pending.lock().unwrap();
        if pending.len() >= MAX_PENDING {
            return Err(Error::Busy);
        }
        pending.insert(id, tx);
        Ok((id, rx))
    }

    /// Takes the turn slot for prompt `id`, which the caller has listed in
    /// `waiting`. A prompt dropped just before is still ending in fx, which
    /// refuses a new prompt until then, so this waits up to `DRAIN_WAIT` for
    /// its reply; a turn that runs, or one still ending after that, is
    /// `TurnActive`. A cancel for the session while
    /// it waits cancels it: sent now, that cancel would reach fx before this
    /// prompt and end the old turn.
    async fn claim_turn(&self, id: u64, handler: Arc<dyn ClientHandler>) -> Result<Claim> {
        let session_id = self.0.waiting.lock().unwrap()[&id].session_id.clone();
        let mut changed = self.0.turn_changed.subscribe();
        let mut closed = self.0.closed.subscribe();
        let deadline = tokio::time::Instant::now() + DRAIN_WAIT;
        let mut handler = Some(handler);
        loop {
            // Listen before looking, so a cancel in between still wakes us.
            let cancelled = self.0.cancelled.notified();
            tokio::pin!(cancelled);
            cancelled.as_mut().enable();
            if self.0.waiting.lock().unwrap()[&id].cancelled {
                return Ok(Claim::Cancelled);
            }
            {
                let mut active = self.0.active.lock().unwrap();
                match active.as_ref() {
                    None => {
                        *active = Some(Active {
                            id,
                            session_id: session_id.clone(),
                            handler: handler.take().unwrap(),
                            draining: false,
                        });
                        self.0.turn_changed.send_replace(id);
                        return Ok(Claim::Claimed);
                    }
                    Some(turn) if !turn.draining => return Err(Error::TurnActive),
                    Some(_) => {}
                }
            }
            tokio::select! {
                changed = tokio::time::timeout_at(deadline, changed.changed()) => match changed {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Err(Error::Closed),
                    Err(_) => return Err(Error::TurnActive),
                },
                () = &mut cancelled => {}
                _ = closed.wait_for(|done| *done) => return Err(Error::Closed),
            }
        }
    }

    /// Queues a notification. `Ok` means it is queued in order behind earlier
    /// frames, not that fx has read it yet.
    ///
    /// A notification is refused as busy while fx has not taken many earlier
    /// frames, so a peer cannot grow the queue without bound; a cancel,
    /// `session/cancel` or `$/cancel_request`, has more room than others.
    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        let cancel = method == "session/cancel";
        // A cancel holds this lock until its frame is queued, so a prompt of
        // its session is either cancelled before fx sees it or queued first.
        let mut waiting = cancel.then(|| self.0.waiting.lock().unwrap());
        if let (Some(waiting), Some(session_id)) = (&mut waiting, params["sessionId"].as_str()) {
            self.0.cancel_waiting(waiting, session_id);
        }
        if *self.0.closed.borrow() {
            return Err(Error::Closed);
        }
        let limit = if cancel || method == "$/cancel_request" {
            MAX_QUEUED_CANCELS
        } else {
            MAX_QUEUED
        };
        if self.0.queued.load(Ordering::Acquire) >= limit {
            return Err(Error::Busy);
        }
        send(
            &self.0,
            &json!({"jsonrpc":"2.0","method":method,"params":params}),
        )
    }

    /// Cancels work and waits for the engine's output channel to finish.
    /// All clones become closed. Native workers are joined when handles drop.
    pub async fn shutdown(&self) -> Result<()> {
        let mut closed = self.0.closed.subscribe();
        self.0.native.close();
        closed
            .wait_for(|done| *done)
            .await
            .map_err(|_| Error::Closed)?;
        if self.0.native.exit_code() == 0 {
            Ok(())
        } else {
            Err(Error::Invalid("native engine exited with an error".into()))
        }
    }
}

struct RequestGuard<'a> {
    inner: &'a Inner,
    id: u64,
    turn: bool,
    complete: bool,
}
impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        if !self.turn {
            self.inner.pending.lock().unwrap().remove(&self.id);
            return;
        }
        // Locks go `active` then `pending`, as in the reader, so a reply is
        // either already taken from `pending` (the reader freed the slot
        // then) or will find the slot draining and free it.
        let mut active = self.inner.active.lock().unwrap();
        let answered = self
            .inner
            .pending
            .lock()
            .unwrap()
            .remove(&self.id)
            .is_none();
        // Queueing never waits, so the cancel goes out while the turn
        // still holds the slot: a later prompt on the same session is
        // queued after it and is not the turn it cancels.
        if active.as_ref().is_some_and(|turn| turn.id == self.id) {
            if self.complete || answered {
                active.take();
            } else {
                // fx still runs the turn until it answers the prompt; the
                // reader frees the slot then.
                let turn = active.as_mut().unwrap();
                turn.draining = true;
                let _ = send(
                    self.inner,
                    &json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":turn.session_id}}),
                );
            }
            self.inner.turn_changed.send_replace(0);
        }
    }
}
