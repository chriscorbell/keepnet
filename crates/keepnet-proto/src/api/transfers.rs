//! Copies and moves between nodes (M5). Routes are in [`crate::routes`]
//! (`TRANSFERS` and friends).
//!
//! A transfer is a job on the hub, stored in its database: it keeps running
//! when the browser goes away, waits while a node it needs is offline, and
//! picks up where it stopped after a dropped connection, an agent restart or
//! a hub restart. Bytes stream from the source agent through the hub to the
//! destination agent, and every file is accepted only when the BLAKE3 hashes
//! both agents computed are equal (see `agent::hash`).
//!
//! Each source path is one [`TransferItem`]: a file, or a folder copied with
//! everything in it. Name conflicts are handled per item like file
//! management within a node ([`ConflictMode`]): with `ask`, an item whose
//! name is taken at the destination stops in `conflict` (the rest of the job
//! goes on) until the client answers with [`ResolveTransferRequest`].
//!
//! A move is a verified copy, then the source item goes to the trash on its
//! node. If that fails (a read-only path, no trash on its drive, it changed
//! after it was copied, or a folder had entries that weren't copied), the
//! copy stays, the source stays too, and the item says why in
//! [`TransferItem::source_kept`].

use super::ConflictMode;
use crate::error::ErrorBody;
use crate::fs::{EntryKind, FileEntry};
use serde::{Deserialize, Serialize};

/// Most finished jobs (done or cancelled) `GET /api/v1/transfers` returns
/// (unfinished and failed jobs are always included).
pub const MAX_FINISHED_TRANSFERS: usize = 100;
/// Most per-file failures one item reports in [`TransferItem::failures`].
pub const MAX_ITEM_FAILURES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    Copy,
    Move,
}

/// `POST /api/v1/transfers` -> [`TransferJob`] (201). Both nodes must be
/// online (503 `node_offline`) and their agents must support verified copies
/// (501 `unsupported`); `source_node` and `dest_node` must differ (400
/// `invalid_request`: within one node, use `/nodes/{node}/copy` and
/// `/move`). `sources` holds 1..=`MAX_BATCH_ITEMS` wire paths; each keeps its
/// name in `dest_dir`, subject to `conflict` (default `ask`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CreateTransferRequest {
    pub kind: TransferKind,
    pub source_node: String,
    pub sources: Vec<String>,
    pub dest_node: String,
    pub dest_dir: String,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub conflict: Option<ConflictMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    /// Waiting for a free slot (see the hub's `[transfers]` limits).
    Queued,
    Running,
    /// Paused by the user; resume continues from the last confirmed byte.
    Paused,
    /// A node it needs is offline (`waiting_for`); it continues by itself
    /// when the node is back.
    WaitingNode,
    /// Nothing is left to do but items in `conflict` wait for an answer
    /// ([`ResolveTransferRequest`]).
    NeedsAnswer,
    /// Every item is done or skipped; see the items for moved sources that
    /// were kept.
    Done,
    /// At least one item failed. Retry continues where it stopped (partial
    /// data stays on the destination until the job is cancelled or
    /// dismissed).
    Failed,
    /// Cancelled; partial data on the destination was removed.
    Cancelled,
}

/// What a running job is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TransferPhase {
    /// Listing the source folders and checking the destination names.
    Scanning,
    /// Resuming: both agents are hashing what was already copied.
    Checking,
    Copying,
    /// Comparing the source's and the destination's BLAKE3 hashes.
    Verifying,
    /// Moving the verified copy into place, setting times and permissions.
    Finishing,
    /// Moving the source to the trash (moves).
    Trashing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TransferItemStatus {
    Pending,
    Running,
    /// The name is taken and the mode is `ask`: waiting for an answer
    /// (`existing` is the entry in the way). Nothing was copied yet.
    Conflict,
    Done,
    Skipped,
    Failed,
    Cancelled,
}

/// One file inside a folder item that couldn't be copied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TransferFileError {
    /// `/`-separated path below the item.
    pub rel: String,
    pub error: ErrorBody,
}

/// One source path of a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TransferItem {
    /// Wire path on the source node.
    pub source: String,
    pub name: String,
    /// `file` or `dir` (unknown until scanned: `file`).
    pub kind: EntryKind,
    pub status: TransferItemStatus,
    /// The conflict mode in effect for this item.
    pub conflict: ConflictMode,
    /// `done`: the copy's wire path on the destination node (a numbered name
    /// with `keep_both`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub dest: Option<String>,
    /// `conflict` and `skipped`: the entry already at the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub existing: Option<FileEntry>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes_total: u64,
    /// Bytes copied and confirmed (fsynced) by the destination, plus the
    /// file in flight.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes_done: u64,
    /// Files in the item (1 for a file item).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub files_total: u64,
    /// Files copied and verified.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub files_done: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub files_failed: u64,
    /// Symlinks and special files inside a folder, which aren't copied
    /// between nodes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub left_out: u64,
    /// A move whose copy is done but whose source stayed where it was, and
    /// why (`read_only_path`, `cannot_trash`, `stale` when it changed after
    /// it was copied, `invalid_request` when entries were left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub source_kept: Option<ErrorBody>,
    /// `failed`: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<ErrorBody>,
    /// Files inside a folder item that failed (at most `MAX_ITEM_FAILURES`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<TransferFileError>>", optional))]
    pub failures: Vec<TransferFileError>,
}

/// A copy or move between two nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TransferJob {
    pub id: String,
    pub kind: TransferKind,
    pub source_node: String,
    pub dest_node: String,
    pub dest_dir: String,
    pub state: TransferState,
    /// While `running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub phase: Option<TransferPhase>,
    /// While `running`: the source wire path being worked on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub current: Option<String>,
    /// `waiting_node`: the name of the node that is offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub waiting_for: Option<String>,
    /// Grows while folders are scanned.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes_total: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes_done: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub files_total: u64,
    /// Files copied and verified (equal BLAKE3 hashes on both nodes).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub files_done: u64,
    /// In request order.
    pub items: Vec<TransferItem>,
    /// `failed`: a summary. While retrying after a transient problem: the
    /// last one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<ErrorBody>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_at_ms: i64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub finished_at_ms: Option<i64>,
}

/// `GET /api/v1/transfers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TransferList {
    /// Newest first: every unfinished job, every failed one (it still holds
    /// its partial copy) and the newest `MAX_FINISHED_TRANSFERS` done or
    /// cancelled ones.
    pub jobs: Vec<TransferJob>,
}

/// One answer to a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TransferAnswer {
    /// The item's source wire path.
    pub source: String,
    /// `replace`, `keep_both` or `skip` (`ask` is refused).
    pub conflict: ConflictMode,
}

/// `POST /api/v1/transfers/{id}/resolve` -> [`TransferJob`]. Answers items in
/// `conflict`; the answered items continue. Answers for items that aren't
/// in conflict (any more) are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResolveTransferRequest {
    pub answers: Vec<TransferAnswer>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_shapes() {
        let r: CreateTransferRequest = serde_json::from_str(
            r#"{"kind":"move","source_node":"node-a","sources":["/srv/data/a"],"dest_node":"node-b","dest_dir":"/srv/data"}"#,
        )
        .unwrap();
        assert_eq!(r.kind, TransferKind::Move);
        assert_eq!(r.conflict, None);
        assert_eq!(
            serde_json::to_string(&TransferState::WaitingNode).unwrap(),
            "\"waiting_node\""
        );
        assert_eq!(
            serde_json::to_string(&TransferPhase::Checking).unwrap(),
            "\"checking\""
        );
    }
}
