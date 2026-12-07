//! The Storage page: the largest files across every node, from the hub's
//! index. (Volume usage comes from [`crate::api::NodeSummary::volumes`].)

use crate::fs::FileEntry;
use serde::{Deserialize, Serialize};

/// Most files one page of `GET /api/v1/storage/largest` returns.
pub const STORAGE_MAX_LIMIT: u32 = 200;
/// Files per page when `limit` is omitted.
pub const STORAGE_DEFAULT_LIMIT: u32 = 50;

/// `GET /api/v1/storage/largest` query string.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LargestFilesQuery {
    /// Only this node (its name). Every node when omitted. An unknown name is
    /// 404 `node_not_found`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub node: Option<String>,
    /// 1..=[`STORAGE_MAX_LIMIT`], default [`STORAGE_DEFAULT_LIMIT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page; the first page when omitted. A
    /// cursor that doesn't parse is 400 `invalid_request`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cursor: Option<String>,
    /// Leave out hidden files, exactly as search's `exclude_hidden` does.
    /// The UI sets this while "Show hidden files" is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub exclude_hidden: Option<bool>,
}

/// One file of the largest-files list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LargestFile {
    /// Node name (for URLs).
    pub node: String,
    /// Whether the node is online right now (offline rows come from the
    /// index and can't be downloaded or trashed until it is back).
    pub online: bool,
    /// Always a file (`kind` = `file`).
    pub entry: FileEntry,
}

/// `GET /api/v1/storage/largest` response: files only, largest first (ties
/// in a stable order), across the requested nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LargestFilesResponse {
    pub items: Vec<LargestFile>,
    /// Pass as `cursor` for the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub next_cursor: Option<String>,
}
