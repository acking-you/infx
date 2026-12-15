//! The stdio side of `infx acp --connect`: one ACP client on stdin/stdout,
//! forwarded to a running listener.
use super::auth;
use crate::{Error, Result};
use std::net::SocketAddr;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Stdin, Stdout},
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
/// token, a listener already serving its most connections, and a listener
/// that closes the connection before stdin ends are errors.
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
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let replies = deliver(read, &mut stdout);
    tokio::pin!(replies);
    // Requests first: once stdin has ended, the listener closing is normal,
    // even in the same poll.
    let ended = tokio::select! {
        biased;
        result = forward(&mut stdin, &mut write) => Ended::Requests(result),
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
        Ended::Requests(result) => replies.await.and(result),
    }
}

/// Copies the listener's output to stdout, after checking that its first
/// line is not a refusal of the connection.
async fn deliver(read: OwnedReadHalf, stdout: &mut Stdout) -> Result<()> {
    let mut read = BufReader::new(read);
    let mut first = Vec::new();
    read.read_until(b'\n', &mut first).await?;
    if let Some(message) = auth::refusal(&first) {
        return Err(Error::Invalid(format!(
            "the listener refused the connection: {message}"
        )));
    }
    stdout.write_all(&first).await?;
    tokio::io::copy_buf(&mut read, stdout).await?;
    stdout.flush().await?;
    Ok(())
}

/// Copies requests to the listener, then half-closes the connection, also
/// when reading stdin fails, so the listener does not wait for more.
async fn forward(stdin: &mut Stdin, write: &mut OwnedWriteHalf) -> Result<()> {
    let copied = tokio::io::copy(stdin, write).await;
    let closed = write.shutdown().await;
    copied?;
    closed?;
    Ok(())
}
