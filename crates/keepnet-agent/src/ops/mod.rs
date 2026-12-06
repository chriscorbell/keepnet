//! Operations the hub can ask for. Each area lives in its own file so later
//! milestones add files instead of editing shared ones:
//! `write/` (M4), `hash.rs` (M5); the index lives in `crate::index` (M2).

pub mod details;
pub mod fs;
pub mod gate;
pub mod hash;
pub mod image;
pub mod read;
pub mod volumes;
pub mod write;

use keepnet_proto::{ErrorBody, ErrorCode};
use std::io::{self, ErrorKind};

/// Maps an I/O error to a protocol error. `what` names the thing being
/// accessed (a wire path) for the message.
pub fn io_error(err: &io::Error, what: &str) -> ErrorBody {
    let (code, text) = match err.kind() {
        ErrorKind::NotFound => (ErrorCode::NotFound, format!("not found: {what}")),
        ErrorKind::PermissionDenied => (
            ErrorCode::PermissionDenied,
            format!("permission denied: {what}"),
        ),
        ErrorKind::NotADirectory => (ErrorCode::NotADirectory, format!("not a folder: {what}")),
        ErrorKind::IsADirectory => (ErrorCode::IsADirectory, format!("is a folder: {what}")),
        ErrorKind::StorageFull => (ErrorCode::NoSpace, format!("disk full: {what}")),
        _ => (ErrorCode::Io, format!("{what}: {err}")),
    };
    ErrorBody::new(code, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_error_mapping() {
        let cases = [
            (ErrorKind::NotFound, ErrorCode::NotFound),
            (ErrorKind::PermissionDenied, ErrorCode::PermissionDenied),
            (ErrorKind::NotADirectory, ErrorCode::NotADirectory),
            (ErrorKind::IsADirectory, ErrorCode::IsADirectory),
            (ErrorKind::StorageFull, ErrorCode::NoSpace),
            (ErrorKind::TimedOut, ErrorCode::Io),
            (ErrorKind::Other, ErrorCode::Io),
        ];
        for (kind, code) in cases {
            let body = io_error(&io::Error::from(kind), "/x");
            assert_eq!(body.code, code, "{kind:?}");
            assert!(body.message.contains("/x"));
        }
    }
}
