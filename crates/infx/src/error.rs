use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[error("{message} (RPC {code})")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Errors from the harness. New variants may be added in a minor release.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The native engine failed to load, start, or take a frame.
    #[error(transparent)]
    Native(#[from] infx_sys::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// fx, or an ACP peer, answered with a JSON-RPC error.
    #[error(transparent)]
    Rpc(#[from] RpcError),
    /// The harness was shut down, or its engine stopped.
    #[error("harness is closed")]
    Closed,
    /// A request or reply was malformed or not allowed: bad arguments from
    /// the caller, or an engine reply infx could not use.
    #[error("{0}")]
    Invalid(String),
    /// Too many requests wait at once; try again later.
    #[error("request capacity exceeded")]
    Busy,
    /// Another turn runs on this harness, which runs one root turn at a
    /// time; or a dropped turn did not end within 30 seconds.
    #[error("another turn is running on this harness")]
    TurnActive,
    /// An event subscriber fell behind and missed this many events.
    #[error("event subscriber missed {0} events")]
    Lagged(u64),
    /// A request, or a host callback, did not finish in time.
    #[error("request timed out")]
    Timeout,
}

impl Error {
    pub(crate) fn rpc(self) -> RpcError {
        match self {
            Self::Rpc(error) => error,
            Self::Invalid(message) => RpcError {
                code: -32602,
                message,
                data: None,
            },
            error => RpcError {
                code: -32603,
                message: error.to_string(),
                data: None,
            },
        }
    }
}
