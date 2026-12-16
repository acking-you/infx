//! The stdio side of `infx acp --connect`: one ACP client on stdin/stdout,
//! forwarded to a running listener.
use super::auth;
use crate::{Error, Result, runtime::MAX_FRAME};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, net::SocketAddr, sync::Mutex};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Stdout},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
};

/// Which direction finished first.
enum Ended {
    Replies(Result<()>),
    Requests(Result<()>),
}

/// Connect an ACP stdio client to an already running INFX listener, using
/// the listener's [token](super::Listener::token).
///
/// When stdin ends, the bridge tells the listener that no more requests
/// follow and keeps copying replies to stdout until the listener closes
/// the connection, so requests already sent are still answered. A wrong
/// token, a listener already serving its most connections, a listener that
/// closes the connection before stdin ends, and one that closes it with
/// requests still unanswered are errors.
///
/// It reads the process's stdin, and a blocked read of stdin cannot be
/// cancelled, so a program should exit once this returns rather than wait
/// for its runtime to shut down.
pub async fn bridge_stdio(address: SocketAddr, token: &str) -> Result<()> {
    if !address.ip().is_loopback() {
        return Err(Error::Invalid("bridge target must be loopback".into()));
    }
    let socket = TcpStream::connect(address).await?;
    let _ = socket.set_nodelay(true);
    let (read, mut write) = socket.into_split();
    write.write_all(&auth::handshake(token)).await?;
    let pending = Pending::default();
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let replies = deliver(read, &mut stdout, &pending);
    tokio::pin!(replies);
    // Requests first: once stdin has ended, the listener closing is normal,
    // even in the same poll.
    let ended = tokio::select! {
        biased;
        result = forward(&mut stdin, &mut write, &pending) => Ended::Requests(result),
        result = &mut replies => Ended::Replies(result),
    };
    match ended {
        // Once stdin ends the listener closes after its last reply. A close
        // before that means it stopped or dropped this connection.
        Ended::Replies(Ok(())) => Err(Error::Invalid(
            "the listener closed the connection before input ended".into(),
        )),
        Ended::Replies(Err(error)) => Err(error),
        // A refusal explains a failed write better than the write error.
        Ended::Requests(result) => {
            replies.await?;
            result?;
            match pending.count() {
                0 => Ok(()),
                1 => Err(Error::Invalid(
                    "the listener closed the connection with 1 request unanswered".into(),
                )),
                left => Err(Error::Invalid(format!(
                    "the listener closed the connection with {left} requests unanswered"
                ))),
            }
        }
    }
}

/// Copies the listener's output to stdout, after checking that its first
/// line is not a refusal of the connection, and notes each reply.
async fn deliver(read: OwnedReadHalf, stdout: &mut Stdout, pending: &Pending) -> Result<()> {
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    read.read_until(b'\n', &mut line).await?;
    if let Some(message) = auth::refusal(&line) {
        return Err(Error::Invalid(format!(
            "the listener refused the connection: {message}"
        )));
    }
    let copied = async {
        while !line.is_empty() {
            pending.answered(&line);
            stdout.write_all(&line).await?;
            line.clear();
            read.read_until(b'\n', &mut line).await?;
        }
        Ok::<_, Error>(())
    }
    .await;
    // Write out what arrived, even when the connection then failed.
    let flushed = stdout.flush().await;
    copied?;
    Ok(flushed?)
}

/// Copies requests to the listener, noting each one, then half-closes the
/// connection, also when reading stdin fails, so the listener does not wait
/// for more.
async fn forward(
    stdin: &mut (impl AsyncBufRead + Unpin),
    write: &mut OwnedWriteHalf,
    pending: &Pending,
) -> Result<()> {
    // A frame and its newline; the listener closes on a longer one.
    const LIMIT: u64 = MAX_FRAME as u64 + 1;
    let copied = async {
        let mut line = Vec::new();
        while (&mut *stdin)
            .take(LIMIT)
            .read_until(b'\n', &mut line)
            .await?
            > 0
        {
            if line.len() as u64 == LIMIT && line.last() != Some(&b'\n') {
                return Err(Error::Invalid("ACP frame exceeds 8 MiB".into()));
            }
            pending.sent(&line);
            write.write_all(&line).await?;
            line.clear();
        }
        Ok(())
    }
    .await;
    let closed = write.shutdown().await;
    copied?;
    Ok(closed?)
}

/// The IDs of requests sent through the bridge and not yet answered, each
/// with how many requests use it. Frames that are not JSON are not counted;
/// the listener closes the connection on those.
#[derive(Default)]
struct Pending(Mutex<HashMap<String, usize>>);

impl Pending {
    /// Notes a frame from the client: a request when it has a method and an
    /// ID.
    fn sent(&self, frame: &[u8]) {
        if let Some(id) = id_of(frame, true) {
            *self.ids().entry(id).or_default() += 1;
        }
    }

    /// Notes a frame from the listener: a reply when it has an ID and no
    /// method.
    fn answered(&self, frame: &[u8]) {
        let Some(id) = id_of(frame, false) else {
            return;
        };
        let mut ids = self.ids();
        if let Some(count) = ids.get_mut(&id) {
            *count -= 1;
            if *count == 0 {
                ids.remove(&id);
            }
        }
    }

    fn count(&self) -> usize {
        self.ids().values().sum()
    }

    fn ids(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The parts of a frame that tell a request from a reply; `params` and
/// `result` are skipped without being kept.
#[derive(Deserialize)]
struct Head {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    method: Value,
}

/// The ID of a JSON-RPC request (`request` set) or reply frame. As for the
/// listener, only a string method makes a request.
fn id_of(frame: &[u8], request: bool) -> Option<String> {
    if frame.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    // A repeated key fails the narrow parse; read it as the listener does,
    // keeping the last value.
    let head = serde_json::from_slice::<Head>(frame).or_else(|_| {
        let mut message: Value = serde_json::from_slice(frame)?;
        Ok::<_, serde_json::Error>(Head {
            id: message["id"].take(),
            method: message["method"].take(),
        })
    });
    let head = head.ok()?;
    (!head.id.is_null() && head.method.is_string() == request).then(|| head.id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_counts_requests_until_their_replies() {
        let pending = Pending::default();
        pending.sent(br#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#);
        pending.sent(br#"{"jsonrpc":"2.0","id":"a","method":"session/new"}"#);
        pending.sent(br#"{"jsonrpc":"2.0","id":"a","method":"session/new"}"#);
        // Notifications, replies to the listener's requests, and other text
        // are not requests.
        pending.sent(br#"{"jsonrpc":"2.0","method":"session/cancel"}"#);
        pending.sent(br#"{"jsonrpc":"2.0","id":9,"result":{}}"#);
        pending.sent(b"not json");
        pending.sent(br#"{"jsonrpc":"2.0","id":7,"method":null}"#);
        pending.sent(br#"[1,"initialize"]"#);
        assert_eq!(pending.count(), 3);
        // The listener's own requests and events are not replies.
        pending.answered(br#"{"jsonrpc":"2.0","id":1,"method":"session/request_permission"}"#);
        pending.answered(br#"{"jsonrpc":"2.0","method":"session/update"}"#);
        pending.answered(br#"{"jsonrpc":"2.0","id":null,"error":{}}"#);
        assert_eq!(pending.count(), 3);
        pending.answered(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
        pending.answered(br#"{"jsonrpc":"2.0","id":"a","error":{}}"#);
        assert_eq!(pending.count(), 1);
        pending.answered(br#"{"jsonrpc":"2.0","id":"a","result":{}}"#);
        pending.answered(br#"{"jsonrpc":"2.0","id":"a","result":{}}"#);
        assert_eq!(pending.count(), 0);
        // A repeated key keeps its last value, as for the listener.
        pending.sent(br#"{"jsonrpc":"2.0","id":1,"id":2,"method":"x"}"#);
        pending.answered(br#"{"jsonrpc":"2.0","id":2,"result":{}}"#);
        assert_eq!(pending.count(), 0);
    }
}
