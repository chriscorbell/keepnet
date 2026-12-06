//! The network checks, in order: DNS, TCP, TLS, then the credential. Each
//! builds on the one before; after a failure the rest are skipped.
//!
//! Certificate validation is always on. The credential check upgrades the
//! WebSocket exactly as the agent does and closes it without sending the
//! hello, so the hub never registers a connection and a running agent is never
//! kicked off.

use super::local::NO_CONFIG;
use super::{
    Check, DoctorOptions, HUB_AUTH, HUB_DNS, HUB_TCP, HUB_TLS, NEW_TOKEN, Status, join_command,
    quote_path,
};
use crate::config::AgentConfig;
use crate::endpoint::HubEndpoints;
use crate::tls;
use rustls::pki_types::ServerName;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest, http::HeaderValue};
use tokio_tungstenite::{Connector, connect_async_tls_with_config};

/// Most addresses tried for one host.
const MAX_ADDRS: usize = 4;

struct Target {
    host: String,
    port: u16,
    ip: Option<IpAddr>,
    hub_url: String,
    endpoints: HubEndpoints,
}

fn target(cfg: &AgentConfig) -> Option<Target> {
    let endpoints = cfg.endpoints().ok()?;
    let url = endpoints.connect_url();
    let host = url
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    Some(Target {
        ip: host.parse().ok(),
        port: url.port_or_known_default()?,
        host,
        hub_url: endpoints.base_string(),
        endpoints,
    })
}

/// The four network checks, in order.
pub(super) async fn checks(opts: &DoctorOptions, cfg: Option<&AgentConfig>) -> Vec<Check> {
    let Some(cfg) = cfg else {
        return [HUB_DNS, HUB_TCP, HUB_TLS, HUB_AUTH]
            .into_iter()
            .map(|(id, title)| Check::skip(id, title, NO_CONFIG))
            .collect();
    };
    let Some(t) = target(cfg) else {
        return [HUB_DNS, HUB_TCP, HUB_TLS, HUB_AUTH]
            .into_iter()
            .map(|(id, title)| Check::skip(id, title, "skipped: hub_url has no usable host"))
            .collect();
    };
    let mut out: Vec<Check> = Vec::new();

    let (check, addrs) = dns(opts, &t).await;
    out.push(check);
    let (check, stream) = match addrs {
        Some(addrs) => tcp(opts, &t, &addrs).await,
        None => (skipped(HUB_TCP, HUB_DNS.0), None),
    };
    out.push(check);
    let check = match stream {
        Some(stream) => tls_check(opts, cfg, &t, stream).await,
        None => skipped(HUB_TLS, failed_id(&out)),
    };
    out.push(check);
    let check = if failed_id(&out).is_empty() {
        auth(opts, cfg, &t).await
    } else {
        skipped(HUB_AUTH, failed_id(&out))
    };
    out.push(check);
    out
}

/// The id of the first failed check so far, or "".
fn failed_id(checks: &[Check]) -> &str {
    checks
        .iter()
        .find(|c| c.status == Status::Fail)
        .map(|c| c.id.as_str())
        .unwrap_or("")
}

fn skipped((id, title): (&str, &str), because: &str) -> Check {
    Check::skip(id, title, format!("skipped: {because} failed"))
}

fn config_arg(opts: &DoctorOptions) -> String {
    quote_path(opts.env.os, &opts.config_path)
}

/// `hub_dns`
async fn dns(opts: &DoctorOptions, t: &Target) -> (Check, Option<Vec<SocketAddr>>) {
    let (id, title) = HUB_DNS;
    if let Some(ip) = t.ip {
        return (
            Check::ok(
                id,
                title,
                format!("hub_url uses the address {ip}: no name lookup needed"),
            ),
            Some(vec![SocketAddr::new(ip, t.port)]),
        );
    }
    let fix = format!(
        "check the host name in `hub_url` in {} and that this machine can resolve it (DNS \
         settings, VPN, the hosts file)",
        config_arg(opts)
    );
    let lookup = tokio::time::timeout(
        opts.timeout,
        tokio::net::lookup_host((t.host.as_str(), t.port)),
    )
    .await;
    match lookup {
        Err(_) => (
            Check::fail(
                id,
                title,
                format!(
                    "looking up {} took longer than {}s",
                    t.host,
                    opts.timeout.as_secs()
                ),
                format!("{fix}; or try a longer wait with `keepnet-agent doctor --timeout 30`"),
            ),
            None,
        ),
        Ok(Err(e)) => (
            Check::fail(id, title, format!("cannot resolve {}: {e}", t.host), fix),
            None,
        ),
        Ok(Ok(found)) => {
            let addrs: Vec<SocketAddr> = found.take(MAX_ADDRS).collect();
            if addrs.is_empty() {
                return (
                    Check::fail(id, title, format!("{} has no addresses", t.host), fix),
                    None,
                );
            }
            let shown = addrs
                .iter()
                .map(|a| a.ip().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            (
                Check::ok(id, title, format!("{} resolves to {shown}", t.host)),
                Some(addrs),
            )
        }
    }
}

/// `hub_tcp`
async fn tcp(opts: &DoctorOptions, t: &Target, addrs: &[SocketAddr]) -> (Check, Option<TcpStream>) {
    let (id, title) = HUB_TCP;
    let mut errors: Vec<(SocketAddr, Option<std::io::Error>)> = Vec::new();
    // One time limit for the whole step, however many addresses there are.
    let deadline = tokio::time::Instant::now() + opts.timeout;
    for addr in addrs {
        match tokio::time::timeout_at(deadline, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                return (
                    Check::ok(id, title, format!("connected to {addr}")),
                    Some(stream),
                );
            }
            Ok(Err(e)) => errors.push((*addr, Some(e))),
            Err(_) => {
                errors.push((*addr, None));
                break; // out of time: the remaining addresses are not tried
            }
        }
    }
    let hostport = if t.host.contains(':') {
        format!("[{}]:{}", t.host, t.port)
    } else {
        format!("{}:{}", t.host, t.port)
    };
    let all_refused = errors.iter().all(|(_, e)| {
        e.as_ref()
            .is_some_and(|e| e.kind() == ErrorKind::ConnectionRefused)
    });
    let all_timed_out = errors.iter().all(|(_, e)| e.is_none());
    let (detail, fix) = if all_refused {
        (
            format!(
                "nothing is listening on {hostport}: is the hub (or its reverse proxy) running? \
                 a firewall?"
            ),
            format!(
                "start the hub or its reverse proxy, and check the host and port in `hub_url` \
                 in {}",
                config_arg(opts)
            ),
        )
    } else if all_timed_out {
        (
            format!(
                "no answer from {hostport} within {}s",
                opts.timeout.as_secs()
            ),
            format!(
                "a firewall or the route to the hub is probably dropping the traffic: allow \
                 outbound TCP to port {} from this machine (or connect the VPN/network the hub \
                 is on); on a slow link retry with `keepnet-agent doctor --timeout 30`",
                t.port
            ),
        )
    } else {
        let why = errors
            .iter()
            .map(|(a, e)| match e {
                Some(e) => format!("{a}: {e}"),
                None => format!("{a}: timed out"),
            })
            .collect::<Vec<_>>()
            .join("; ");
        (
            format!("cannot connect to {hostport} ({why})"),
            format!(
                "check that this machine can reach the hub's network, and the host and port in \
                 `hub_url` in {}",
                config_arg(opts)
            ),
        )
    };
    (Check::fail(id, title, detail, fix), None)
}

/// The rustls error behind a failed handshake, if there is one.
fn rustls_error(e: &std::io::Error) -> Option<&rustls::Error> {
    e.get_ref()?.downcast_ref::<rustls::Error>()
}

/// `hub_tls`
async fn tls_check(
    opts: &DoctorOptions,
    cfg: &AgentConfig,
    t: &Target,
    stream: TcpStream,
) -> Check {
    let (id, title) = HUB_TLS;
    if !t.endpoints.is_secure() {
        return Check::skip(
            id,
            title,
            "skipped: hub_url is plain http (loopback development): there is no TLS to check",
        );
    }
    let config_file = config_arg(opts);
    let enroll_fix = |ca: &str| {
        format!(
            "{NEW_TOKEN}\n{}\nor set `ca_cert` in {config_file}",
            join_command(opts, &t.hub_url, &format!("--ca-cert {ca}"))
        )
    };
    let client = match tls::client_config(cfg.ca_cert.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            return Check::fail(
                id,
                title,
                format!("{e:#}"),
                match &cfg.ca_cert {
                    Some(_) => format!(
                        "fix the `ca_cert` path in {config_file} (a PEM file with the hub's CA \
                         certificate), or enroll again without it if the hub's certificate comes \
                         from a public CA"
                    ),
                    None => "this machine's certificate store couldn't be used".to_string(),
                },
            );
        }
    };
    let Ok(name) = ServerName::try_from(t.host.clone()) else {
        return Check::fail(
            id,
            title,
            format!("{:?} is not a valid server name", t.host),
            format!("correct `hub_url` in {config_file}"),
        );
    };
    let connector = TlsConnector::from(Arc::new(client));
    let result = tokio::time::timeout(opts.timeout, connector.connect(name, stream)).await;
    let err = match result {
        Err(_) => {
            return Check::fail(
                id,
                title,
                format!(
                    "the TLS handshake with {} took longer than {}s",
                    t.host,
                    opts.timeout.as_secs()
                ),
                format!(
                    "is the port serving https? Check the port in `hub_url` in {config_file}; \
                     on a slow link retry with `keepnet-agent doctor --timeout 30`"
                ),
            );
        }
        Ok(Ok(conn)) => {
            let version = match conn.get_ref().1.protocol_version() {
                Some(rustls::ProtocolVersion::TLSv1_3) => "TLS 1.3".to_string(),
                Some(rustls::ProtocolVersion::TLSv1_2) => "TLS 1.2".to_string(),
                Some(other) => format!("{other:?}"),
                None => "TLS".to_string(),
            };
            let ca = match &cfg.ca_cert {
                Some(p) => format!(", trusting the pinned CA {}", p.display()),
                None => String::new(),
            };
            return Check::ok(
                id,
                title,
                format!("verified for {} ({version}){ca}", t.host),
            );
        }
        Ok(Err(e)) => e,
    };

    use rustls::CertificateError as C;
    let ca_pinned = cfg.ca_cert.is_some();
    match rustls_error(&err) {
        Some(rustls::Error::InvalidCertificate(C::UnknownIssuer)) => {
            let detail = if ca_pinned {
                format!(
                    "{}'s certificate isn't signed by the pinned CA or a trusted public CA",
                    t.host
                )
            } else {
                format!(
                    "{}'s certificate isn't signed by a CA this machine trusts: the hub uses a \
                     private CA or a self-signed certificate",
                    t.host
                )
            };
            let fix = format!(
                "{}\nif the hub's certificate comes from a public CA, the hub may not be sending \
                 its intermediate certificates: give the hub the full chain file (its certificate \
                 followed by the intermediates) as its certificate",
                enroll_fix("<hub-ca.pem>")
            );
            Check::fail(id, title, detail, fix)
        }
        Some(rustls::Error::InvalidCertificate(
            C::NotValidForName | C::NotValidForNameContext { .. },
        )) => Check::fail(
            id,
            title,
            format!("the hub's certificate doesn't cover {}", t.host),
            format!(
                "use a name that is on the certificate in `hub_url` in {config_file}, or reissue \
                 the hub's certificate with {} in it",
                t.host
            ),
        ),
        Some(rustls::Error::InvalidCertificate(
            C::Expired | C::ExpiredContext { .. } | C::NotValidYet | C::NotValidYetContext { .. },
        )) => Check::fail(
            id,
            title,
            format!("the hub's certificate is not valid right now ({err})"),
            "renew the hub's certificate, and check that this machine's clock is correct \
             (a wrong date makes valid certificates look expired)",
        ),
        Some(rustls::Error::InvalidCertificate(other)) => Check::fail(
            id,
            title,
            format!("the hub's certificate was rejected ({other:?})"),
            format!(
                "reissue the hub's certificate, or enroll again with the right CA:\n{}",
                join_command(opts, &t.hub_url, "--ca-cert <hub-ca.pem>")
            ),
        ),
        Some(
            e @ (rustls::Error::InvalidMessage(_)
            | rustls::Error::PeerIncompatible(_)
            | rustls::Error::PeerMisbehaved(_)),
        ) => Check::fail(
            id,
            title,
            format!("{} didn't answer like an https server ({e})", t.host),
            format!(
                "is the port serving https? Check the host and port in `hub_url` in \
                 {config_file}; a plain-http hub must sit behind a reverse proxy that does TLS"
            ),
        ),
        _ if err.kind() == ErrorKind::UnexpectedEof => Check::fail(
            id,
            title,
            format!("{} closed the connection during the TLS handshake", t.host),
            format!(
                "is the port serving https? Check the host and port in `hub_url` in \
                 {config_file}; a reverse proxy or firewall may be closing the connection"
            ),
        ),
        _ => Check::fail(
            id,
            title,
            format!("the TLS handshake with {} failed: {err}", t.host),
            format!(
                "check that the hub (or its reverse proxy) serves https on the port in `hub_url` \
                 in {config_file}; see docs/self-hosting.md"
            ),
        ),
    }
}

/// `hub_auth`
async fn auth(opts: &DoctorOptions, cfg: &AgentConfig, t: &Target) -> Check {
    let (id, title) = HUB_AUTH;
    let config_file = config_arg(opts);
    let client = match tls::client_config(cfg.ca_cert.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            return Check::fail(
                id,
                title,
                format!("{e:#}"),
                format!("fix `ca_cert` in {config_file}"),
            );
        }
    };
    let connector = if t.endpoints.is_secure() {
        Connector::Rustls(Arc::new(client))
    } else {
        Connector::Plain
    };
    let connect_url = t.endpoints.connect_url();
    let mut request = match connect_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => {
            return Check::fail(
                id,
                title,
                format!("cannot build the connection request: {e}"),
                format!("correct `hub_url` in {config_file}"),
            );
        }
    };
    let Ok(mut value) = HeaderValue::from_str(&format!("Bearer {}", cfg.credential)) else {
        return Check::fail(
            id,
            title,
            "the credential in the config contains characters that can't be sent",
            format!("{NEW_TOKEN}\n{}", join_command(opts, &t.hub_url, "")),
        );
    };
    value.set_sensitive(true);
    request
        .headers_mut()
        .insert(tungstenite::http::header::AUTHORIZATION, value);

    let dial = connect_async_tls_with_config(request, None, true, Some(connector));
    let rejected_fix = format!(
        "{NEW_TOKEN}\n{}\n(re-enrolling keeps `read_only_paths` and `[index]`)",
        join_command(opts, &t.hub_url, "")
    );
    let proxy_fix = format!(
        "make the reverse proxy pass WebSocket upgrades (the Upgrade and Connection headers) \
         for {}; see docs/self-hosting.md",
        connect_url.path()
    );
    match tokio::time::timeout(opts.timeout, dial).await {
        Err(_) => Check::fail(
            id,
            title,
            format!(
                "the hub didn't finish the WebSocket handshake within {}s",
                opts.timeout.as_secs()
            ),
            format!("{proxy_fix}. On a slow link retry with `keepnet-agent doctor --timeout 30`"),
        ),
        Ok(Ok((mut ws, _response))) => {
            // Close without a hello: the hub registers a connection only
            // after the hello, so this never replaces the running agent's.
            let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
            Check::ok(id, title, "the hub accepted this agent's credential")
        }
        Ok(Err(tungstenite::Error::Http(resp))) => {
            let status = resp.status().as_u16();
            match status {
                401 | 403 => Check::fail(
                    id,
                    title,
                    format!(
                        "the hub rejected this agent's credential (HTTP {status}): the node was \
                         revoked or re-enrolled"
                    ),
                    rejected_fix,
                ),
                404 => Check::fail(
                    id,
                    title,
                    "HTTP 404: this isn't a Keepnet hub, or a reverse proxy doesn't forward \
                     /api/agent/v1/connect",
                    format!(
                        "check `hub_url` in {config_file} (include any path prefix the hub is \
                         served under) and the reverse proxy's rules; see docs/self-hosting.md"
                    ),
                ),
                300..=399 => {
                    let to = resp
                        .headers()
                        .get(tungstenite::http::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .map(|l| format!(" to {}", l.chars().take(200).collect::<String>()))
                        .unwrap_or_default();
                    Check::fail(
                        id,
                        title,
                        format!(
                            "the hub answered with a redirect{to} (HTTP {status}); the agent \
                             never follows redirects"
                        ),
                        format!(
                            "set `hub_url` in {config_file} to the final address (the one the \
                             redirect leads to)"
                        ),
                    )
                }
                500..=599 => Check::fail(
                    id,
                    title,
                    format!(
                        "HTTP {status}: a reverse proxy can't reach the hub, or the hub is failing"
                    ),
                    "check that the hub is running and healthy, and the reverse proxy's upstream \
                     address; the hub's log says more",
                ),
                _ => Check::fail(
                    id,
                    title,
                    format!(
                        "HTTP {status} instead of a WebSocket upgrade: a reverse proxy probably \
                         doesn't pass WebSocket upgrades"
                    ),
                    proxy_fix,
                ),
            }
        }
        Ok(Err(tungstenite::Error::Protocol(e))) => Check::fail(
            id,
            title,
            format!("the hub's answer wasn't a valid WebSocket upgrade ({e})"),
            proxy_fix,
        ),
        Ok(Err(e)) => Check::fail(
            id,
            title,
            format!("cannot open the WebSocket to the hub: {e}"),
            format!(
                "check the hub is up and `hub_url` in {config_file} is right; if a reverse proxy \
                 sits in front, it must pass WebSocket upgrades (see docs/self-hosting.md)"
            ),
        ),
    }
}
