use serde::{Deserialize, Serialize};

/// `POST /api/agent/v1/join`, sent by `keepnet-agent join`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    pub token: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub agent_version: String,
    pub protocol_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinResponse {
    pub node_id: String,
    pub node_name: String,
    /// Long-lived agent credential, sent as `Authorization: Bearer ...`.
    /// Format `kac_<node id>.<secret>`; the hub stores only a hash.
    pub credential: String,
}
