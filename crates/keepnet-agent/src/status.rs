//! `agent-status.json`. STUB: builder C replaces this file.

use crate::index::Indexer;
use keepnet_proto::agent::index::AgentIndexStatus;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const STATUS_FILE: &str = "agent-status.json";
pub const HEARTBEAT: Duration = Duration::from_secs(60);
pub const STALE_AFTER: Duration = Duration::from_secs(180);
pub const RECONNECT_GRACE: Duration = Duration::from_secs(300);

pub fn status_path(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(STATUS_FILE),
        _ => PathBuf::from(STATUS_FILE),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    Starting,
    Connected,
    Disconnected,
    Rejected,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub state: ConnState,
    pub since_ms: i64,
    pub updated_ms: i64,
    pub pid: u32,
    pub agent_version: String,
    pub hub_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<AgentIndexStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_disk_access: Option<bool>,
}

pub fn read_status(_config_path: &Path) -> Option<AgentStatus> {
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Healthy(String),
    Unhealthy(String),
}

pub fn health(_status: Option<&AgentStatus>, _now_ms: i64) -> Health {
    Health::Unhealthy("not implemented".into())
}

pub fn probe_full_disk_access(_home: &Path) -> Option<bool> {
    None
}

#[derive(Clone)]
pub struct StatusReporter;

impl StatusReporter {
    pub fn spawn(
        _config_path: &Path,
        _hub_url: &str,
        _indexer: Indexer,
        _shutdown: CancellationToken,
    ) -> Self {
        StatusReporter
    }

    pub fn set(&self, _state: ConnState, _error: Option<String>) {}
}
