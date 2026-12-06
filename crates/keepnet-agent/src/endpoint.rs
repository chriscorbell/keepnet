//! Hub URL rules: which schemes are allowed and where the agent connects.

use anyhow::{Result, bail};
use keepnet_proto::routes;
use reqwest::Url;
use std::net::IpAddr;

/// The URLs the agent uses, derived from the hub URL it enrolled with.
#[derive(Debug, Clone)]
pub struct HubEndpoints {
    base: Url,
    secure: bool,
}

impl HubEndpoints {
    /// Parses and checks a hub URL. Plain `http://` is accepted only when
    /// `allow_insecure_http` is set and the host is a loopback address.
    pub fn parse(hub_url: &str, allow_insecure_http: bool) -> Result<Self> {
        let mut url = Url::parse(hub_url.trim())
            .map_err(|e| anyhow::anyhow!("hub URL {hub_url:?} is not valid: {e}"))?;
        let Some(host) = url.host_str().map(str::to_owned) else {
            bail!("hub URL {hub_url:?} has no host");
        };
        let secure = match url.scheme() {
            "https" => true,
            "http" => {
                if !(allow_insecure_http && is_loopback_host(&host)) {
                    bail!(
                        "refusing to use plain http for {host}: use an https:// hub URL \
                         (--allow-insecure-http only works for loopback addresses such as 127.0.0.1)"
                    );
                }
                false
            }
            other => bail!("hub URL must start with https:// (found {other}://)"),
        };
        url.set_query(None);
        url.set_fragment(None);
        if !url.username().is_empty() || url.password().is_some() {
            bail!("hub URL must not contain a user name or password");
        }
        let trimmed = url.path().trim_end_matches('/').to_string();
        url.set_path(&trimmed);
        Ok(Self { base: url, secure })
    }

    /// True for `https`/`wss`.
    pub fn is_secure(&self) -> bool {
        self.secure
    }

    /// The hub URL without a trailing slash, as stored in the config.
    pub fn base_string(&self) -> String {
        self.base.as_str().trim_end_matches('/').to_string()
    }

    fn with_route(&self, route: &str) -> Url {
        let mut u = self.base.clone();
        let path = format!("{}{}", self.base.path().trim_end_matches('/'), route);
        u.set_path(&path);
        u
    }

    /// `POST` target for enrollment.
    pub fn join_url(&self) -> Url {
        self.with_route(routes::AGENT_JOIN)
    }

    /// WebSocket URL for the control connection.
    pub fn connect_url(&self) -> Url {
        let mut u = self.with_route(routes::AGENT_CONNECT);
        // http -> ws and https -> wss are both special-scheme changes, which
        // `set_scheme` allows.
        let scheme = if self.secure { "wss" } else { "ws" };
        u.set_scheme(scheme).expect("ws scheme change is allowed");
        u
    }

    /// `POST` target for one transfer's bytes.
    pub fn transfer_url(&self, transfer_id: &str) -> Url {
        let id =
            percent_encoding::utf8_percent_encode(transfer_id, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        self.with_route(&routes::fill(
            routes::AGENT_TRANSFER,
            &[("transfer_id", &id)],
        ))
    }
}

/// `localhost`, `127.0.0.0/8` and `::1`.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts() {
        for h in [
            "localhost",
            "LOCALHOST",
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "[::1]",
        ] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in [
            "hub.example.lan",
            "10.1.2.3",
            "192.168.1.1",
            "0.0.0.0",
            "localhost.example.com",
        ] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn scheme_rules() {
        assert!(HubEndpoints::parse("https://hub.example.lan", false).is_ok());
        assert!(HubEndpoints::parse("https://hub.example.lan", true).is_ok());
        assert!(HubEndpoints::parse("http://127.0.0.1:7340", true).is_ok());
        assert!(HubEndpoints::parse("http://localhost:7340", true).is_ok());
        assert!(HubEndpoints::parse("http://[::1]:7340", true).is_ok());
        // Not allowed without the flag, or off loopback even with it.
        let e = HubEndpoints::parse("http://127.0.0.1:7340", false).unwrap_err();
        assert!(e.to_string().contains("plain http"), "{e}");
        assert!(HubEndpoints::parse("http://hub.example.lan", true).is_err());
        assert!(HubEndpoints::parse("ftp://hub.example.lan", true).is_err());
        assert!(HubEndpoints::parse("not a url", true).is_err());
        assert!(HubEndpoints::parse("https://user:pw@hub.example.lan", false).is_err());
    }

    #[test]
    fn urls_keep_path_prefix() {
        let e = HubEndpoints::parse("https://hub.example.lan/keepnet/", false).unwrap();
        assert_eq!(e.base_string(), "https://hub.example.lan/keepnet");
        assert_eq!(
            e.join_url().as_str(),
            "https://hub.example.lan/keepnet/api/agent/v1/join"
        );
        assert_eq!(
            e.connect_url().as_str(),
            "wss://hub.example.lan/keepnet/api/agent/v1/connect"
        );
        assert_eq!(
            e.transfer_url("a/b c").as_str(),
            "https://hub.example.lan/keepnet/api/agent/v1/transfers/a%2Fb%20c"
        );
        let e = HubEndpoints::parse("http://127.0.0.1:47340?x=1#y", true).unwrap();
        assert_eq!(
            e.connect_url().as_str(),
            "ws://127.0.0.1:47340/api/agent/v1/connect"
        );
        assert!(!e.is_secure());
    }
}
