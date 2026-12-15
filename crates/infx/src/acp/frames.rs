//! Newline-delimited JSON-RPC framing for one attachment.
use crate::{
    Error, Events, Result,
    runtime::{MAX_FRAME, MAX_OUTPUT_FRAME},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, watch},
};

/// Reads a bounded frame without allocating an unbounded `read_line` buffer.
/// A last frame without its newline still counts, as clients such as
/// `printf` send it.
pub(super) async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Value>> {
    let mut data = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if data.iter().all(u8::is_ascii_whitespace) {
                Ok(None)
            } else {
                Ok(Some(serde_json::from_slice(&data)?))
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

/// Writes public events and this peer's frames until an error, or until
/// `finishing` turns true and nothing for the peer is left to write.
///
/// Events go first: fx sends a turn's updates before the reply that ends
/// it, so the peer reads them in that order too.
pub(super) async fn write_frames(
    mut write: impl AsyncWrite + Unpin,
    mut outgoing: mpsc::Receiver<Value>,
    mut events: Events,
    mut finishing: watch::Receiver<bool>,
) -> Result<()> {
    loop {
        let message = tokio::select! {
            biased;
            event = events.recv() => {
                let event = event?;
                json!({"jsonrpc":"2.0","method":event.method,"params":event.params})
            }
            message = outgoing.recv() => message.ok_or(Error::Closed)?,
            _ = finishing.wait_for(|done| *done) => return Ok(()),
        };
        let mut bytes = serde_json::to_vec(&message)?;
        if bytes.len() > MAX_OUTPUT_FRAME {
            return Err(Error::Invalid("ACP output exceeds 64 MiB".into()));
        }
        bytes.push(b'\n');
        write.write_all(&bytes).await?;
        write.flush().await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_end_at_newlines_or_the_end_of_input() {
        let mut input: &[u8] = b"{\"id\":1}\n\n  \n{\"id\":2}";
        assert_eq!(read_frame(&mut input).await.unwrap().unwrap()["id"], 1);
        assert_eq!(read_frame(&mut input).await.unwrap().unwrap()["id"], 2);
        assert!(read_frame(&mut input).await.unwrap().is_none());
        let mut blank: &[u8] = b"\n  ";
        assert!(read_frame(&mut blank).await.unwrap().is_none());
        let mut cut: &[u8] = b"{\"id\":";
        assert!(read_frame(&mut cut).await.is_err());
    }
}
