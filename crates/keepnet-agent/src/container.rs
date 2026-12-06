//! First-start enrollment from the environment, for container images.
//!
//! A container has no terminal to run `keepnet-agent join` in. With
//! `KEEPNET_HUB_URL` and `KEEPNET_JOIN_TOKEN` set and no config file yet, `run`
//! enrolls first and writes the config into the (persistent) config volume.
//! From then on the config file wins and the token, which is single use anyway,
//! is ignored.

use crate::enroll::{self, JoinOptions};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

pub const ENV_HUB_URL: &str = "KEEPNET_HUB_URL";
pub const ENV_JOIN_TOKEN: &str = "KEEPNET_JOIN_TOKEN";
pub const ENV_CA_CERT: &str = "KEEPNET_CA_CERT";
pub const ENV_ALLOW_INSECURE_HTTP: &str = "KEEPNET_ALLOW_INSECURE_HTTP";

/// What [`bootstrap`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bootstrap {
    /// No config file and no enrollment variables: nothing to do (`run` then
    /// fails with its usual "run `keepnet-agent join` first" message).
    NotRequested,
    /// A config file exists, so it is used as is. `token_ignored` says the
    /// join token variable was set anyway.
    AlreadyEnrolled { token_ignored: bool },
    /// Enrolled just now; the config file was written.
    Enrolled { node_name: String },
}

/// Enrolls from the environment when the agent has no config file yet.
/// `get` reads one environment variable (empty values count as unset).
///
/// An existing config file is never replaced, even an unusable one: `run`
/// reports what is wrong with it.
pub async fn bootstrap(
    config_path: &Path,
    get: impl Fn(&str) -> Option<String>,
) -> Result<Bootstrap> {
    let var = |name: &str| get(name).filter(|v| !v.trim().is_empty());
    let hub_url = var(ENV_HUB_URL);
    let token = var(ENV_JOIN_TOKEN);

    // `exists()` is false on a permission error too, which would read as "not
    // enrolled" and spend the join token again. Only Ok(false) means that.
    match config_path.try_exists() {
        Ok(true) => {
            return Ok(Bootstrap::AlreadyEnrolled {
                token_ignored: token.is_some(),
            });
        }
        Ok(false) => {}
        Err(e) => bail!(
            "cannot look for the config file {}: {e}. The config folder belongs to another \
             user: run the container as the uid that owns it, or chown the volume or folder \
             to {}",
            config_path.display(),
            current_user()
        ),
    }
    let (hub_url, token) = match (hub_url, token) {
        (None, None) => return Ok(Bootstrap::NotRequested),
        (Some(url), Some(token)) => (url, token),
        (Some(_), None) => bail!(
            "{ENV_HUB_URL} is set but {ENV_JOIN_TOKEN} is not: set both to enroll, or run \
             `keepnet-agent join` yourself"
        ),
        (None, Some(_)) => bail!(
            "{ENV_JOIN_TOKEN} is set but {ENV_HUB_URL} is not: set both to enroll, or run \
             `keepnet-agent join` yourself"
        ),
    };
    let opts = JoinOptions {
        allow_insecure_http: match var(ENV_ALLOW_INSECURE_HTTP) {
            Some(v) => parse_bool(ENV_ALLOW_INSECURE_HTTP, &v)?,
            None => false,
        },
        ca_cert: var(ENV_CA_CERT).map(PathBuf::from),
    };
    // The join token is single use: make sure the config can be written before
    // the hub consumes it.
    ensure_config_writable(config_path)?;
    let joined = enroll::join(&hub_url, &token, config_path, opts).await?;
    Ok(Bootstrap::Enrolled {
        node_name: joined.node_name,
    })
}

/// The user the agent runs as, for messages.
fn current_user() -> String {
    let name = crate::sysuser::user_name();
    #[cfg(unix)]
    {
        let uid = crate::sysuser::euid();
        match name {
            Some(name) => format!("uid {uid} ({name})"),
            None => format!("uid {uid}"),
        }
    }
    #[cfg(not(unix))]
    {
        name.unwrap_or_else(|| "the current user".into())
    }
}

/// Creates the config folder and proves a file can be written there, so a
/// read-only or foreign-owned folder fails before the join token is spent.
fn ensure_config_writable(config_path: &Path) -> Result<()> {
    let dir = match config_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let unusable = |e: &dyn std::fmt::Display| {
        anyhow::anyhow!(
            "cannot write to the config folder {}: {e}. Nothing was enrolled and the join \
             token is unused. The agent runs as {}: chown the host folder or named volume \
             to that user (or run the container as the user that owns it)",
            dir.display(),
            current_user()
        )
    };
    crate::private::create_private_dir(dir).map_err(|e| unusable(&format!("{e:#}")))?;
    // Random: every container is pid 1, and two may share one volume.
    let probe = dir.join(format!(
        ".keepnet-write-probe-{:016x}",
        rand::random::<u64>()
    ));
    let file = crate::private::open_private(&probe).map_err(|e| unusable(&e))?;
    drop(file);
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

fn parse_bool(name: &str, value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => bail!("{name} must be true or false (found {other:?})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn booleans() {
        for yes in ["true", "1", "yes", "TRUE", " Yes "] {
            assert!(parse_bool("X", yes).unwrap(), "{yes}");
        }
        for no in ["false", "0", "no", "False"] {
            assert!(!parse_bool("X", no).unwrap(), "{no}");
        }
        let err = parse_bool("KEEPNET_ALLOW_INSECURE_HTTP", "maybe").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("KEEPNET_ALLOW_INSECURE_HTTP"), "{text}");
        assert!(text.contains("maybe"), "{text}");
    }
}
