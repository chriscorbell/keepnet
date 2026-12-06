use crate::fs::{Place, Volume};
use serde::{Deserialize, Serialize};

/// `GET /api/v1/nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NodeList {
    /// Sorted by name.
    pub nodes: Vec<NodeSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NodeSummary {
    /// Stable id (a UUID). Admin endpoints use it.
    pub id: String,
    /// Unique, URL-safe name (see `path::validate_node_name`). Browsing URLs
    /// use it.
    pub name: String,
    pub online: bool,
    /// Last time the agent was connected (now, when online), Unix ms.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_seen_ms: Option<i64>,
    /// From the agent's last hello; empty until first connect.
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub agent_version: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub enrolled_at_ms: i64,
    /// Credential revoked; the agent can't connect until re-enrolled.
    pub revoked: bool,
    /// Last known volumes (kept while offline).
    pub volumes: Vec<Volume>,
    /// Online and its agent supports file changes (`fs.write`).
    #[serde(default)]
    pub writable: bool,
    /// Wire paths the agent refuses to write under (from its config, while
    /// online). Writes there are disabled in the UI.
    #[serde(default)]
    pub read_only_paths: Vec<String>,
    /// Online and its agent supports verified copies between nodes (`hash`,
    /// M5). A node needs this to be a transfer's source, and this plus
    /// `writable` to be its destination.
    #[serde(default)]
    pub transfers: bool,
    /// Wire path of the agent user's home folder, from its last hello.
    #[serde(default)]
    pub home_path: Option<String>,
    /// The agent's configured start folder (`start_path`), from its last
    /// hello. The UI opens the node at the owner's own choice
    /// ([`crate::api::Prefs::start_folders`]), else this, else
    /// `home_path`, else `/`.
    #[serde(default)]
    pub start_path: Option<String>,
    /// Shortcuts to folders on the node, from its last hello (kept while
    /// offline). Volumes and shares are in `volumes`.
    #[serde(default)]
    pub places: Vec<Place>,
}
