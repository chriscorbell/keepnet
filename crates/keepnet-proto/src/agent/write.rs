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

    // --- Receiving a copy from another node (M5; needs `hash` too) ---------
    //
    // A copy between nodes is built in a hidden *stage* next to the final
    // target `path`: `<folder of path>/.keepnet-partial-<receive id>`, a file
    // for a file item and a folder for a folder item. `receive_id` follows
    // the upload id rules ([`valid_upload_id`]). Entries inside a folder
    // stage are named by `rel`, a `/`-separated path below the item whose
    // segments must be valid, non-internal names (`""` is the item itself).
    // Nothing touches the target's name until `receive_finish` renames the
    // complete stage into place, without overwriting anything. Every request
    // checks `path` with the write guard (read-only paths are refused with
    // `read_only_path`), exactly like an upload.
    /// Prepare to receive the item `path` (`kind` is `file` or `dir`;
    /// `size` is the file's size, 0 for a folder). With `ask` / `skip` and
    /// `path` taken, answers [`WriteResponse::Conflict`] /
    /// [`WriteResponse::Skipped`] and creates nothing. Otherwise creates
    /// missing parent folders and the stage (reusing one that exists, to
    /// resume) and answers [`WriteResponse::ReceiveState`]: the file stage's
    /// length, or 0 for a folder. `replace` and `keep_both` are applied at
    /// finish.
    ReceiveOpen {
        receive_id: String,
        path: String,
        kind: crate::fs::EntryKind,
        #[serde(default)]
        size: u64,
        conflict: ConflictMode,
    },
    /// Create the folder `rel` inside a folder stage (its parent must
    /// exist; one that exists already is fine). [`WriteResponse::Ack`].
    ReceiveMkdir {
        receive_id: String,
        path: String,
        rel: String,
    },
    /// Append `length` bytes pulled from `transfer_id` to the file `rel` of
    /// the stage (`""` for a file item), at `offset`, which must be the
    /// file's current length (`range_not_satisfiable` otherwise; a missing
    /// file counts as length 0 and is created). First hashes the file's
    /// first `offset` bytes from disk, then hashes the pulled bytes as they
    /// are written, fsyncs, and answers [`WriteResponse::ReceiveHashed`]
    /// with the new length and the BLAKE3 of the whole file. `length: 0`
    /// pulls nothing (`transfer_id` may be empty) and just hashes. Progress
    /// frames count the bytes hashed and received. If the bytes stop early,
    /// what arrived stays (fsynced) and the request fails; the next chunk
    /// resumes from the file's length.
    ReceiveChunk {
        receive_id: String,
        path: String,
        #[serde(default)]
        rel: String,
        transfer_id: String,
        offset: u64,
        length: u64,
    },
    /// The current length of the file `rel` of the stage:
    /// [`WriteResponse::ReceiveState`], or `not_found` when it (or the
    /// stage) doesn't exist.
    ReceiveStatus {
        receive_id: String,
        path: String,
        #[serde(default)]
        rel: String,
    },
    /// Set the modification time and (on Unix) the permission bits of the
    /// entry `rel` inside the stage (`""`: the stage itself). `mode` is
    /// masked to `0o1777` (no setuid or setgid) and ignored on Windows.
    /// [`WriteResponse::Ack`].
    ReceiveMeta {
        receive_id: String,
        path: String,
        #[serde(default)]
        rel: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
    },
    /// Remove the file `rel` from the stage (a copy that failed
    /// verification); `""` truncates a file item's stage to 0 bytes. Fine
    /// if it's already gone. [`WriteResponse::Ack`].
    ReceiveDiscard {
        receive_id: String,
        path: String,
        #[serde(default)]
        rel: String,
    },
    /// Move the complete stage into place, like `upload_finish`: for a file
    /// item, the stage must be exactly `size` bytes. Applies `conflict` to
    /// `path` (`replace` trashes the existing item just before the rename,
    /// failing with `cannot_trash` and changing nothing when it can't),
    /// sets `mtime_ms` and `mode` on the item, fsyncs, and renames without
    /// overwriting. Answers [`WriteResponse::Done`], or `Conflict` /
    /// `Skipped` (the stage stays for `conflict` and is removed for `skip`).
    ///
    /// Idempotent while the agent process lives: when the stage is gone
    /// because an earlier finish already moved it (the reply was lost, or the
    /// hub crashed before it wrote the answer down), the agent answers `Done`
    /// from the receipt that finish left, keyed by `receive_id`. It does so
    /// only if the receipt is for this `path` and the entry it names (the
    /// target, or the numbered name `keep_both` picked) is still the very
    /// file or folder that was renamed into place. The agent never guesses
    /// from names, sizes or times, so an unrelated item with the same name is
    /// never claimed. Receipts are kept in memory (a day, the last few
    /// thousand) and dropped by `ReceiveAbort`; after an agent restart, or
    /// without a matching receipt, the answer is `not_found`, naming the
    /// stage.
    ReceiveFinish {
        receive_id: String,
        path: String,
        #[serde(default)]
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
        conflict: ConflictMode,
    },
    /// Remove the stage and everything in it (fine if it's already gone).
    /// [`WriteResponse::Ack`].
    ReceiveAbort { receive_id: String, path: String },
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
    /// `receive_open` / `receive_status`: the file holds `offset` bytes.
    ReceiveState {
        offset: u64,
    },
    /// `receive_chunk`: the file now holds `offset` bytes (fsynced), whose
    /// BLAKE3 is `blake3` (lowercase hex).
    ReceiveHashed {
        offset: u64,
        blake3: String,
    },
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
    fn receive_wire_shapes() {
        let r = AgentRequest::Write(WriteRequest::ReceiveChunk {
            receive_id: "abcdefghijklmnop".into(),
            path: "/srv/data/photos".into(),
            rel: "2024/a.jpg".into(),
            transfer_id: "t".into(),
            offset: 0,
            length: 9,
        });
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains(r#""write_op":"receive_chunk""#), "{s}");
        assert_eq!(serde_json::from_str::<AgentRequest>(&s).unwrap(), r);
        // `rel` may be left out for a file item.
        let r: WriteRequest = serde_json::from_str(
            r#"{"write_op":"receive_status","receive_id":"abcdefghijklmnop","path":"/a"}"#,
        )
        .unwrap();
        assert_eq!(
            r,
            WriteRequest::ReceiveStatus {
                receive_id: "abcdefghijklmnop".into(),
                path: "/a".into(),
                rel: String::new(),
            }
        );
        let a = AgentResponse::Write(WriteResponse::ReceiveHashed {
            offset: 9,
            blake3: "00".repeat(32),
        });
        let s = serde_json::to_string(&a).unwrap();
        assert!(s.contains(r#""write_kind":"receive_hashed""#), "{s}");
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
