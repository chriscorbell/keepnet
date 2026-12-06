//! Which errors a transfer retries, which end a file, and how long to wait.

use keepnet_proto::{ErrorBody, ErrorCode};
use std::time::Duration;

/// Consecutive failures of the same file after which it fails for good.
pub const MAX_FILE_FAILURES: usize = 6;
/// Times a file may be found changed at the source and started over before
/// it fails with `stale`.
pub const MAX_STALE_RESTARTS: usize = 3;

/// What to do about an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// A node is offline or its connection broke: wait for it, no limit.
    Offline,
    /// Try again after a pause, a few times.
    Transient,
    /// The file (or item) can't be copied.
    Permanent,
}

pub fn classify(e: &ErrorBody) -> Class {
    match e.code {
        ErrorCode::NodeOffline => Class::Offline,
        ErrorCode::Timeout | ErrorCode::Io | ErrorCode::Cancelled | ErrorCode::Internal => {
            Class::Transient
        }
        _ => Class::Permanent,
    }
}

/// Errors that end the whole item, not just one file of it: there is no point
/// trying the other files.
pub fn ends_item(e: &ErrorBody) -> bool {
    e.code == ErrorCode::NoSpace
}

/// The pause before retry number `failures` (1-based) of the same file.
pub fn backoff(failures: usize) -> Duration {
    Duration::from_secs(match failures {
        0 | 1 => 2,
        2 => 5,
        3 => 15,
        4 => 30,
        _ => 60,
    })
}

/// How likely an error is the root cause when both ends of a copy fail at
/// about the same moment (one failing usually makes the other fail too).
pub fn specificity(e: &ErrorBody) -> u8 {
    match classify(e) {
        Class::Permanent => 3,
        Class::Offline => 2,
        Class::Transient => match e.code {
            ErrorCode::Timeout => 1,
            _ => 0,
        },
    }
}

/// The more telling of two errors (the first on a tie).
pub fn more_specific(a: ErrorBody, b: ErrorBody) -> ErrorBody {
    if specificity(&b) > specificity(&a) {
        b
    } else {
        a
    }
}

/// The error code as the audit log and the API spell it.
pub fn code_str(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "error".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(code: ErrorCode) -> ErrorBody {
        ErrorBody::new(code, "x")
    }

    #[test]
    fn classification_follows_the_contract() {
        assert_eq!(classify(&e(ErrorCode::NodeOffline)), Class::Offline);
        for code in [
            ErrorCode::Timeout,
            ErrorCode::Io,
            ErrorCode::Cancelled,
            ErrorCode::Internal,
        ] {
            assert_eq!(classify(&e(code)), Class::Transient, "{code:?}");
        }
        for code in [
            ErrorCode::PermissionDenied,
            ErrorCode::ReadOnlyPath,
            ErrorCode::NoSpace,
            ErrorCode::NotFound,
            ErrorCode::InvalidRequest,
            ErrorCode::IsADirectory,
            ErrorCode::NotADirectory,
            ErrorCode::HashMismatch,
            ErrorCode::Unsupported,
            ErrorCode::CannotTrash,
            ErrorCode::Stale,
            ErrorCode::Conflict,
        ] {
            assert_eq!(classify(&e(code)), Class::Permanent, "{code:?}");
        }
    }

    #[test]
    fn only_some_errors_end_the_whole_item() {
        assert!(ends_item(&e(ErrorCode::NoSpace)));
        assert!(!ends_item(&e(ErrorCode::ReadOnlyPath)));
        assert!(!ends_item(&e(ErrorCode::PermissionDenied)));
        assert!(!ends_item(&e(ErrorCode::NotFound)));
        assert!(!ends_item(&e(ErrorCode::HashMismatch)));
    }

    #[test]
    fn backoff_grows_then_levels_off() {
        let secs: Vec<u64> = (1..=7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [2, 5, 15, 30, 60, 60, 60]);
        assert_eq!(backoff(0).as_secs(), 2);
    }

    #[test]
    fn the_root_cause_wins_when_both_sides_fail() {
        let pick = |a, b| more_specific(e(a), e(b)).code;
        assert_eq!(pick(ErrorCode::Io, ErrorCode::NoSpace), ErrorCode::NoSpace);
        assert_eq!(pick(ErrorCode::NoSpace, ErrorCode::Io), ErrorCode::NoSpace);
        assert_eq!(
            pick(ErrorCode::Cancelled, ErrorCode::NodeOffline),
            ErrorCode::NodeOffline
        );
        assert_eq!(pick(ErrorCode::Io, ErrorCode::Timeout), ErrorCode::Timeout);
        // A tie keeps the first.
        assert_eq!(
            pick(ErrorCode::NotFound, ErrorCode::NoSpace),
            ErrorCode::NotFound
        );
    }

    #[test]
    fn codes_are_spelled_like_the_api() {
        assert_eq!(code_str(ErrorCode::HashMismatch), "hash_mismatch");
        assert_eq!(code_str(ErrorCode::NodeOffline), "node_offline");
    }
}
