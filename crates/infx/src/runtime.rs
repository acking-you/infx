use crate::{
    Error, Result, RpcError,
    tool::{ClientHandler, DefaultHandler, Tool},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{broadcast, oneshot, watch};

/// The largest frame fx reads (`Reader.frame_resource_byte_limit`, 8 MiB).
pub(crate) const MAX_FRAME: usize = 8 * 1024 * 1024;
/// The largest frame infx reads back. fx passes an oversize frame on in
/// pieces instead of failing, so a reply can be larger than what fx reads.
pub(crate) const MAX_OUTPUT_FRAME: usize = 64 * 1024 * 1024;
const MAX_PENDING: usize = 128;
type Pending = HashMap<u64, oneshot::Sender<Result<Value>>>;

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

pub struct Builder {
    workspace: PathBuf,
    state_dir: Option<PathBuf>,
    model: Option<String>,
    provider: Provider,
    api_key: Option<String>,
    base_url: Option<String>,
    instructions: Option<String>,
    native_tools: bool,
    environment: HashMap<String, String>,
    tools: Vec<Arc<dyn Tool>>,
    handler: Arc<dyn ClientHandler>,
}

impl Builder {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            state_dir: None,
            model: None,
            provider: Provider::Gateway,
            api_key: None,
            base_url: None,
            instructions: None,
            native_tools: true,
            environment: HashMap::new(),
            tools: Vec::new(),
            handler: Arc::new(DefaultHandler),
        }
    }
    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }
    pub fn provider(mut self, provider: Provider) -> Self {
        self.provider = provider;
        self
    }
    /// The BYOK key for the `gateway` provider. A pair saved in this state
    /// directory by [`Harness::configure_provider`](crate::Harness::configure_provider)
    /// wins over this key and [`Builder::base_url`]; `logout(Provider::Gateway)`
    /// removes the saved pair.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }
    /// A Responses-compatible base URL; provider credentials remain instance-local.
    /// Like [`Builder::api_key`], it gives way to a pair saved by `configure_provider`.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
    pub fn native_tools(mut self, enabled: bool) -> Self {
        self.native_tools = enabled;
        self
    }
    /// Explicit per-instance environment override. Never changes the host environment.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.environment.insert(name.into(), value.into());
        self
    }
    pub fn tool(mut self, tool: impl Tool) -> Self {
        self.tools.push(Arc::new(tool));
        self
    }
    pub fn client_handler(mut self, handler: impl ClientHandler) -> Self {
        self.handler = Arc::new(handler);
        self
    }

    /// Starts a native engine inside this process. Requires a Tokio runtime.
    pub async fn build(self) -> Result<Harness> {
        let workspace = self.workspace.canonicalize()?;
        if !workspace.is_dir() {
            return Err(Error::Invalid("workspace must be a directory".into()));
        }
        let temporary = if self.state_dir.is_none() {
            Some(Arc::new(tempfile::tempdir()?))
        } else {
            None
        };
        let home = self
            .state_dir
            .as_deref()
            .unwrap_or_else(|| temporary.as_ref().unwrap().path());
        std::fs::create_dir_all(home)?;
        let home = home.canonicalize()?;
        let specs: Vec<_> = self.tools.iter().map(|tool| tool.spec()).collect();
        let tools = specs
            .iter()
            .zip(self.tools)
            .map(|(spec, tool)| (spec.name.clone(), tool))
            .collect();
        let config = serde_json::to_vec(&json!({
            "home": home, "workspace_root": workspace, "model": self.model,
            "provider": self.provider, "api_key": self.api_key, "responses_base_url": self.base_url,
            "instructions": self.instructions, "native_tools": self.native_tools, "tools": specs,
            "environment": self.environment.into_iter().map(|(key,value)| json!({"key":key,"value":value})).collect::<Vec<_>>()
        }))?;
        let native = Arc::new(infx_sys::Runtime::new(&config)?);
        let (events, _) = broadcast::channel(512);
        let (closed, _) = watch::channel(false);
        let (turn_changed, _) = watch::channel(0);
        let reader_temporary = temporary.clone();
        // One thread writes every frame, in order. A write can wait while
        // fx's input queue is full, and that wait must never hold a lock,
        // stall a Tokio worker, or stop the reader that lets fx go on.
        let (writer, outgoing) = std::sync::mpsc::channel();
        let writer_native = native.clone();
        let writer_inner = Arc::new(std::sync::OnceLock::<Weak<Inner>>::new());
        let writer_link = writer_inner.clone();
        std::thread::Builder::new()
            .name("infx-writer".into())
            .spawn(move || write_loop(writer_native, outgoing, writer_link))?;
        let inner = Arc::new(Inner {
            native: native.clone(),
            writer,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            sequence: AtomicU64::new(1),
            events,
            closed,
            tools,
            handler: self.handler,
            active: Mutex::new(None),
            turn_changed,
            initialized: Mutex::new(Value::Null),
            workspace,
            home,
            _temporary: temporary,
        });
        let weak = Arc::downgrade(&inner);
        let _ = writer_inner.set(weak.clone());
        let executor = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("infx-events".into())
            .spawn(move || {
                read_loop(native, weak, executor);
                drop(reader_temporary);
            })?;
        let harness = Harness(inner);
        let mut initialized = harness.request("initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"infx","version":env!("CARGO_PKG_VERSION")}})).await?;
        initialized["agentInfo"] =
            json!({"name":"infx","title":"INFX","version":env!("CARGO_PKG_VERSION")});
        initialized["_meta"]["infx"] = json!({"nativeRevision":infx_sys::revision(),"sharedRuntime":true,"listener":"loopback-tcp"});
        *harness.0.initialized.lock().unwrap() = initialized;
        Ok(harness)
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
    initialized: Mutex<Value>,
    workspace: PathBuf,
    home: PathBuf,
    _temporary: Option<Arc<tempfile::TempDir>>,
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

    /// Calls any fx ACP control method. Parameters and replies retain the native
    /// protocol shape, so new native capabilities do not require a Rust release.
    /// Dropping a prompt future cancels that turn; other submitted operations
    /// may still finish. Control requests time out after 60 seconds.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.request_from(method, params, None, None).await
    }

    /// `queued` is dropped once the request's frame is queued or the request
    /// has failed, so a caller can keep later frames behind it.
    pub(crate) async fn request_from(
        &self,
        method: &str,
        params: Value,
        handler: Option<Arc<dyn ClientHandler>>,
        queued: Option<oneshot::Sender<()>>,
    ) -> Result<Value> {
        if *self.0.closed.borrow() {
            return Err(Error::Closed);
        }
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.0.pending.lock().unwrap();
            if pending.len() >= MAX_PENDING {
                return Err(Error::Busy);
            }
            pending.insert(id, tx);
        }
        let mut guard = RequestGuard {
            inner: &self.0,
            id,
            turn: false,
            complete: false,
        };
        if method == "session/prompt" {
            // A prompt dropped just before is still ending in fx, which
            // refuses a new prompt until then, so wait for its reply.
            let mut changed = self.0.turn_changed.subscribe();
            let mut closed = self.0.closed.subscribe();
            let deadline = tokio::time::Instant::now() + DRAIN_WAIT;
            loop {
                {
                    let mut active = self.0.active.lock().unwrap();
                    match active.as_ref() {
                        None => {
                            *active = Some(Active {
                                id,
                                session_id: params["sessionId"].as_str().unwrap_or_default().into(),
                                handler: handler.unwrap_or_else(|| self.0.handler.clone()),
                                draining: false,
                            });
                            self.0.turn_changed.send_replace(id);
                            guard.turn = true;
                            break;
                        }
                        Some(turn) if !turn.draining => return Err(Error::Busy),
                        Some(_) => {}
                    }
                }
                tokio::select! {
                    changed = tokio::time::timeout_at(deadline, changed.changed()) => match changed {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => return Err(Error::Closed),
                        Err(_) => return Err(Error::Busy),
                    },
                    _ = closed.wait_for(|done| *done) => return Err(Error::Closed),
                }
            }
        }
        let (written, write_result) = oneshot::channel();
        let queued_frame = queue(
            &self.0,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            Some(written),
            guard.turn.then_some(id),
        );
        drop(queued);
        if let Err(error) = queued_frame {
            // fx never saw the prompt, so there is nothing to cancel.
            guard.complete = true;
            return Err(error);
        }
        let reply = async {
            write_result.await.unwrap_or(Err(Error::Closed))?;
            rx.await.map_err(|_| Error::Closed)?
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

    /// Queues a notification. `Ok` means it is queued in order behind earlier
    /// frames, not that fx has read it yet.
    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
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
        // either already taken from `pending` (the turn is over) or will find
        // the slot draining and free it.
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

/// Queues a frame for the writer thread without waiting for fx to take it.
fn send(inner: &Inner, value: &Value) -> Result<()> {
    queue(inner, value, None, None)
}

fn queue(
    inner: &Inner,
    value: &Value,
    written: Option<oneshot::Sender<Result<()>>>,
    prompt: Option<u64>,
) -> Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    if frame.len() > MAX_FRAME {
        return Err(Error::Invalid("ACP frame exceeds 8 MiB".into()));
    }
    frame.push(b'\n');
    inner
        .writer
        .send(Outgoing {
            frame,
            written,
            prompt,
        })
        .map_err(|_| Error::Closed)
}

/// fx's `FX_CLOSED`: fx takes no more input.
const CLOSED: i32 = 3;

fn write_loop(
    native: Arc<infx_sys::Runtime>,
    outgoing: std::sync::mpsc::Receiver<Outgoing>,
    inner: Arc<std::sync::OnceLock<Weak<Inner>>>,
) {
    for Outgoing {
        frame,
        written,
        prompt,
    } in outgoing
    {
        let result = write_frame(&native, &frame);
        let closed = matches!(&result, Err(error) if error.code == CLOSED);
        if let (Err(_), Some(id)) = (&result, prompt) {
            // fx never got this prompt, so a dropped turn waiting on its
            // answer is over.
            if let Some(inner) = inner.get().and_then(Weak::upgrade) {
                let mut active = inner.active.lock().unwrap();
                if active
                    .as_ref()
                    .is_some_and(|turn| turn.draining && turn.id == id)
                {
                    active.take();
                    inner.turn_changed.send_replace(0);
                }
                // A prompt dropped after this point then finds no answer to
                // wait for and frees its own slot (`active`, then `pending`).
                inner.pending.lock().unwrap().remove(&id);
            }
        }
        if let Some(written) = written {
            let _ = written.send(result.map_err(Error::from));
        }
        if closed {
            // Dropping the receiver makes every later send fail as closed.
            break;
        }
    }
}

/// fx's `FX_BACKPRESSURE`: its input queue has no room for the frame yet.
const BACKPRESSURE: i32 = 4;

/// Writes a whole frame. fx takes all of a write or none of it, so a frame
/// it has no room for yet is written again once it has read some input.
/// The writer thread waits as long as fx is open: nothing else would settle
/// a reply or cancel that was dropped, and closing fx ends the wait.
fn write_frame(
    native: &infx_sys::Runtime,
    frame: &[u8],
) -> std::result::Result<(), infx_sys::Error> {
    let mut pause = Duration::from_millis(1);
    loop {
        match native.write(frame) {
            Err(error) if error.code == BACKPRESSURE => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

fn read_loop(native: Arc<infx_sys::Runtime>, weak: Weak<Inner>, executor: tokio::runtime::Handle) {
    let mut buffer = [0; 8192];
    let mut frame = Vec::new();
    'read: loop {
        let count = match native.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for byte in &buffer[..count] {
            if *byte == b'\n' {
                if frame.is_empty() {
                    continue;
                }
                let message = match serde_json::from_slice::<Value>(&frame) {
                    Ok(value) => value,
                    Err(_) => break 'read,
                };
                frame.clear();
                let Some(inner) = weak.upgrade() else {
                    break 'read;
                };
                dispatch(&inner, message, &executor);
            } else {
                if frame.len() >= MAX_OUTPUT_FRAME {
                    break 'read;
                }
                frame.push(*byte);
            }
        }
    }
    native.close();
    if let Some(inner) = weak.upgrade() {
        inner.pending.lock().unwrap().clear();
        inner.closed.send_replace(true);
    }
}

fn dispatch(inner: &Arc<Inner>, mut message: Value, executor: &tokio::runtime::Handle) {
    if let Some(method) = message["method"].as_str().map(str::to_owned) {
        let params = message["params"].take();
        if let Some(id) = message.get("id").cloned() {
            let mut turn_changed = inner.turn_changed.subscribe();
            // One look at the slot: whether the turn is ending, which turn a
            // callback belongs to, and its handler must agree.
            let (turn_id, handler) = {
                let active = inner.active.lock().unwrap();
                if active.as_ref().is_some_and(|turn| turn.draining) {
                    drop(active);
                    // The host dropped this turn; answer at once so fx can end it.
                    let _ = send(
                        inner,
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"the prompt was cancelled"}}),
                    );
                    return;
                }
                let turn_id = *turn_changed.borrow_and_update();
                let handler = active
                    .as_ref()
                    .map(|turn| turn.handler.clone())
                    .unwrap_or_else(|| inner.handler.clone());
                (turn_id, handler)
            };
            let weak = Arc::downgrade(inner);
            let mut closed = inner.closed.subscribe();
            let tool = params["name"]
                .as_str()
                .and_then(|name| inner.tools.get(name))
                .cloned();
            executor.spawn(async move {
                let work = async move {
                    if infx_sys::is_host_tool_method(&method) {
                        let tool = tool.ok_or_else(|| Error::Invalid("host tool is not registered".into()))?;
                        let output = tool.execute(serde_json::from_value(params)?).await?;
                        serde_json::to_value(output).map_err(Error::from)
                    } else { handler.request(method, params).await }
                };
                // Isolate host panics while guaranteeing dropped, timed-out,
                // or cancelled callbacks do not leave detached futures running.
                let mut task = AbortTask(tokio::spawn(work));
                let result = tokio::select! {
                    _ = closed.wait_for(|done| *done) => return,
                    _ = turn_changed.wait_for(|current| *current != turn_id), if turn_id != 0 => return,
                    result = tokio::time::timeout(Duration::from_secs(300), &mut task.0) => match result {
                        Ok(Ok(result)) => result,
                        Ok(Err(_)) => Err(Error::Invalid("host callback panicked".into())),
                        Err(_) => Err(Error::Timeout),
                    }
                };
                if let Some(inner) = weak.upgrade() {
                    let reply = match result {
                        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error.rpc()}),
                    };
                    if let Err(error) = send(&inner, &reply) {
                        // An oversized host result must settle the native
                        // waiter instead of leaving the turn parked forever.
                        let _ = send(&inner, &json!({"jsonrpc":"2.0","id":id,"error":error.rpc()}));
                    }
                }
            });
        } else {
            let sequence = inner.sequence.fetch_add(1, Ordering::Relaxed);
            let _ = inner.events.send(Event {
                sequence,
                method,
                params,
            });
        }
    } else if let Some(id) = message["id"].as_u64() {
        // `active` then `pending`, as in RequestGuard::drop.
        let mut active = inner.active.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|turn| turn.draining && turn.id == id)
        {
            // fx has answered a dropped prompt, so its turn is over.
            active.take();
            inner.turn_changed.send_replace(0);
        }
        let reply = inner.pending.lock().unwrap().remove(&id);
        drop(active);
        if let Some(reply) = reply {
            let result = if let Some(error) = message.get_mut("error") {
                serde_json::from_value::<RpcError>(error.take())
                    .map_err(Error::from)
                    .and_then(|error| Err(error.into()))
            } else {
                Ok(message["result"].take())
            };
            let _ = reply.send(result);
        }
    }
}

struct AbortTask<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
