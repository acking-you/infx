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
            // The bound counts every byte, as the bridge's does.
            return if data.len() > MAX_FRAME {
                Err(too_long())
            } else if data.iter().all(u8::is_ascii_whitespace) {
                Ok(None)
            } else {
                Ok(Some(serde_json::from_slice(&data)?))
            };
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(available.len(), |index| index + 1);
        if data.len() + count > MAX_FRAME + 1 {
            return Err(too_long());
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

fn too_long() -> Error {
    Error::Invalid("ACP frame exceeds 8 MiB".into())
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

    #[tokio::test]
    async fn a_frame_holds_8_mib_with_or_without_its_newline() {
        // A string frame of an exact length.
        let frame = |length: usize| {
            let mut frame = vec![b'"'; length];
            frame[1..length - 1].fill(b'x');
            frame
        };
        for ending in [&b"\n"[..], b""] {
            let mut fits = frame(MAX_FRAME);
            fits.extend_from_slice(ending);
            assert!(read_frame(&mut fits.as_slice()).await.unwrap().is_some());
            let mut over = frame(MAX_FRAME + 1);
            over.extend_from_slice(ending);
            assert!(read_frame(&mut over.as_slice()).await.is_err());
        }
        // Blank input is held to the same bound.
        let blank = vec![b' '; MAX_FRAME];
        assert!(read_frame(&mut blank.as_slice()).await.unwrap().is_none());
        let blank = vec![b' '; MAX_FRAME + 1];
        assert!(read_frame(&mut blank.as_slice()).await.is_err());
    }
}
