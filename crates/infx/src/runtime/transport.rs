//! Moves frames between the harness and the native engine: one writer
//! thread, one reader thread, and the dispatch of what fx sends back.

use super::{Active, Event, Inner, MAX_FRAME, MAX_OUTPUT_FRAME, MAX_PENDING, Outgoing};
use crate::tool::ClientHandler;
use crate::{Error, Result, RpcError};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};

/// Queues a frame for the writer thread without waiting for fx to take it.
pub(super) fn send(inner: &Inner, value: &Value) -> Result<()> {
    queue(inner, value, None, None)
}

pub(super) fn queue(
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
    inner.queued.fetch_add(1, Ordering::AcqRel);
    let sent = inner.writer.send(Outgoing {
        frame,
        written,
        prompt,
    });
    if sent.is_err() {
        inner.queued.fetch_sub(1, Ordering::AcqRel);
        return Err(Error::Closed);
    }
    Ok(())
}

/// fx's `FX_CLOSED`: fx takes no more input.
const CLOSED: i32 = 3;

pub(super) fn write_loop(
    native: Arc<infx_sys::Runtime>,
    outgoing: std::sync::mpsc::Receiver<Outgoing>,
    inner: Arc<std::sync::OnceLock<Weak<Inner>>>,
    queued: Arc<AtomicUsize>,
) {
    for Outgoing {
        frame,
        written,
        prompt,
    } in outgoing.iter()
    {
        queued.fetch_sub(1, Ordering::AcqRel);
        // A request whose caller gave up (dropped it or timed out) before fx
        // took it is not sent, so it cannot take effect after its caller was
        // told it failed. A prompt always goes: its cancel follows it.
        let abandoned =
            || prompt.is_none() && written.as_ref().is_some_and(|written| written.is_closed());
        let Some(result) = write_frame(&native, &frame, abandoned) else {
            continue;
        };
        let closed = matches!(&result, Err(error) if error.code == CLOSED);
        // A frame nobody waits on, such as a reply to fx or a cancel, that
        // fx refused for another reason would leave fx waiting for it with
        // no one told. Close fx instead, so every waiter settles as closed.
        let lost = result.is_err() && written.is_none();
        if let (Err(_), Some(id)) = (&result, prompt) {
            forget_unsent_prompt(&inner, id);
        }
        if let Some(written) = written {
            let _ = written.send(result.map_err(Error::from));
        }
        if closed || lost {
            native.close();
            break;
        }
    }
    // Frames still waiting are never written; uncount them. Dropping the
    // receiver then makes every later send fail as closed.
    let left = outgoing.try_iter().count();
    queued.fetch_sub(left, Ordering::AcqRel);
}

/// fx's `FX_BACKPRESSURE`: its input queue has no room for the frame yet.
const BACKPRESSURE: i32 = 4;

/// Writes a whole frame. fx takes all of a write or none of it, so a frame
/// it has no room for yet is written again once it has read some input.
/// The writer thread waits as long as fx is open: nothing else would settle
/// a reply or cancel that was dropped, and closing fx ends the wait. Gives
/// `None`, without writing, once `abandoned` says the frame's caller gave up.
fn write_frame(
    native: &infx_sys::Runtime,
    frame: &[u8],
    abandoned: impl Fn() -> bool,
) -> Option<std::result::Result<(), infx_sys::Error>> {
    let mut pause = Duration::from_millis(1);
    loop {
        if abandoned() {
            return None;
        }
        match native.write(frame) {
            Err(error) if error.code == BACKPRESSURE => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            result => return Some(result),
        }
    }
}

/// Reads fx's frames until it closes. The reader owns a temporary state
/// directory, if the harness has one, and removes it once fx has closed and
/// before `closed` is set, so a host that exits as soon as `shutdown` returns
/// does not leave the directory behind.
pub(super) fn read_loop(
    native: Arc<infx_sys::Runtime>,
    weak: Weak<Inner>,
    executor: tokio::runtime::Handle,
    temporary: Option<tempfile::TempDir>,
) {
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
    // Read on to the end of fx's output, which a bad frame or a dropped
    // harness above left unread. fx closes its output only once its server
    // has returned, after it has closed the session, stopped its processes
    // and closed its stores, so nothing of fx's has a file open in the
    // directory after that.
    while matches!(native.read(&mut buffer), Ok(count) if count > 0) {}
    drop(temporary);
    if let Some(inner) = weak.upgrade() {
        inner.pending.lock().unwrap().clear();
        inner.closed.send_replace(true);
    }
}

/// Whether `method` with `params` is a host tool call that a command made
/// through `fxtool`. fx names such a call's id `fxtool-<n>`; a model's own
/// calls carry the provider's id.
fn is_command_tool_call(method: &str, params: &Value) -> bool {
    infx_sys::is_host_tool_method(method)
        && params["toolCallId"]
            .as_str()
            .is_some_and(|id| id.starts_with("fxtool-"))
}

fn dispatch(inner: &Arc<Inner>, mut message: Value, executor: &tokio::runtime::Handle) {
    if let Some(method) = message["method"].as_str().map(str::to_owned) {
        let params = message["params"].take();
        if let Some(id) = message.get("id").cloned() {
            dispatch_request(inner, id, method, params, executor);
        } else if method == "$/cancel_request" {
            // fx gave up on one of its requests to the host. Its ID means
            // nothing to anyone else, so end that request here instead of
            // passing the notice on as an event.
            let mut callbacks = inner.callbacks.lock().unwrap();
            if let Some(cancel) = callbacks.running.remove(&params["requestId"].to_string()) {
                let _ = cancel.send(());
            } else if let Some(id) = params["requestId"].as_u64() {
                // fx writes its requests outside the lock that numbers them,
                // so a cancel can come before its request, even one with a
                // lower ID than a request already read. fx never reuses an
                // ID, so keeping a cancel for a request that is already done
                // costs nothing but room.
                callbacks.early.insert(id);
                if callbacks.early.len() > MAX_PENDING {
                    callbacks.early.pop_first();
                }
            }
        } else {
            let sequence = inner.sequence.fetch_add(1, Ordering::AcqRel);
            let _ = inner.events.send(Event {
                sequence,
                method,
                params,
            });
        }
    } else if let Some(id) = message["id"].as_u64() {
        deliver_reply(inner, id, &mut message);
    }
}

/// Where fx's request to the host goes.
enum Route {
    /// The host dropped the turn; refuse at once so fx can end it.
    Refuse,
    /// Run it with this handler, as part of turn `turn_id` (0: no turn).
    Run {
        turn_id: u64,
        handler: Arc<dyn ClientHandler>,
    },
}

/// One look at the turn slot decides whether the turn is ending, which turn
/// a callback belongs to, and its handler, so the three agree.
fn route(
    inner: &Inner,
    method: &str,
    params: &Value,
    turn_changed: &mut watch::Receiver<u64>,
) -> Route {
    // A command's `fxtool` call belongs to the command, which can outlive
    // its turn: fx neither refuses nor cancels it with the turn, so it is
    // not tied to one here either.
    let from_command = is_command_tool_call(method, params);
    let active = inner.active.lock().unwrap();
    if !from_command && active.as_ref().is_some_and(|turn| turn.draining) {
        return Route::Refuse;
    }
    let turn_id = if from_command {
        0
    } else {
        *turn_changed.borrow_and_update()
    };
    let handler = active
        .as_ref()
        .map(|turn| turn.handler.clone())
        .unwrap_or_else(|| inner.handler.clone());
    Route::Run { turn_id, handler }
}

/// Answers fx's request `id` from a task, so the reader never waits on the
/// host.
fn dispatch_request(
    inner: &Arc<Inner>,
    id: Value,
    method: String,
    params: Value,
    executor: &tokio::runtime::Handle,
) {
    let key = id.to_string();
    let (cancel, mut cancelled_by_fx) = oneshot::channel();
    let taken_back = {
        let mut callbacks = inner.callbacks.lock().unwrap();
        let taken_back = id.as_u64().is_some_and(|id| callbacks.early.remove(&id));
        if !taken_back {
            callbacks.running.insert(key.clone(), cancel);
        }
        taken_back
    };
    let mut turn_changed = inner.turn_changed.subscribe();
    let route = if taken_back {
        Route::Refuse
    } else {
        route(inner, &method, &params, &mut turn_changed)
    };
    let (turn_id, handler) = match route {
        Route::Refuse => {
            inner.callbacks.lock().unwrap().running.remove(&key);
            let _ = send(inner, &reply(id, Err(cancelled())));
            return;
        }
        Route::Run { turn_id, handler } => (turn_id, handler),
    };
    let mut closed = inner.closed.subscribe();
    let tool = params["name"]
        .as_str()
        .and_then(|name| inner.tools.get(name))
        .cloned();
    // If the runtime drops this task unrun or mid-way (it has shut down),
    // fx must still get an answer, or the turn waits on it forever.
    let mut settle = Settle {
        inner: Arc::downgrade(inner),
        key,
        id: Some(id),
    };
    executor.spawn(async move {
        let work = async move {
            if infx_sys::is_host_tool_method(&method) {
                let tool = tool.ok_or_else(|| Error::Invalid("host tool is not registered".into()))?;
                let output = tool.execute(serde_json::from_value(params)?).await?;
                serde_json::to_value(output).map_err(Error::from)
            } else {
                handler.request(method, params).await
            }
        };
        // Isolate host panics while guaranteeing dropped, timed-out,
        // or cancelled callbacks do not leave detached futures running.
        let mut task = AbortTask(tokio::spawn(work));
        let result = tokio::select! {
            _ = closed.wait_for(|done| *done) => None,
            // Dropping the work ends the host's side, such as a peer's
            // permission prompt.
            Ok(()) = &mut cancelled_by_fx => Some(Err(cancelled())),
            // fx has given up on the turn's requests, so this answer is
            // only a guard against waiting on one forever.
            _ = turn_changed.wait_for(|current| *current != turn_id), if turn_id != 0 => Some(Err(cancelled())),
            result = tokio::time::timeout(Duration::from_secs(300), &mut task.0) => Some(match result {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(Error::Invalid("host callback panicked".into())),
                Err(_) => Err(Error::Timeout),
            })
        };
        drop(task);
        settle.finish(result);
    });
}

/// Ends one of fx's requests to the host: forgets it and answers fx, even
/// when the task that runs it is dropped before it finishes.
struct Settle {
    inner: Weak<Inner>,
    key: String,
    /// The request's ID until it is answered.
    id: Option<Value>,
}

impl Settle {
    /// Answers fx with `result`; `None` means the harness closed, so there
    /// is no fx left to answer.
    fn finish(&mut self, result: Option<Result<Value>>) {
        let Some(id) = self.id.take() else { return };
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        inner.callbacks.lock().unwrap().running.remove(&self.key);
        if let Some(result) = result {
            if let Err(error) = send(&inner, &reply(id.clone(), result)) {
                // An oversized host result must settle the native
                // waiter instead of leaving the turn parked forever.
                let _ = send(&inner, &reply(id, Err(error)));
            }
        }
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        if self.id.is_some() {
            let closed = self
                .inner
                .upgrade()
                .is_none_or(|inner| *inner.closed.borrow());
            self.finish((!closed).then(|| Err(cancelled())));
        }
    }
}

fn cancelled() -> Error {
    Error::Rpc(RpcError {
        code: -32800,
        message: "the request was cancelled".into(),
        data: None,
    })
}

fn reply(id: Value, result: Result<Value>) -> Value {
    match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error.rpc()}),
    }
}

/// fx never got prompt `id`, so a dropped turn waiting on its answer is
/// over, and no answer will come.
fn forget_unsent_prompt(inner: &std::sync::OnceLock<Weak<Inner>>, id: u64) {
    let Some(inner) = inner.get().and_then(Weak::upgrade) else {
        return;
    };
    let mut active = inner.active.lock().unwrap();
    end_turn(&mut active, &inner.turn_changed, id);
    // A prompt dropped after this point then finds no answer to wait for
    // and frees its own slot (`active`, then `pending`).
    inner.pending.lock().unwrap().remove(&id);
}

/// Frees the turn slot when it is held by prompt `id`, whose turn fx has
/// ended or never started, so the next prompt need not wait for the caller
/// to poll or drop this one.
fn end_turn(active: &mut Option<Active>, turn_changed: &watch::Sender<u64>, id: u64) {
    if active.as_ref().is_some_and(|turn| turn.id == id) {
        active.take();
        turn_changed.send_replace(0);
    }
}

/// Hands fx's reply to request `id` to its caller.
fn deliver_reply(inner: &Inner, id: u64, message: &mut Value) {
    // `active` then `pending`, as in RequestGuard::drop.
    let mut active = inner.active.lock().unwrap();
    // fx has answered this request; if it was a prompt, its turn is over.
    end_turn(&mut active, &inner.turn_changed, id);
    let waiting = inner.pending.lock().unwrap().remove(&id);
    drop(active);
    // The reader numbers events and delivers replies in fx's order, so
    // every event before this reply is numbered below this.
    let sequence = inner.sequence.load(Ordering::Acquire);
    if let Some(waiting) = waiting {
        let result = if let Some(error) = message.get_mut("error") {
            serde_json::from_value::<RpcError>(error.take())
                .map_err(Error::from)
                .and_then(|error| Err(error.into()))
        } else {
            Ok(message["result"].take())
        };
        let _ = waiting.send((result, sequence));
    }
}

struct AbortTask<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
