//! The `fs.write` capability (M4): uploads, quick edits, folders, rename,
//! copy and move within the node, trash, restore and purge.
//!
//! Every request is wrapped in [`AgentRequest::Write`](super::AgentRequest::Write)
//! (`{"op":"write","write_op":"mkdir","path":"/srv/data/new"}`) and answered
//! with [`AgentResponse::Write`](super::AgentResponse::Write)
//! (`{"kind":"write","write_kind":"done","entry":{...}}`).
//!
//! # Rules the agent enforces itself
//!
//! The hub isn't trusted. For every path it will create, change or remove
//! (including the source of a move, rename or trash) the agent checks its
//! configured read-only paths against both the path as given and the path
//! with symlinks in its parent folders resolved, using the OS's case rules,
//! and refuses with `read_only_path`. Names Keepnet reserves
//! ([`crate::names::is_internal_name`]) can't be created or targeted
//! directly. Nothing is ever overwritten implicitly: see [`ConflictMode`].
//!
//! # Bytes
//!
//! Upload and edit bytes never travel over the WebSocket. The hub registers
//! the bytes under a transfer id and the agent fetches them with
//! `GET` [`crate::routes::AGENT_PULL`] (its credential as the bearer token).
//! The response body is exactly `length` bytes; a shorter body is an error.
//!
//! # Long operations
//!
//! While a request runs (a chunk arriving, a copy, deleting a big tree) the
//! agent sends [`WriteResponse::Progress`] frames with `more: true` at least
//! every [`WRITE_KEEPALIVE_SECS`], so the hub's per-frame timeout doesn't
//! fire. The last frame (`more: false`) carries the result or the error.
//! Cancelling the request stops the work and removes partial results.

use crate::api::{ConflictMode, TrashItem};
use crate::fs::FileEntry;
use serde::{Deserialize, Serialize};

/// Capability string for every operation in this module.
pub const CAP_FS_WRITE: &str = "fs.write";
/// See the module docs: the agent sends progress at least this often.
pub const WRITE_KEEPALIVE_SECS: u64 = 10;
/// File inside each trash entry folder that records where the item came
/// from (JSON, [`TrashMeta`]).
pub const TRASH_META_FILE: &str = "keepnet-trash.json";

/// Upload ids are made by the hub: 16..=64 characters from `[A-Za-z0-9_-]`.
/// The partial file is `<target folder>/.keepnet-partial-<upload id>`.
pub fn valid_upload_id(id: &str) -> bool {
    (16..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The size and mtime a quick edit was based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileBaseline {
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ms: Option<i64>,
}

/// Whether [`WriteRequest::Transfer`] copies or moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOp {
    Copy,
    Move,
}

/// Hub -> agent write requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "write_op", rename_all = "snake_case")]
pub enum WriteRequest {
    /// Prepare an upload to `path` (the final target). Creates missing
    /// parent folders, then creates the partial file (or reopens it, to
    /// resume). Answered with [`WriteResponse::UploadState`]; or with
    /// [`WriteResponse::Conflict`] / [`WriteResponse::Skipped`] (nothing
    /// created) when `path` exists and `conflict` is `ask` / `skip`.
    /// `replace` and `keep_both` are applied at finish.
    UploadOpen {
        upload_id: String,
        path: String,
        size: u64,
        conflict: ConflictMode,
    },
    /// Fetch `length` bytes from the pull URL for `transfer_id` and write
    /// them at `offset` of the partial file, then fsync. `offset` must be
    /// the partial file's current length (`range_not_satisfiable`
    /// otherwise; the hub keeps chunks within the upload's size). Answered
    /// with [`WriteResponse::UploadState`] (the new length). If the bytes
    /// stop early, what arrived stays (fsynced) and the request fails; the
    /// next chunk resumes from the partial's length.
    UploadChunk {
        upload_id: String,
        path: String,
        transfer_id: String,
        offset: u64,
        length: u64,
    },
    /// The partial file's current length: [`WriteResponse::UploadState`].
    /// `not_found` when there is no partial for this upload.
    UploadStatus { upload_id: String, path: String },
    /// The partial must be exactly `size` bytes. Applies `conflict` to
    /// `path` (`replace`: trash the existing item; `keep_both`: first free
    /// numbered name), sets `mtime_ms`, fsyncs and renames the partial into
    /// place without overwriting anything. Answered with
    /// [`WriteResponse::Done`], or [`WriteResponse::Conflict`] /
    /// [`WriteResponse::Skipped`] (the partial stays for `conflict` and is
    /// removed for `skip`).
    UploadFinish {
        upload_id: String,
        path: String,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
        conflict: ConflictMode,
    },
    /// Remove the partial file (fine if it's already gone): [`WriteResponse::Ack`].
    UploadAbort { upload_id: String, path: String },
    /// Replace (or create) a whole file with `length` bytes pulled from
    /// `transfer_id`: quick text edits. With `expect`, the file must
    /// currently match it (`stale` otherwise), checked again just before the
    /// atomic rename. The file keeps its permissions. [`WriteResponse::Done`].
    WriteFile {
        path: String,
        transfer_id: String,
        length: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<FileBaseline>,
    },
    /// Create one folder (the parent must exist). `conflict` error when the
    /// name is taken. [`WriteResponse::Done`].
    Mkdir { path: String },
    /// Rename in place. `conflict` error when `new_name` is taken by a
    /// different entry (a case-only rename of the same entry is fine).
    /// [`WriteResponse::Done`].
    Rename { path: String, new_name: String },
    /// Copy or move `source` into `dest_dir`, keeping its name subject to
    /// `conflict`. Copies use reflink / clonefile / block cloning where the
    /// filesystem supports it and a plain copy otherwise, go through a
    /// partial name and keep modification times. A move is a rename when
    /// source and destination share a filesystem; otherwise a copy, then
    /// the source is removed. [`WriteResponse::Done`], `Conflict` or
    /// `Skipped`.
    Transfer {
        transfer_op: TransferOp,
        source: String,
        dest_dir: String,
        conflict: ConflictMode,
    },
    /// Move an item to the trash on its own filesystem:
    /// [`WriteResponse::Trashed`], or the error `cannot_trash`.
    Trash { path: String },
    /// Delete permanently (folders recursively). [`WriteResponse::Ack`].
    Delete { path: String },
    /// Every item in every trash folder the agent knows:
    /// [`WriteResponse::TrashItems`].
    TrashList,
    /// Put a trashed item back (`id` is [`TrashItem::id`]).
    /// [`WriteResponse::Done`] with the restored entry.
    Restore { id: String },
    /// Delete one trashed item permanently. [`WriteResponse::Ack`].
    Purge { id: String },
    /// Delete every trashed item deleted more than `max_age_ms` ago, by the
    /// agent's own clock (the hub's clock may differ). Items stamped in the
    /// future (the clock went back) are kept. [`WriteResponse::Purged`].
    PurgeExpired { max_age_ms: i64 },
    /// Delete everything in every trash folder. [`WriteResponse::Purged`].
    EmptyTrash,
}

/// Agent -> hub results of [`WriteRequest`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "write_kind", rename_all = "snake_case")]
pub enum WriteResponse {
    /// Still working (sent with `more: true`). Byte counts when they make
    /// sense for the operation, zero otherwise.
    Progress {
        bytes_done: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_total: Option<u64>,
    },
    /// The partial upload holds `offset` bytes, fsynced.
    UploadState {
        offset: u64,
    },
    /// Finished; `entry` is the result as it is on disk now.
    Done {
        entry: FileEntry,
    },
    /// The destination name is taken and the mode was `ask`.
    Conflict {
        existing: FileEntry,
    },
    /// The destination name is taken and the mode was `skip`.
    Skipped {
        existing: FileEntry,
    },
    Trashed {
        item: TrashItem,
    },
    TrashItems {
        items: Vec<TrashItem>,
        /// Trash folders that exist but couldn't be read, with the reason.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unreadable: Vec<String>,
    },
    Purged {
        count: u64,
    },
    Ack,
}

/// What the agent writes to [`TRASH_META_FILE`] in each trash entry folder.
/// The trashed item sits next to it under its original name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashMeta {
    /// Format version, currently 1.
    pub version: u32,
    pub original_path: String,
    pub name: String,
    pub deleted_at_ms: i64,
    pub kind: crate::fs::EntryKind,
    #[serde(default)]
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AgentRequest, AgentResponse};

    #[test]
    fn wire_shapes() {
        let r = AgentRequest::Write(WriteRequest::Mkdir {
            path: "/srv/data/new".into(),
        });
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"op":"write","write_op":"mkdir","path":"/srv/data/new"}"#
        );
        let r = AgentRequest::Write(WriteRequest::Transfer {
            transfer_op: TransferOp::Move,
            source: "/a".into(),
            dest_dir: "/b".into(),
            conflict: ConflictMode::KeepBoth,
        });
        let s = serde_json::to_string(&r).unwrap();
        assert!(
            s.contains(r#""transfer_op":"move""#) && s.contains(r#""conflict":"keep_both""#),
            "{s}"
        );
        assert_eq!(serde_json::from_str::<AgentRequest>(&s).unwrap(), r);
        let a = AgentResponse::Write(WriteResponse::Purged { count: 3 });
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            r#"{"kind":"write","write_kind":"purged","count":3}"#
        );
        assert_eq!(r.capability(), CAP_FS_WRITE);
    }

    #[test]
    fn upload_ids() {
        assert!(valid_upload_id("abcdefghijklmnop"));
        assert!(valid_upload_id("A-b_c0123456789xyz"));
        assert!(!valid_upload_id("short"));
        assert!(!valid_upload_id("abcdefghijklmnop/../x"));
        assert!(!valid_upload_id(&"a".repeat(65)));
    }
}
