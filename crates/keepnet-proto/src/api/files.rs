use crate::fs::{EntryDetails, FileEntry};
use serde::{Deserialize, Serialize};

/// `GET /api/v1/nodes/{node}/list?path=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ListResponse {
    pub node: String,
    /// Canonical wire path of the folder.
    pub path: String,
    /// Unsorted; the UI sorts.
    pub entries: Vec<FileEntry>,
    /// The listing came from the hub's index because the node is offline.
    /// Symlink targets and the `unreadable` flag aren't kept in the index.
    #[serde(default)]
    pub cached: bool,
}

/// `GET /api/v1/nodes/{node}/stat?path=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct StatResponse {
    pub node: String,
    pub entry: FileEntry,
}

/// `GET /api/v1/nodes/{node}/details?path=...`: the entry and what the
/// Details pane shows about it. `details` is `null` when the node can't say
/// (offline, the answer comes from the index; or an older agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DetailsResponse {
    pub node: String,
    pub entry: FileEntry,
    pub details: Option<EntryDetails>,
    /// The answer came from the hub's index because the node is offline.
    #[serde(default)]
    pub cached: bool,
}
