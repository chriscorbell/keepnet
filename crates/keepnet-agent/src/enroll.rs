//! `join`: trade a join token for a credential and write the config.

use crate::config::AgentConfig;
use crate::endpoint::HubEndpoints;
use crate::tls;
use anyhow::{Context, Result, anyhow};
use keepnet_proto::PROTOCOL_VERSION;
use keepnet_proto::api::{ApiError, JoinRequest, JoinResponse};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How to reach the hub while enrolling; stored in the config on success.
#[derive(Debug, Clone, Default)]
pub struct JoinOptions {
    /// Allow plain `http://`, honored only for loopback hosts.
    pub allow_insecure_http: bool,
    /// Extra trust anchor (PEM file) for the hub's certificate.
    pub ca_cert: Option<PathBuf>,
}

/// Trades `token` for a credential at `hub_url` and writes the config file
/// (owner-only; see [`AgentConfig::save`]). An existing config's
/// `read_only_paths`, `trash_roots` and `[index]` table are kept (read from the
/// file alone, so environment overrides are never written into it), so
/// re-enrolling doesn't lose them.
pub async fn join(
    hub_url: &str,
    token: &str,
    config_path: &Path,
    opts: JoinOptions,
) -> Result<JoinResponse> {
    let endpoints = HubEndpoints::parse(hub_url, opts.allow_insecure_http)?;
    let ca_cert = match &opts.ca_cert {
        Some(p) => Some(
            std::path::absolute(p)
                .with_context(|| format!("bad CA certificate path {}", p.display()))?,
        ),
        None => None,
    };
    let http = tls::http_client(tls::client_config(ca_cert.as_deref())?)?;

    let body = JoinRequest {
        token: token.trim().to_string(),
        hostname: gethostname::gethostname().to_string_lossy().into_owned(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        agent_version: keepnet_proto::VERSION.to_string(),
        protocol_version: PROTOCOL_VERSION,
    };
    let base = endpoints.base_string();
    let response = http
        .post(endpoints.join_url())
        .timeout(Duration::from_secs(30))
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow!(e).context(format!("cannot reach the hub at {base}")))?;

    let status = response.status();
    if status.is_redirection() {
        return Err(tls::redirect_error(status, &response));
    }
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let message = serde_json::from_str::<ApiError>(&text)
            .map(|e| e.error.message)
            .unwrap_or_else(|_| text.trim().chars().take(200).collect());
        return Err(if message.is_empty() {
            anyhow!("the hub refused to enroll this machine (HTTP {status})")
        } else {
            anyhow!("the hub refused to enroll this machine: {message} (HTTP {status})")
        });
    }
    let joined: JoinResponse = response
        .json()
        .await
        .context("the hub's enrollment answer was not understood")?;

    // A re-join keeps everything the owner set by hand in the old file.
    let kept = AgentConfig::load_file(config_path).ok();
    let (read_only_paths, trash_roots, trash_roots_only, index) = kept
        .as_ref()
        .map(|c| {
            (
                c.read_only_paths.clone(),
                c.trash_roots.clone(),
                c.trash_roots_only,
                c.index.clone(),
            )
        })
        .unwrap_or_default();
    let (start_path, places, default_places) = kept
        .map(|c| (c.start_path, c.places, c.default_places))
        .unwrap_or((None, Vec::new(), true));
    let config = AgentConfig {
        hub_url: base,
        node_id: joined.node_id.clone(),
        node_name: joined.node_name.clone(),
        credential: joined.credential.clone(),
        allow_insecure_http: opts.allow_insecure_http,
        ca_cert,
        read_only_paths,
        trash_roots,
        trash_roots_only,
        start_path,
        places,
        default_places,
        index,
    };
    config
        .validate()
        .context("the hub's enrollment answer can't be used")?;
    config.save(config_path)?;
    Ok(joined)
}
