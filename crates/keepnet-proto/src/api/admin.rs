use serde::{Deserialize, Serialize};

/// `POST /api/v1/admin/join-tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CreateJoinTokenRequest {
    /// Name for the new node. When omitted, the agent's hostname (slugified,
    /// de-duplicated) is used at join time.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub node_name: Option<String>,
    /// Re-enroll an existing node: joining with this token replaces that
    /// node's credential (and clears a revocation) instead of adding a node.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reenroll_node_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct JoinTokenResponse {
    /// One-time token, shown once.
    pub token: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_at_ms: i64,
    /// Ready-to-paste command, e.g.
    /// `keepnet-agent join https://hub.example.lan --token kjt_...`.
    pub join_command: String,
}

/// `PATCH /api/v1/admin/nodes/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RenameNodeRequest {
    pub name: String,
}

/// `GET /api/v1/admin/audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AuditList {
    /// Newest first.
    pub entries: Vec<AuditEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AuditEntry {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub id: i64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: i64,
    /// `owner`, `agent:<node name>`, `cli`, or `anonymous`.
    pub actor: String,
    /// Dotted action name, e.g. `auth.login`, `auth.login_failed`,
    /// `node.enrolled`, `node.revoked`, `file.trash` (M4).
    pub action: String,
    /// What was acted on: a location, node name, or username.
    pub target: String,
    /// `ok` or an error code.
    pub result: String,
    /// Extra detail (client IP, old name, ...).
    #[serde(default)]
    pub detail: String,
}
