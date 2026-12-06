//! Hub configuration: a TOML file, overridden by environment variables.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

/// Hub settings. Every field but `search_tuning` can be set in the TOML file
/// and overridden by a `KEEPNET_*` environment variable (see
/// [`Config::apply_env`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address to listen on. Port 0 picks a free port (tests).
    pub listen: SocketAddr,
    /// URL browsers and agents use to reach the hub. Used in join commands
    /// and to decide whether cookies get the `Secure` attribute.
    pub public_url: String,
    /// Holds `keepnet.db`.
    pub data_dir: PathBuf,
    /// Built web UI. Unset: try `./web/dist`, else a "web UI not built" page.
    pub ui_dir: Option<PathBuf>,
    /// Preview cache size limit.
    pub preview_cache_mb: u64,
    /// Days to keep trashed items; older ones are purged hourly (0 keeps them).
    pub trash_days: u32,
    /// Seconds a shutdown waits for file changes already running (trash,
    /// restore, purge, uploads, the last steps of a transfer) before it
    /// closes the node connections anyway (`KEEPNET_SHUTDOWN_GRACE_SECS`).
    pub shutdown_grace_secs: u64,
    /// Reports `dev_mode: true` in `GET /api/v1/session` and logs a warning at
    /// startup. No other behavior changes; `scripts/dev.sh` sets it.
    pub dev_mode: bool,
    /// Drop `Secure` from cookies even when `public_url` is not loopback http.
    pub insecure_cookies: bool,
    /// Take the client IP from `X-Forwarded-For` (behind a reverse proxy).
    pub trust_forwarded_for: bool,
    /// Preview tools and limits (`[previews]`).
    pub previews: crate::preview::PreviewConfig,
    /// Serve HTTPS with this certificate (`[tls]`). Unset: plain http, for
    /// use behind a TLS-terminating reverse proxy or on loopback.
    pub tls: Option<TlsConfig>,
    /// Search time limits and plan knobs. Not read from the file or the
    /// environment: tests that check what a search finds, not how fast, give
    /// it more time than a loaded test machine might leave the defaults.
    #[serde(skip)]
    pub search_tuning: crate::index::search::Tuning,
    /// Copies and moves between nodes (`[transfers]`).
    pub transfers: TransfersConfig,
    /// Where this hub's source code is published (`KEEPNET_SOURCE_URL`), shown
    /// as a "Source" link in the web UI to meet the AGPL's offer-the-source
    /// duty for modified versions. Must start with `http://` or `https://`.
    /// Unset (or blank): the address baked in at build time, if any; else no
    /// link. See [`Config::effective_source_url`].
    pub source_url: Option<String>,
}

/// Limits for copies and moves between nodes (`[transfers]`, M5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransfersConfig {
    /// Files streaming between nodes at once, across every job
    /// (`KEEPNET_TRANSFERS_MAX_ACTIVE`). At least 1.
    pub max_active: usize,
    /// Files streaming at once that involve any one node, as source or
    /// destination (`KEEPNET_TRANSFERS_PER_NODE`). At least 1.
    pub per_node: usize,
    /// Bandwidth limit for all transfers together, in bytes per second; 0
    /// is unlimited (`KEEPNET_TRANSFERS_MAX_BYTES_PER_SEC`).
    pub max_bytes_per_sec: u64,
}

impl Default for TransfersConfig {
    fn default() -> Self {
        Self {
            max_active: 4,
            per_node: 2,
            max_bytes_per_sec: 0,
        }
    }
}

impl TransfersConfig {
    /// Applies `KEEPNET_TRANSFERS_*` overrides.
    pub fn apply_env(&mut self, get: &impl Fn(&str) -> Option<String>) -> Result<()> {
        let nonempty = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        if let Some(v) = nonempty("KEEPNET_TRANSFERS_MAX_ACTIVE") {
            self.max_active = v.trim().parse().context("KEEPNET_TRANSFERS_MAX_ACTIVE")?;
        }
        if let Some(v) = nonempty("KEEPNET_TRANSFERS_PER_NODE") {
            self.per_node = v.trim().parse().context("KEEPNET_TRANSFERS_PER_NODE")?;
        }
        if let Some(v) = nonempty("KEEPNET_TRANSFERS_MAX_BYTES_PER_SEC") {
            self.max_bytes_per_sec = v
                .trim()
                .parse()
                .context("KEEPNET_TRANSFERS_MAX_BYTES_PER_SEC")?;
        }
        Ok(())
    }

    /// `max_active` and `per_node` must allow at least one stream.
    pub fn validate(&self) -> Result<()> {
        if self.max_active < 1 {
            bail!("[transfers] max_active (KEEPNET_TRANSFERS_MAX_ACTIVE) must be at least 1");
        }
        if self.per_node < 1 {
            bail!("[transfers] per_node (KEEPNET_TRANSFERS_PER_NODE) must be at least 1");
        }
        Ok(())
    }
}

/// The hub's own TLS certificate (`[tls]`). Both files are PEM and are
/// re-read on SIGHUP and when they change on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// Certificate chain, leaf first.
    pub cert: PathBuf,
    /// Private key (PKCS#8, PKCS#1 or SEC1).
    pub key: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 7340)),
            public_url: "http://127.0.0.1:7340".to_string(),
            data_dir: PathBuf::from("./data"),
            ui_dir: None,
            preview_cache_mb: 10240,
            trash_days: 30,
            shutdown_grace_secs: 30,
            dev_mode: false,
            insecure_cookies: false,
            trust_forwarded_for: false,
            previews: Default::default(),
            tls: None,
            search_tuning: Default::default(),
            transfers: TransfersConfig::default(),
            source_url: None,
        }
    }
}

/// The source address baked in at build time (`KEEPNET_SOURCE_URL` set while
/// compiling), if any. Release images set it; dev builds don't.
const BAKED_SOURCE_URL: Option<&str> = option_env!("KEEPNET_SOURCE_URL");

/// True for a non-empty http(s) address: the only kind the UI may link to.
fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// `value` trimmed, or `None` when blank.
fn nonblank(value: &str) -> Option<&str> {
    Some(value.trim()).filter(|v| !v.is_empty())
}

/// The source address to show: `configured` when it is set and an http(s)
/// address, else `baked`, else none. Blank values count as unset.
pub fn resolve_source_url(configured: Option<&str>, baked: Option<&str>) -> Option<String> {
    configured
        .and_then(nonblank)
        .filter(|u| is_http_url(u))
        .or_else(|| baked.and_then(nonblank).filter(|u| is_http_url(u)))
        .map(str::to_string)
}

impl Config {
    /// Loads the config: defaults, then the TOML file (when a path is given;
    /// it must exist), then environment variables.
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let mut config = match path {
            Some(p) => {
                let text = std::fs::read_to_string(p)
                    .with_context(|| format!("reading config file {}", p.display()))?;
                toml::from_str::<Config>(&text)
                    .with_context(|| format!("parsing config file {}", p.display()))?
            }
            None => Config::default(),
        };
        config.apply_env(|k| std::env::var(k).ok())?;
        config.validate()?;
        Ok(config)
    }

    /// A config for tests: loopback with a random port, data in `data_dir`.
    pub fn for_tests(data_dir: impl Into<PathBuf>) -> Config {
        Config {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            data_dir: data_dir.into(),
            ..Config::default()
        }
    }

    /// Applies `KEEPNET_*` overrides using `get` to read variables.
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> Result<()> {
        let nonempty = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        let flag = |k: &str| -> Result<Option<bool>> {
            match nonempty(k) {
                None => Ok(None),
                Some(v) => match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Ok(Some(true)),
                    "0" | "false" | "no" | "off" => Ok(Some(false)),
                    _ => bail!("{k} must be true or false, got {v:?}"),
                },
            }
        };
        if let Some(v) = nonempty("KEEPNET_LISTEN") {
            self.listen = v.trim().parse().with_context(|| {
                format!("KEEPNET_LISTEN {v:?} is not an address like 127.0.0.1:7340")
            })?;
        }
        if let Some(v) = nonempty("KEEPNET_PUBLIC_URL") {
            self.public_url = v.trim().to_string();
        }
        if let Some(v) = nonempty("KEEPNET_DATA_DIR") {
            self.data_dir = PathBuf::from(v.trim());
        }
        if let Some(v) = nonempty("KEEPNET_UI_DIR") {
            self.ui_dir = Some(PathBuf::from(v.trim()));
        }
        if let Some(v) = nonempty("KEEPNET_PREVIEW_CACHE_MB") {
            self.preview_cache_mb = v.trim().parse().context("KEEPNET_PREVIEW_CACHE_MB")?;
        }
        if let Some(v) = nonempty("KEEPNET_TRASH_DAYS") {
            self.trash_days = v.trim().parse().context("KEEPNET_TRASH_DAYS")?;
        }
        if let Some(v) = nonempty("KEEPNET_SHUTDOWN_GRACE_SECS") {
            self.shutdown_grace_secs = v.trim().parse().context("KEEPNET_SHUTDOWN_GRACE_SECS")?;
        }
        if let Some(v) = flag("KEEPNET_DEV_MODE")? {
            self.dev_mode = v;
        }
        if let Some(v) = flag("KEEPNET_INSECURE_COOKIES")? {
            self.insecure_cookies = v;
        }
        if let Some(v) = flag("KEEPNET_TRUST_FORWARDED_FOR")? {
            self.trust_forwarded_for = v;
        }
        match (nonempty("KEEPNET_TLS_CERT"), nonempty("KEEPNET_TLS_KEY")) {
            (Some(cert), Some(key)) => {
                self.tls = Some(TlsConfig {
                    cert: PathBuf::from(cert.trim()),
                    key: PathBuf::from(key.trim()),
                });
            }
            (Some(_), None) => bail!(
                "KEEPNET_TLS_CERT is set but KEEPNET_TLS_KEY is not: set both (or neither) to serve HTTPS"
            ),
            (None, Some(_)) => bail!(
                "KEEPNET_TLS_KEY is set but KEEPNET_TLS_CERT is not: set both (or neither) to serve HTTPS"
            ),
            (None, None) => {}
        }
        if let Some(v) = nonempty("KEEPNET_SOURCE_URL") {
            self.source_url = Some(v.trim().to_string());
        }
        self.previews.apply_env(&get)?;
        self.transfers.apply_env(&get)?;
        Ok(())
    }

    /// Checks values that can't be expressed in the types.
    pub fn validate(&self) -> Result<()> {
        let url = self.public_url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            bail!("public_url must start with http:// or https://, got {url:?}");
        }
        if self.tls.is_some() && !url.starts_with("https://") {
            bail!(
                "the hub serves HTTPS ([tls] or KEEPNET_TLS_CERT is set), so public_url must start with https://, got {url:?}: \
                 set public_url (KEEPNET_PUBLIC_URL) to the address people use to reach the hub, like https://hub.example.lan:7340"
            );
        }
        if let Some(source) = self.source_url.as_deref().and_then(nonblank)
            && !is_http_url(source)
        {
            bail!(
                "source_url (KEEPNET_SOURCE_URL) must start with http:// or https://, got {source:?}"
            );
        }
        self.previews.validate()?;
        self.transfers.validate()?;
        Ok(())
    }

    /// The address of this hub's source code to show in the UI: `source_url`
    /// when set, else the one baked in at build time, else `None`.
    pub fn effective_source_url(&self) -> Option<String> {
        resolve_source_url(self.source_url.as_deref(), BAKED_SOURCE_URL)
    }

    /// Path of the SQLite database.
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("keepnet.db")
    }

    /// The file index: derived data, safe to delete (agents re-send it).
    pub fn index_db_path(&self) -> PathBuf {
        self.data_dir.join("index.db")
    }

    /// `public_url` without a trailing slash.
    pub fn public_base(&self) -> &str {
        self.public_url.trim().trim_end_matches('/')
    }

    /// True when `public_url` is plain `http://` on a loopback host.
    pub fn public_url_is_loopback_http(&self) -> bool {
        let url = self.public_base();
        url.starts_with("http://") && host_is_loopback(url)
    }

    /// Whether session cookies carry the `Secure` attribute.
    pub fn cookie_secure(&self) -> bool {
        !(self.insecure_cookies || self.public_url_is_loopback_http())
    }
}

/// True when the host of `url` is `localhost` or a loopback IP address.
pub fn host_is_loopback(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn defaults_match_the_documented_table() {
        let c = Config::default();
        assert_eq!(c.listen.to_string(), "127.0.0.1:7340");
        assert_eq!(c.public_url, "http://127.0.0.1:7340");
        assert_eq!(c.data_dir, PathBuf::from("./data"));
        assert_eq!(c.preview_cache_mb, 10240);
        assert_eq!(c.trash_days, 30);
        assert_eq!(c.shutdown_grace_secs, 30);
        assert!(!c.dev_mode && !c.insecure_cookies && !c.trust_forwarded_for);
        assert!(c.ui_dir.is_none());
        assert!(c.source_url.is_none());
    }

    #[test]
    fn source_url_from_file_and_env() {
        let mut c: Config =
            toml::from_str("source_url = \"https://git.example.org/you/keepnet\"").unwrap();
        assert_eq!(
            c.source_url.as_deref(),
            Some("https://git.example.org/you/keepnet")
        );
        assert!(c.validate().is_ok());
        // Env overrides the file; a blank value doesn't.
        c.apply_env(|k| (k == "KEEPNET_SOURCE_URL").then(|| "  ".to_string()))
            .unwrap();
        assert_eq!(
            c.source_url.as_deref(),
            Some("https://git.example.org/you/keepnet")
        );
        c.apply_env(|k| (k == "KEEPNET_SOURCE_URL").then(|| " http://src.example.lan/k ".into()))
            .unwrap();
        assert_eq!(c.source_url.as_deref(), Some("http://src.example.lan/k"));
        let mut none = Config::default();
        none.apply_env(|_| None).unwrap();
        assert!(none.source_url.is_none());
    }

    #[test]
    fn source_url_must_be_http() {
        let mut c = Config::default();
        for bad in [
            "javascript:alert(1)",
            "ftp://x.example.org",
            "git.example.org/you/keepnet",
            "data:text/html,x",
        ] {
            c.source_url = Some(bad.to_string());
            let err = c.validate().unwrap_err().to_string();
            assert!(err.contains("source_url"), "{bad}: {err}");
        }
        for ok in [
            "http://git.example.org/x",
            "https://git.example.org/x",
            "",
            "   ",
        ] {
            c.source_url = Some(ok.to_string());
            assert!(c.validate().is_ok(), "{ok:?}");
        }
        c.source_url = None;
        assert!(c.validate().is_ok());
    }

    #[test]
    fn source_url_falls_back_to_the_baked_value() {
        let cfg = Some("https://cfg.example.org/k");
        let baked = Some("https://baked.example.org/k");
        // The configured value wins.
        assert_eq!(
            resolve_source_url(cfg, baked).as_deref(),
            Some("https://cfg.example.org/k")
        );
        // Unset or blank configured value: the baked one.
        for unset in [None, Some(""), Some("   ")] {
            assert_eq!(
                resolve_source_url(unset, baked).as_deref(),
                Some("https://baked.example.org/k")
            );
        }
        // Whitespace is trimmed.
        assert_eq!(
            resolve_source_url(Some(" https://cfg.example.org/k\n"), None).as_deref(),
            Some("https://cfg.example.org/k")
        );
        // Nothing, blank or not an http(s) address: no link.
        assert_eq!(resolve_source_url(None, None), None);
        assert_eq!(resolve_source_url(Some(""), Some("  ")), None);
        assert_eq!(resolve_source_url(None, Some("javascript:alert(1)")), None);
        assert_eq!(
            resolve_source_url(
                Some("javascript:alert(1)"),
                Some("https://baked.example.org/k")
            )
            .as_deref(),
            Some("https://baked.example.org/k"),
            "an unusable configured value never reaches the UI"
        );
    }

    #[test]
    fn file_then_env() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hub.toml");
        std::fs::write(
            &p,
            "listen = \"127.0.0.1:9000\"\ndev_mode = true\ntrash_days = 7\n",
        )
        .unwrap();
        let mut c = toml::from_str::<Config>(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(c.listen.port(), 9000);
        assert!(c.dev_mode);
        let env: HashMap<&str, &str> = [
            ("KEEPNET_LISTEN", "127.0.0.1:9100"),
            ("KEEPNET_DEV_MODE", "false"),
            ("KEEPNET_PUBLIC_URL", "https://hub.example.lan"),
            ("KEEPNET_UI_DIR", "/srv/ui"),
            ("KEEPNET_TRUST_FORWARDED_FOR", "1"),
            ("KEEPNET_SHUTDOWN_GRACE_SECS", "12"),
        ]
        .into_iter()
        .collect();
        c.apply_env(|k| env.get(k).map(|v| v.to_string())).unwrap();
        assert_eq!(c.listen.port(), 9100);
        assert!(!c.dev_mode);
        assert!(c.trust_forwarded_for);
        assert_eq!(c.public_url, "https://hub.example.lan");
        assert_eq!(c.ui_dir, Some(PathBuf::from("/srv/ui")));
        assert_eq!(c.trash_days, 7);
        assert_eq!(c.shutdown_grace_secs, 12);
        assert!(Config::load(Some(&p)).is_ok());
        assert!(Config::load(Some(&dir.path().join("missing.toml"))).is_err());
    }

    #[test]
    fn bad_env_values_are_errors() {
        let mut c = Config::default();
        assert!(
            c.apply_env(|k| (k == "KEEPNET_DEV_MODE").then(|| "maybe".into()))
                .is_err()
        );
        assert!(
            c.apply_env(|k| (k == "KEEPNET_LISTEN").then(|| "nope".into()))
                .is_err()
        );
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Config>("lisen = \"x\"").is_err());
    }

    #[test]
    fn tls_from_file_and_env() {
        let c: Config = toml::from_str(
            "public_url = \"https://h.example.lan\"\n[tls]\ncert = \"/c.pem\"\nkey = \"/k.pem\"\n",
        )
        .unwrap();
        assert_eq!(
            c.tls,
            Some(TlsConfig {
                cert: "/c.pem".into(),
                key: "/k.pem".into()
            })
        );
        assert!(c.validate().is_ok());
        assert!(toml::from_str::<Config>("[tls]\ncert = \"/c.pem\"").is_err());
        assert!(toml::from_str::<Config>("[tls]\ncert = \"/c\"\nkey = \"/k\"\nx = 1").is_err());

        // Env overrides the file.
        let mut c = c;
        let env: HashMap<&str, &str> = [
            ("KEEPNET_TLS_CERT", "/e.pem"),
            ("KEEPNET_TLS_KEY", "/e.key"),
        ]
        .into_iter()
        .collect();
        c.apply_env(|k| env.get(k).map(|v| v.to_string())).unwrap();
        assert_eq!(c.tls.as_ref().unwrap().cert, PathBuf::from("/e.pem"));
        assert_eq!(c.tls.as_ref().unwrap().key, PathBuf::from("/e.key"));

        // Both or neither.
        for (k, missing) in [
            ("KEEPNET_TLS_CERT", "KEEPNET_TLS_KEY"),
            ("KEEPNET_TLS_KEY", "KEEPNET_TLS_CERT"),
        ] {
            let mut c = Config::default();
            let err = c
                .apply_env(|name| (name == k).then(|| "/x".to_string()))
                .unwrap_err()
                .to_string();
            assert!(err.contains(missing), "{err}");
        }
        let mut c = Config::default();
        c.apply_env(|k| (k == "KEEPNET_TLS_CERT").then(|| "  ".to_string()))
            .unwrap();
        assert!(c.tls.is_none(), "blank counts as unset");
    }

    #[test]
    fn tls_requires_an_https_public_url() {
        let mut c = Config {
            tls: Some(TlsConfig {
                cert: "/c.pem".into(),
                key: "/k.pem".into(),
            }),
            ..Config::default()
        };
        let err = c.validate().unwrap_err().to_string();
        assert!(
            err.contains("https://") && err.contains("KEEPNET_PUBLIC_URL"),
            "{err}"
        );
        c.public_url = "https://hub.example.lan:7340".into();
        assert!(c.validate().is_ok());
    }

    #[test]
    fn transfers_from_file_and_env() {
        let c: Config =
            toml::from_str("[transfers]\nmax_active = 6\nper_node = 3\nmax_bytes_per_sec = 1000\n")
                .unwrap();
        assert_eq!(
            c.transfers,
            TransfersConfig {
                max_active: 6,
                per_node: 3,
                max_bytes_per_sec: 1000
            }
        );
        assert!(toml::from_str::<Config>("[transfers]\nbogus = 1").is_err());
        let mut c = c;
        let env: HashMap<&str, &str> = [
            ("KEEPNET_TRANSFERS_MAX_ACTIVE", "2"),
            ("KEEPNET_TRANSFERS_PER_NODE", " 1 "),
            ("KEEPNET_TRANSFERS_MAX_BYTES_PER_SEC", "5242880"),
        ]
        .into_iter()
        .collect();
        c.apply_env(|k| env.get(k).map(|v| v.to_string())).unwrap();
        assert_eq!(c.transfers.max_active, 2);
        assert_eq!(c.transfers.per_node, 1);
        assert_eq!(c.transfers.max_bytes_per_sec, 5_242_880);
        assert!(c.validate().is_ok());
        // Blank counts as unset.
        let mut c = Config::default();
        c.apply_env(|k| (k == "KEEPNET_TRANSFERS_MAX_ACTIVE").then(|| "  ".to_string()))
            .unwrap();
        assert_eq!(c.transfers, TransfersConfig::default());
    }

    #[test]
    fn transfers_limits_are_validated() {
        let mut c = Config::default();
        assert_eq!(c.transfers, TransfersConfig::default());
        assert!(c.validate().is_ok());
        for bad in ["0", "-1", "many"] {
            let mut c = Config::default();
            let r = c.apply_env(|k| (k == "KEEPNET_TRANSFERS_PER_NODE").then(|| bad.to_string()));
            if r.is_ok() {
                assert!(c.validate().is_err(), "{bad}");
            }
        }
        c.transfers.max_active = 0;
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("KEEPNET_TRANSFERS_MAX_ACTIVE"), "{err}");
        c.transfers.max_active = 1;
        c.transfers.per_node = 0;
        assert!(c.validate().is_err());
        c.transfers.per_node = 1;
        c.transfers.max_bytes_per_sec = 0;
        assert!(c.validate().is_ok(), "0 bytes per second means unlimited");
    }

    #[test]
    fn cookie_secure_rules() {
        let mut c = Config::default();
        assert!(!c.cookie_secure(), "loopback http is not secure");
        c.public_url = "https://hub.example.lan".into();
        assert!(c.cookie_secure());
        c.public_url = "http://hub.example.lan:7340".into();
        assert!(c.cookie_secure(), "plain http on a real host keeps Secure");
        c.insecure_cookies = true;
        assert!(!c.cookie_secure());
    }

    #[test]
    fn loopback_hosts() {
        for ok in [
            "http://127.0.0.1:7340",
            "http://localhost",
            "http://[::1]:80/x",
            "http://user@127.0.0.2/",
        ] {
            assert!(host_is_loopback(ok), "{ok}");
        }
        for bad in [
            "http://hub.example.lan",
            "https://10.1.2.3:7340",
            "http://localhost.example.com",
        ] {
            assert!(!host_is_loopback(bad), "{bad}");
        }
    }
}
