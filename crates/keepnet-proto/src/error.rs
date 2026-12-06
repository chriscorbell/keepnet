//! Error codes shared by the agent protocol and the hub HTTP API.

use serde::{Deserialize, Serialize};

/// A machine-readable error code. Unknown codes from a newer peer decode as
/// [`ErrorCode::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Request was malformed (bad path, bad JSON, bad parameter).
    InvalidRequest,
    /// Not signed in, or the session expired.
    Unauthorized,
    /// Signed in, but not allowed (also: agent credential revoked).
    Forbidden,
    /// A mutating request lacked the CSRF header.
    CsrfRequired,
    /// Too many attempts; see `retry_after_ms`.
    RateLimited,
    /// First-run setup hasn't happened yet.
    SetupRequired,
    /// First-run setup already happened.
    AlreadySetUp,
    /// Join token unknown, used or expired.
    InvalidToken,
    /// The named node doesn't exist.
    NodeNotFound,
    /// The node exists but its agent isn't connected.
    NodeOffline,
    /// The file or folder doesn't exist.
    NotFound,
    /// The OS refused access.
    PermissionDenied,
    /// Expected a folder, found something else.
    NotADirectory,
    /// Expected a file, found a folder.
    IsADirectory,
    /// Name already taken.
    Conflict,
    /// Path is marked read-only in the agent config.
    ReadOnlyPath,
    /// Disk full.
    NoSpace,
    /// Range not satisfiable (also: an upload chunk at the wrong offset).
    RangeNotSatisfiable,
    /// The file changed on disk since the client read it (quick edits).
    Stale,
    /// The item has no trash on its filesystem (no writable volume root or
    /// home folder there); deleting it would be permanent.
    CannotTrash,
    /// A copy between nodes arrived with a different BLAKE3 hash than the
    /// source has (M5). The bad copy was discarded.
    HashMismatch,
    /// The peer doesn't support this operation (or protocol version).
    Unsupported,
    /// The agent didn't answer in time.
    Timeout,
    /// The request was cancelled.
    Cancelled,
    /// Any other I/O error.
    Io,
    /// A bug or unexpected state.
    Internal,
    /// A code this build doesn't know.
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

impl ErrorCode {
    /// The HTTP status the hub uses for this code.
    pub fn http_status(self) -> u16 {
        match self {
            ErrorCode::InvalidRequest | ErrorCode::NotADirectory | ErrorCode::IsADirectory => 400,
            ErrorCode::Unauthorized | ErrorCode::InvalidToken => 401,
            ErrorCode::Forbidden
            | ErrorCode::CsrfRequired
            | ErrorCode::PermissionDenied
            | ErrorCode::ReadOnlyPath => 403,
            ErrorCode::NodeNotFound | ErrorCode::NotFound => 404,
            ErrorCode::Conflict | ErrorCode::AlreadySetUp | ErrorCode::CannotTrash => 409,
            ErrorCode::Stale => 412,
            ErrorCode::SetupRequired => 428,
            ErrorCode::RangeNotSatisfiable => 416,
            ErrorCode::RateLimited => 429,
            ErrorCode::Unsupported => 501,
            ErrorCode::NodeOffline => 503,
            ErrorCode::NoSpace => 507,
            ErrorCode::Timeout => 504,
            ErrorCode::Cancelled => 499,
            ErrorCode::Io | ErrorCode::Internal | ErrorCode::HashMismatch | ErrorCode::Unknown => {
                500
            }
        }
    }
}

/// An error with a code and a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    /// For [`ErrorCode::RateLimited`]: how long to wait before retrying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub retry_after_ms: Option<u64>,
}

impl ErrorBody {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after_ms: None,
        }
    }
}

impl std::fmt::Display for ErrorBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ErrorBody {}
