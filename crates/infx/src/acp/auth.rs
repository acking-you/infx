//! The listener's shared secret. A client proves it may control the harness
//! by sending the token in its first line; anything else closes the
//! connection before ACP starts.
//!
//! The first line is a JSON-RPC notification:
//! `{"jsonrpc":"2.0","method":"infx/authenticate","params":{"token":"..."}}`.
use crate::{Error, Result};
use serde_json::{Value, json};
use std::{fmt::Write as _, path::Path};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// The notification that carries the token.
pub(super) const METHOD: &str = "infx/authenticate";
/// What a client whose first line is not the right token reads before the
/// connection closes.
pub(super) const REFUSAL: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32001,\"message\":\"the listener token is missing or wrong\"}}\n";
/// The message of `line` when it is one of the listener's refusals: a
/// JSON-RPC error with a `null` ID and a refusal code.
pub(super) fn refusal(line: &[u8]) -> Option<String> {
    let message: Value = serde_json::from_slice(line).ok()?;
    let code = message["error"]["code"].as_i64()?;
    let refused = message.get("id") == Some(&Value::Null) && matches!(code, -32002..=-32001);
    refused.then(|| {
        message["error"]["message"]
            .as_str()
            .unwrap_or("refused")
            .to_owned()
    })
}

/// What an authenticated client reads when the listener already serves
/// its most connections, before the connection closes.
pub(super) const BUSY: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32002,\"message\":\"the listener is serving too many connections\"}}\n";
/// The longest first line a client may send. Unauthenticated peers do not
/// get the 8 MiB ACP frame budget.
const MAX_LINE: usize = 1024;
/// Random bytes in a token, written as twice as many hex digits.
const TOKEN_BYTES: usize = 32;

/// A fresh token from the operating system's random source.
pub(super) fn new_token() -> Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| {
        Error::Io(std::io::Error::other(format!(
            "cannot generate a listener token: {error}"
        )))
    })?;
    Ok(bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    }))
}

/// The line a client sends first, newline included.
pub(super) fn handshake(token: &str) -> Vec<u8> {
    let mut line = json!({"jsonrpc":"2.0","method":METHOD,"params":{"token":token}}).to_string();
    line.push('\n');
    line.into_bytes()
}

/// Whether `line` is the handshake for `token`.
pub(super) fn accepts(line: &[u8], token: &str) -> bool {
    let Ok(message) = serde_json::from_slice::<Value>(line) else {
        return false;
    };
    if message["jsonrpc"] != "2.0" || message["method"] != METHOD || message.get("id").is_some() {
        return false;
    }
    message["params"]["token"]
        .as_str()
        .is_some_and(|sent| same(sent.as_bytes(), token.as_bytes()))
}

/// Compares without stopping at the first difference, so timing does not
/// reveal how much of a guess was right.
fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

/// A connection's first line, as far as the handshake reads it.
pub(super) enum First {
    /// The line with its newline; a line cut short by the end of input is
    /// returned as it is.
    Line(Vec<u8>),
    /// The line is longer than [`MAX_LINE`] bytes.
    TooLong,
    /// The input ended before any byte.
    Ended,
}

/// Reads the first line, up to [`MAX_LINE`] bytes.
pub(super) async fn read_line(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<First> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                First::Ended
            } else {
                First::Line(line)
            });
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(available.len(), |index| index + 1);
        // The newline does not count toward the limit.
        if line.len() + count > MAX_LINE + usize::from(end.is_some()) {
            return Ok(First::TooLong);
        }
        line.extend_from_slice(&available[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(First::Line(line));
        }
    }
}

/// Writes `token` to a new file that only the current user can read.
/// An existing file at `path` is replaced; a symbolic link there is
/// removed, never followed.
pub(super) fn write_token_file(path: &Path, token: &str) -> Result<()> {
    write_private(path, token).map_err(|error| in_file(path, error))
}

/// Names the token file in an error about it.
fn in_file(path: &Path, error: std::io::Error) -> Error {
    let message = format!("token file {}: {error}", path.display());
    Error::Io(std::io::Error::new(error.kind(), message))
}

/// Writes the token to a new sibling file only the owner can read, then
/// renames it over `path`, so a reader sees the old token or the whole new
/// one, never an empty or partial file. The rename replaces a link at `path`
/// rather than writing through it.
fn write_private(path: &Path, token: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (candidate, mut file) = loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let candidate = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
        match create_private(&candidate) {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = fill(&mut file, token).and_then(|()| {
        drop(file);
        rename(&candidate, path)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&candidate);
    }
    written
}

/// Renames `from` over `to`. On Windows a scanner or indexer can hold a
/// file just written for a moment, so a refused rename is tried again.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            // ERROR_SHARING_VIOLATION (32) is not mapped to an error kind.
            Err(error)
                if cfg!(windows)
                    && (error.kind() == std::io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(32))
                    && tries < 10 =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn fill(file: &mut std::fs::File, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()
}

/// Reads a token written by [`write_token_file`], or by hand.
pub(super) fn read_token_file(path: &Path) -> Result<String> {
    let token = std::fs::read_to_string(path).map_err(|error| in_file(path, error))?;
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err(Error::Invalid(format!("{} holds no token", path.display())));
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_are_one_json_rpc_error_each() {
        assert!(refusal(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
        assert!(refusal(br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32001}}"#).is_none());
        assert!(refusal(b"not json").is_none());
        for (line, code) in [(REFUSAL, -32001), (BUSY, -32002)] {
            assert!(refusal(line).is_some());
            assert_eq!(line.iter().filter(|byte| **byte == b'\n').count(), 1);
            let refusal: Value = serde_json::from_slice(line).unwrap();
            assert_eq!(refusal["id"], Value::Null);
            assert_eq!(refusal["error"]["code"], code);
        }
    }

    #[test]
    fn tokens_are_long_hex_and_differ() {
        let first = new_token().unwrap();
        assert_eq!(first.len(), TOKEN_BYTES * 2);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, new_token().unwrap());
    }

    #[test]
    fn only_the_right_handshake_is_accepted() {
        let token = new_token().unwrap();
        assert!(accepts(&handshake(&token), &token));
        assert!(!accepts(&handshake("wrong"), &token));
        assert!(!accepts(&handshake(&token[1..]), &token));
        assert!(!accepts(&handshake(""), &token));
        assert!(!accepts(b"not json\n", &token));
        let request = json!({"jsonrpc":"2.0","id":1,"method":METHOD,"params":{"token":token}});
        assert!(!accepts(request.to_string().as_bytes(), &token));
        let other = json!({"jsonrpc":"2.0","method":"initialize","params":{"token":token}});
        assert!(!accepts(other.to_string().as_bytes(), &token));
        let number = json!({"jsonrpc":"2.0","method":METHOD,"params":{"token":7}});
        assert!(!accepts(number.to_string().as_bytes(), &token));
    }

    #[tokio::test]
    async fn the_first_line_is_bounded() {
        let line = |first| match first {
            First::Line(line) => Some(line),
            _ => None,
        };
        let mut short: &[u8] = b"line\nrest";
        let first = read_line(&mut short).await.unwrap();
        assert_eq!(line(first).unwrap(), b"line\n");
        assert_eq!(short, b"rest");
        let mut longest = vec![b'x'; MAX_LINE];
        longest.push(b'\n');
        let first = read_line(&mut longest.as_slice()).await.unwrap();
        assert_eq!(line(first).unwrap().len(), MAX_LINE + 1);
        let long = vec![b'x'; MAX_LINE + 1];
        let first = read_line(&mut long.as_slice()).await.unwrap();
        assert!(matches!(first, First::TooLong));
        let first = read_line(&mut &b""[..]).await.unwrap();
        assert!(matches!(first, First::Ended));
        let first = read_line(&mut &b"no newline"[..]).await.unwrap();
        assert_eq!(line(first).unwrap(), b"no newline");
    }

    #[test]
    fn a_token_file_is_private_and_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("acp.token");
        std::fs::write(&path, "old").unwrap();
        write_token_file(&path, "new-token").unwrap();
        assert_eq!(read_token_file(&path).unwrap(), "new-token");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let names: Vec<_> = std::fs::read_dir(directory.path()).unwrap().collect();
        assert_eq!(names.len(), 1, "the temporary file was left behind");
        #[cfg(unix)]
        {
            let target = directory.path().join("target");
            std::fs::write(&target, "kept").unwrap();
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            write_token_file(&path, "linked").unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
            assert!(!std::fs::symlink_metadata(&path).unwrap().is_symlink());
            std::fs::remove_file(&target).unwrap();
        }
        std::fs::write(&path, "\n").unwrap();
        assert!(read_token_file(&path).is_err());
    }
}
