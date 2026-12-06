//! The `hash` capability (M5): BLAKE3 hashing, and the source side of
//! verified copies between nodes.
//!
//! An agent that advertises [`CAP_HASH`] answers
//! [`AgentRequest::Hash`](super::AgentRequest::Hash) and
//! [`AgentRequest::Tree`](super::AgentRequest::Tree). An agent that
//! advertises both `hash` and `fs.write` also takes the `receive_*` write
//! requests ([`super::write::WriteRequest::ReceiveOpen`] and friends), the
//! destination side of a copy.
//!
//! # A copy between nodes, one file
//!
//! The hub pipes bytes from the source agent to the destination agent and
//! never holds a whole file:
//!
//! 1. Source: [`HashRequest::Read`] from `offset`. The agent first hashes
//!    the file's first `offset` bytes from disk (only when resuming), then
//!    answers [`HashResponse::Started`] and POSTs bytes `offset..size` to
//!    `routes::AGENT_TRANSFER`, hashing them as it reads. Once the hub has
//!    taken every byte it answers [`HashResponse::Digest`]: the BLAKE3 of the
//!    whole file.
//! 2. Destination: `receive_chunk` from the same `offset`. The agent hashes
//!    the first `offset` bytes of its partial file from disk (only when
//!    resuming), then pulls the bytes from `routes::AGENT_PULL`, appending
//!    and hashing them, fsyncs, and answers `receive_hashed`: the BLAKE3 of
//!    the whole partial.
//! 3. The hub accepts the file only when both digests are equal. Because
//!    each side rehashes what it already has on every resume, the digests
//!    always cover the whole file, however often the copy was interrupted.
//!
//! Digests are lowercase hex, 64 characters ([`valid_digest`]).

use super::write::FileBaseline;
use crate::error::ErrorBody;
use crate::fs::EntryKind;
use serde::{Deserialize, Serialize};

/// Capability string for [`HashRequest`], [`super::AgentRequest::Tree`] and
/// (with `fs.write`) the `receive_*` write requests.
pub const CAP_HASH: &str = "hash";
/// The algorithm every digest in the protocol uses.
pub const HASH_ALGORITHM: &str = "blake3";
/// Most entries in one [`super::AgentResponse::Tree`] frame.
pub const TREE_CHUNK_ENTRIES: usize = 2000;

/// True for a lowercase hex BLAKE3 digest (64 characters).
pub fn valid_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Hub -> agent hash requests (`{"op":"hash","hash_op":"file",...}`).
///
/// Both run until done or cancelled, sending [`HashResponse::Progress`]
/// frames (`more: true`) at least every
/// [`super::write::WRITE_KEEPALIVE_SECS`] / 2 seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "hash_op", rename_all = "snake_case")]
pub enum HashRequest {
    /// BLAKE3 of a regular file (following a final symlink, like `stat`):
    /// its first `length` bytes, or all of it when `None`. Answered with
    /// [`HashResponse::Digest`]. With `expect`, the file must have that size
    /// and mtime when opened and still have it after the last byte, or the
    /// request fails with `stale`. Reading more than the file holds fails
    /// with `range_not_satisfiable`.
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        length: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<FileBaseline>,
    },
    /// The source side of a verified copy (see the module docs). Only
    /// regular files; a symlink as `path` itself fails with
    /// `invalid_request` (links aren't copied between nodes).
    ///
    /// Frames: `Progress` while hashing the first `offset` bytes, then
    /// `Started` (`more: true`), then `Progress` while sending, then
    /// `Digest` (`more: false`) after the hub answered the POST with 204.
    /// The POST body is exactly `size - offset` bytes (`Started.length`); a
    /// file of `offset` bytes sends no POST at all. A 410 from the hub ends
    /// the request with `cancelled`.
    ///
    /// With `expect`, the file must have that size and mtime when opened
    /// (`stale` otherwise), and it is checked again after the last byte: a
    /// file that changed while it was read fails with `stale`, so a copy
    /// never verifies against a moving target. `offset` past the end fails
    /// with `range_not_satisfiable`.
    Read {
        transfer_id: String,
        path: String,
        offset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<FileBaseline>,
    },
}

/// Agent -> hub answers to [`HashRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "hash_kind", rename_all = "snake_case")]
pub enum HashResponse {
    /// Still working (`more: true`). `bytes_done` counts bytes hashed so far
    /// (for `read`: the prefix, then the prefix plus the bytes sent).
    Progress {
        bytes_done: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_total: Option<u64>,
    },
    /// `read` only (`more: true`): the prefix is hashed and the POST is
    /// starting. `size` is the whole file, `length` the bytes the POST will
    /// carry (`size - offset`).
    Started {
        size: u64,
        length: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
        /// Unix permission bits (`st_mode & 0o7777`); `None` on Windows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
    },
    /// The result (`more: false`): BLAKE3 of the first `size` bytes, as
    /// lowercase hex.
    Digest {
        blake3: String,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
    },
}

/// One entry of a [`super::AgentRequest::Tree`] walk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntry {
    /// `/`-separated path below the walked item; `""` is the item itself.
    pub rel: String,
    /// `file`, `dir`, or `other` (special files). Symlinks report
    /// `is_symlink` and the kind of the link itself is `other`: links are
    /// never followed below the item.
    pub kind: EntryKind,
    /// Bytes for files, 0 otherwise.
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ms: Option<i64>,
    /// Unix permission bits (`st_mode & 0o7777`); `None` on Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_symlink: bool,
    /// Set on a folder that couldn't be listed (its children are missing
    /// from the walk) or an entry that couldn't be stat'ed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AgentRequest, AgentResponse};

    #[test]
    fn wire_shapes() {
        let r = AgentRequest::Hash(HashRequest::Read {
            transfer_id: "t1".into(),
            path: "/srv/data/a.bin".into(),
            offset: 5,
            expect: Some(FileBaseline {
                size: 10,
                mtime_ms: Some(7),
            }),
        });
        let s = serde_json::to_string(&r).unwrap();
        assert!(
            s.starts_with(r#"{"op":"hash","hash_op":"read","transfer_id":"t1""#),
            "{s}"
        );
        assert_eq!(serde_json::from_str::<AgentRequest>(&s).unwrap(), r);
        assert_eq!(r.capability(), CAP_HASH);

        let t = AgentRequest::Tree {
            path: "/srv/data".into(),
        };
        assert_eq!(
            serde_json::to_string(&t).unwrap(),
            r#"{"op":"tree","path":"/srv/data"}"#
        );
        assert_eq!(t.capability(), CAP_HASH);

        let a = AgentResponse::Hash(HashResponse::Digest {
            blake3: "ab".repeat(32),
            size: 3,
            mtime_ms: None,
        });
        let s = serde_json::to_string(&a).unwrap();
        assert!(
            s.starts_with(r#"{"kind":"hash","hash_kind":"digest""#),
            "{s}"
        );
        assert_eq!(serde_json::from_str::<AgentResponse>(&s).unwrap(), a);

        let e = TreeEntry {
            rel: "a/b.txt".into(),
            kind: EntryKind::File,
            size: 3,
            mtime_ms: Some(1),
            mode: Some(0o644),
            is_symlink: false,
            error: None,
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"rel":"a/b.txt","kind":"file","size":3,"mtime_ms":1,"mode":420}"#
        );
    }

    #[test]
    fn digests() {
        assert!(valid_digest(&"0f".repeat(32)));
        assert!(!valid_digest(&"0F".repeat(32)));
        assert!(!valid_digest("abc"));
    }
}
