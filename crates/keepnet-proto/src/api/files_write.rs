//! File management (M4): uploads, folders, rename, copy and move within a
//! node, trash, quick text edits, pinned folders, recent files and the
//! filtered audit log. Routes are in [`crate::routes`].
//!
//! Batch operations answer with one [`ItemResult`] per item, in request
//! order, so one bad item never hides what happened to the others.

use crate::error::ErrorBody;
use crate::fs::{EntryKind, FileCategory, FileEntry};
use serde::{Deserialize, Serialize};

/// Most items in one batch request.
pub const MAX_BATCH_ITEMS: usize = 1000;
/// Most recent files the hub keeps.
pub const MAX_RECENT: usize = 200;
/// Upload chunk size the web UI sends (one `PUT` per chunk). Any size works;
/// this is what resume granularity and progress are tuned for.
pub const UPLOAD_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

/// What to do when the destination name is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ConflictMode {
    /// Don't touch anything; report the conflict (with the existing entry)
    /// so the client can ask.
    #[default]
    Ask,
    /// Send the existing item to the trash, then put the new one in place.
    /// Fails with `cannot_trash` when the existing item can't be trashed.
    Replace,
    /// Use the first free `name (n).ext`.
    KeepBoth,
    /// Leave the existing item; report `skipped`.
    Skip,
}

/// How one item of a batch went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Done,
    /// Name taken and the mode was `ask`: nothing changed. `existing` is
    /// the entry in the way.
    Conflict,
    /// Name taken and the mode was `skip`: nothing changed.
    Skipped,
    /// See `error`.
    Failed,
}

/// The result for one item of a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ItemResult {
    /// The item as the request named it: a source path, a trash item id,
    /// or an upload's target path.
    pub source: String,
    pub status: ItemStatus,
    /// `done`: the entry as it is now (the copy, the moved or restored item,
    /// the new folder). Absent for trash, delete and purge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub entry: Option<FileEntry>,
    /// `conflict` and `skipped`: the entry already at the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub existing: Option<FileEntry>,
    /// `done` for trash: where the item went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub trash_item: Option<TrashItem>,
    /// `failed`: why. `cannot_trash` means the item has no trash on its
    /// filesystem; the UI asks before deleting it permanently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<ErrorBody>,
}

/// Answer to every batch request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct BatchResponse {
    pub node: String,
    /// One per requested item, in request order.
    pub results: Vec<ItemResult>,
}

/// `POST /api/v1/nodes/{node}/mkdir` -> `StatResponse`. `path` is the new
/// folder's full wire path; its parent must exist. 409 `conflict` when the
/// name is taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MkdirRequest {
    pub path: String,
}

/// `POST /api/v1/nodes/{node}/rename` -> `StatResponse`. Renames in place
/// (same folder). 409 `conflict` when `new_name` is taken by another entry;
/// changing only the case of a name works on case-insensitive filesystems.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RenameEntryRequest {
    pub path: String,
    pub new_name: String,
}

/// `POST /api/v1/nodes/{node}/copy` and `.../move` -> [`BatchResponse`].
/// Each source keeps its name in `dest_dir` (subject to `conflict`).
/// Copying into the folder an item is already in conflicts with itself, so
/// `keep_both` makes a numbered duplicate. Moving a folder into itself fails
/// with `invalid_request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CopyMoveRequest {
    pub sources: Vec<String>,
    pub dest_dir: String,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub conflict: Option<ConflictMode>,
}

/// `POST /api/v1/nodes/{node}/trash` and `.../delete` -> [`BatchResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PathsRequest {
    pub paths: Vec<String>,
}

/// One item in a node's trash. The agent keeps this next to the item (in
/// the trash folder itself), so the trash survives losing the hub database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TrashItem {
    /// Opaque id for restore and purge: the wire path of the item's entry
    /// folder inside the trash, `<trash_dir>/<entry id>`.
    pub id: String,
    /// The item's original name.
    pub name: String,
    /// Where it was, as a wire path.
    pub original_path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub deleted_at_ms: i64,
    pub kind: EntryKind,
    pub category: FileCategory,
    /// Bytes for a file; for a folder, the total recorded when it was
    /// trashed (0 if unknown).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Wire path of the `.keepnet-trash` folder holding it.
    pub trash_dir: String,
}

/// `POST /api/v1/nodes/{node}/trash/restore` and `.../trash/purge` ->
/// [`BatchResponse`]. Restore puts each item back at its original path
/// (recreating missing parent folders), or under the first free
/// `name (n).ext` when that path is taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TrashIdsRequest {
    pub ids: Vec<String>,
}

/// `POST /api/v1/nodes/{node}/trash/empty` (and the hub's automatic purge).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PurgeResponse {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub purged: u64,
}

/// `GET /api/v1/trash`: every node's trash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TrashList {
    /// Sorted by node name.
    pub nodes: Vec<NodeTrash>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NodeTrash {
    pub node: String,
    pub online: bool,
    /// The agent supports file changes (`fs.write`).
    pub writable: bool,
    /// Newest first. Empty while the node is offline (its trash lives on
    /// the node).
    pub items: Vec<TrashItem>,
    /// Why the trash couldn't be read (offline, old agent, I/O error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<ErrorBody>,
}

// --- Uploads ---------------------------------------------------------------

/// `POST /api/v1/nodes/{node}/uploads` -> [`CreateUploadResponse`]. Checks
/// the target, creates missing folders of `relative_path`, and opens (or
/// reopens, to resume) a hidden partial file next to the target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CreateUploadRequest {
    /// Wire path of the folder the upload goes into.
    pub dir: String,
    /// `/`-separated path below `dir`: `a.jpg`, or `photos/2024/a.jpg` for a
    /// dropped folder. Every segment must be a valid name.
    pub relative_path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// The file's modification time, kept on the uploaded file.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub mtime_ms: Option<i64>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub conflict: Option<ConflictMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum UploadOpenStatus {
    /// `session` is open; send the bytes.
    Ready,
    /// The target name is taken and the mode was `ask`; see `existing`.
    /// Nothing was created.
    Conflict,
    /// The target name is taken and the mode was `skip`.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CreateUploadResponse {
    pub status: UploadOpenStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub session: Option<UploadSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub existing: Option<FileEntry>,
}

/// An open upload. `GET /api/v1/uploads/{id}` returns it with the offset
/// the agent has confirmed (fsynced); `PUT /api/v1/uploads/{id}?offset=<n>`
/// with the next bytes as the body (any length, `Content-Length` required)
/// returns it with the new offset. A `PUT` whose offset isn't the confirmed
/// one fails with 416 `range_not_satisfiable`: `GET` the session and resume
/// from its offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UploadSession {
    pub id: String,
    pub node: String,
    /// Wire path the file will have (before any `keep_both` renaming at
    /// finish).
    pub path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Bytes the agent holds so far.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub offset: u64,
}

/// `POST /api/v1/uploads/{id}/finish` -> [`ItemResult`] (`source` is the
/// session's path). Moves the complete file into place. The target is
/// checked again: with mode `ask`, a name taken since the upload opened
/// answers `conflict` and the session stays open, so the client can ask and
/// finish again with a mode. `done` and `skipped` close the session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FinishUploadRequest {
    /// Overrides the mode the upload was opened with.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub conflict: Option<ConflictMode>,
}

// --- Quick text edits ------------------------------------------------------

/// Query of `PUT /api/v1/nodes/{node}/text?path=...` (body: the new file
/// contents, at most `PreviewCapabilities::text_edit_max_bytes`) ->
/// `StatResponse` with the saved file. Unless `force`, `base_size` is
/// required, and the save fails with 412 `stale` when the file on disk no
/// longer has that size and `base_mtime_ms` (it changed since the editor
/// loaded it). The file is replaced atomically and keeps its permissions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SaveTextQuery {
    pub path: String,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub base_size: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub base_mtime_ms: Option<i64>,
    /// Overwrite whatever is on disk now.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub force: Option<bool>,
}

// --- Starred items (pins) and recent files -----------------------------------

/// `GET /api/v1/pins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PinList {
    /// Oldest first (the order they were pinned).
    pub pins: Vec<Pin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Pin {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub id: i64,
    pub node: String,
    pub path: String,
    /// Last path segment (the node name for `/`).
    pub name: String,
    /// `dir` for a starred folder, `file` for a starred file. Pins made
    /// before files could be starred are folders.
    pub kind: EntryKind,
    /// From the name (and `kind`), for the icon.
    pub category: FileCategory,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_at_ms: i64,
}

/// `POST /api/v1/pins` -> [`Pin`]. Starring something that is already
/// starred returns the existing pin (with its kind as first stored). `DELETE /api/v1/pins/{id}` -> 204.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CreatePinRequest {
    pub node: String,
    pub path: String,
    /// What is being starred; a folder when omitted (older clients only
    /// pinned folders). `other` is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub kind: Option<EntryKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum RecentAction {
    Opened,
    Previewed,
    Downloaded,
}

/// `GET /api/v1/recent?limit=<n>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RecentList {
    /// Newest first, one row per file.
    pub items: Vec<RecentItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RecentItem {
    pub node: String,
    pub path: String,
    pub name: String,
    pub category: FileCategory,
    /// The last thing done with it.
    pub action: RecentAction,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: i64,
}

/// `POST /api/v1/recent` -> 204. `DELETE /api/v1/recent` -> 204 (clears).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RecordRecentRequest {
    pub node: String,
    pub path: String,
    pub action: RecentAction,
}

// --- Audit log ---------------------------------------------------------------

/// Query of `GET /api/v1/audit` -> `AuditList`. Every filter is optional and
/// they combine with AND.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AuditQuery {
    /// 1..=500, default 100.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub limit: Option<u32>,
    /// Exclusive id cursor: entries older than this one.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub before: Option<i64>,
    /// An exact action (`file.trash`) or a prefix ending in `.` (`file.`).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub action: Option<String>,
    /// Only entries whose target is on this node (`node:/...`).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub node: Option<String>,
    /// `ok`, or `error` for every failed entry.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub result: Option<String>,
    /// Substring of the target or detail, case-insensitive.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub q: Option<String>,
    /// One location, `node:/wire/path` (the Details pane's Activity tab):
    /// entries whose target is that path or anything inside it, and moves
    /// and renames whose destination is.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub target: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_shapes() {
        assert_eq!(
            serde_json::to_string(&ConflictMode::KeepBoth).unwrap(),
            "\"keep_both\""
        );
        let r: CopyMoveRequest =
            serde_json::from_str(r#"{"sources":["/a"],"dest_dir":"/b"}"#).unwrap();
        assert_eq!(r.conflict, None);
        let item = ItemResult {
            source: "/a".into(),
            status: ItemStatus::Skipped,
            entry: None,
            existing: None,
            trash_item: None,
            error: None,
        };
        assert_eq!(
            serde_json::to_string(&item).unwrap(),
            r#"{"source":"/a","status":"skipped"}"#
        );
    }
}
