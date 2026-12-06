use serde::{Deserialize, Serialize};

/// Response of the dev-only upload probe: what the hub received, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UploadProbeResponse {
    pub files: Vec<UploadProbeFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UploadProbeFile {
    /// Relative path as sent, e.g. `photos/2024/a.jpg`.
    pub relative_path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
}
