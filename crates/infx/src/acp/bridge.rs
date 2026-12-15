//! The stdio side of `infx acp --connect`: one ACP client on stdin/stdout,
//! forwarded to a running listener.
use crate::{Error, Result};
use std::net::SocketAddr;
use tokio::net::TcpStream;

/// Connect an ACP stdio client to an already running INFX listener.
pub async fn bridge_stdio(address: SocketAddr) -> Result<()> {
    if !address.ip().is_loopback() {
        return Err(Error::Invalid("bridge target must be loopback".into()));
    }
    let socket = TcpStream::connect(address).await?;
    let (mut read, mut write) = socket.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    tokio::select! {
        result = tokio::io::copy(&mut stdin, &mut write) => { result?; },
        result = tokio::io::copy(&mut read, &mut stdout) => { result?; },
    }
    Ok(())
}
