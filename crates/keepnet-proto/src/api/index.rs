//! Index status and settings (M2).
//!
//! Settings live on the hub and are pushed to agents (see
//! `docs/protocol.md`): the ignore list is hub-wide, network-mount opt-ins
//! are per node.

use crate::agent::index::AgentIndexStatus;
use serde::{Deserialize, Serialize};

/// `GET /api/v1/index/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IndexStatusList {
    /// Sorted by node name.
    pub nodes: Vec<NodeIndexStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NodeIndexStatus {
    pub node_id: String,
    pub node: String,
    pub online: bool,
    /// The node's agent advertises the `index` capability (false for older
    /// agents, and for nodes that never connected).
    pub supported: bool,
    /// Entries the hub holds for the node.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub entries: u64,
    /// When the hub last applied a change batch from the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub last_update_ms: Option<i64>,
    /// The agent's last reported status (kept while offline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub agent: Option<AgentIndexStatus>,
}

/// `GET /api/v1/index/settings`, and the answer to the PUTs below.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IndexSettingsView {
    /// The hub-wide ignore list.
    pub ignore: Vec<String>,
    /// [`crate::ignore::DEFAULT_IGNORE`], for a "restore defaults" button.
    pub default_ignore: Vec<String>,
    /// Sorted by node name.
    pub nodes: Vec<NodeIndexSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NodeIndexSettings {
    pub node_id: String,
    pub node: String,
    /// Network mounts the agent last reported, with whether each is opted in.
    /// Opted-in mounts the agent no longer reports are listed too.
    pub network_mounts: Vec<crate::agent::index::NetworkMount>,
}

/// `PUT /api/v1/index/settings/ignore`. Pushed to online agents at once
/// (each rescans); offline agents get it when they reconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UpdateIgnoreRequest {
    pub ignore: Vec<String>,
}

/// `PUT /api/v1/index/nodes/{id}/network-mounts`: the full set of opted-in
/// mount points (wire paths) for the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UpdateNetworkMountsRequest {
    pub enabled: Vec<String>,
}
