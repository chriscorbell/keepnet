//! TLS setup shared by the WebSocket and the HTTP client: rustls with the
//! `ring` provider, trusting the OS roots plus an optional pinned CA. Certificate
//! verification is never disabled.

use anyhow::{Context, Result, bail};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The `ring` crypto provider. (rustls deprecates this constructor because it
/// lacks post-quantum key exchange; `ring` has none to offer, and the hub link
/// doesn't need it.)
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Installs the process-wide rustls provider. Safe to call repeatedly.
pub fn install_provider() {
    // Err means another provider is already installed, which is fine.
    let _ = ring_provider().install_default();
}

/// Builds the TLS client config: OS trust store plus `ca_cert` (a PEM file).
pub fn client_config(ca_cert: Option<&Path>) -> Result<ClientConfig> {
    install_provider();
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for err in &native.errors {
        tracing::debug!("loading an OS root certificate failed: {err}");
    }
    let (added, ignored) = roots.add_parsable_certificates(native.certs);
    tracing::debug!("loaded {added} OS root certificates ({ignored} ignored)");

    if let Some(path) = ca_cert {
        let pem = std::fs::read(path)
            .with_context(|| format!("cannot read the CA certificate {}", path.display()))?;
        let mut count = 0;
        for cert in CertificateDer::pem_slice_iter(&pem) {
            let cert = cert.with_context(|| {
                format!("{} is not a valid PEM certificate file", path.display())
            })?;
            roots
                .add(cert)
                .with_context(|| format!("{} holds an unusable certificate", path.display()))?;
            count += 1;
        }
        if count == 0 {
            bail!("{} contains no PEM certificates", path.display());
        }
    }

    let provider = Arc::new(ring_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("no usable TLS protocol versions")?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// An HTTP client that uses [`client_config`]. No overall timeout: transfers
/// can run for a long time and are cancelled by dropping them. Redirects are
/// not followed (see [`redirect_error`]).
pub fn http_client(config: ClientConfig) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(config)
        .user_agent(concat!("keepnet-agent/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(30))
        // The hub is reached directly: WebSocket dialing ignores proxy
        // variables, so HTTP shouldn't use them either.
        .no_proxy()
        // Never follow redirects: a 307/308 to `http://` would re-send the
        // join token or credential in plaintext. A redirect is an error.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("cannot create the HTTP client")
}

/// The error for a 3xx answer from the hub. The agent only talks to the URL it
/// enrolled with and never follows a redirect, so the hub's address must be
/// configured directly.
pub fn redirect_error(status: reqwest::StatusCode, response: &reqwest::Response) -> anyhow::Error {
    let target = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|l| format!(" to {}", l.chars().take(200).collect::<String>()))
        .unwrap_or_default();
    anyhow::anyhow!(
        "the hub answered with a redirect{target} (HTTP {status}); redirects are never followed \
         because they could send credentials over an insecure connection. Use the hub's final \
         address instead"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_ca_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.pem");
        assert!(client_config(Some(&missing)).is_err());
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").unwrap();
        let err = client_config(Some(&empty)).unwrap_err();
        assert!(err.to_string().contains("no PEM certificates"), "{err:#}");
    }

    #[test]
    fn builds_without_a_ca_file() {
        let cfg = client_config(None).unwrap();
        http_client(cfg).unwrap();
    }
}
