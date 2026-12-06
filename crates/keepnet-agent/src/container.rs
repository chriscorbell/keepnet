//! First-start enrollment from the environment. STUB: builder C replaces this file.

use std::path::Path;

pub const ENV_HUB_URL: &str = "KEEPNET_HUB_URL";
pub const ENV_JOIN_TOKEN: &str = "KEEPNET_JOIN_TOKEN";
pub const ENV_CA_CERT: &str = "KEEPNET_CA_CERT";
pub const ENV_ALLOW_INSECURE_HTTP: &str = "KEEPNET_ALLOW_INSECURE_HTTP";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bootstrap {
    NotRequested,
    AlreadyEnrolled { token_ignored: bool },
    Enrolled { node_name: String },
}

pub async fn bootstrap(
    _config_path: &Path,
    _get: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Bootstrap> {
    Ok(Bootstrap::NotRequested)
}
