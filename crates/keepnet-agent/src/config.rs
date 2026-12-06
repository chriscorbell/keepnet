//! The agent's config file (TOML): where the hub is and how to authenticate.

use crate::endpoint::HubEndpoints;
use crate::readonly::ReadOnlyPaths;
use anyhow::{Context, Result, bail};
use keepnet_proto::path;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Contents of `agent.toml`. Written by `keepnet-agent join`, read by `run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Base URL the agent enrolled with. It connects only here.
    pub hub_url: String,
    pub node_id: String,
    pub node_name: String,
    /// `kac_<node id>.<secret>`; keep this file private.
    pub credential: String,
    /// Allow plain `http://`. Honored only when the hub host is loopback.
    #[serde(default)]
    pub allow_insecure_http: bool,
    /// Extra trust anchor (PEM) for the hub's certificate, pinned at join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<PathBuf>,
    /// Paths the agent refuses to write under (enforced from M4 on).
    #[serde(default)]
    pub read_only_paths: Vec<String>,
    /// Machine-level indexing knobs (the `[index]` table). The ignore list
    /// and network-mount opt-ins live on the hub.
    #[serde(default, skip_serializing_if = "IndexConfig::is_default")]
    pub index: IndexConfig,
}

/// The `[index]` table of the agent config. Every field is optional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    /// `false`: answer the hub's start request with mode `disabled`.
    pub enabled: bool,
    /// Native absolute paths that replace the default scope (every local
    /// filesystem; every fixed drive on Windows). Used by dev setups, tests
    /// and containers.
    pub roots: Vec<String>,
    /// Linux: most per-folder inotify watches to hold (the kernel's
    /// `max_user_watches` caps it as well).
    pub max_watches: usize,
    /// How often folders without a live watch and opted-in network mounts
    /// are rescanned.
    pub rescan_interval_mins: u64,
    /// How often everything is rescanned to catch missed events.
    pub full_scan_hours: u64,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            roots: Vec::new(),
            max_watches: 65536,
            rescan_interval_mins: 60,
            full_scan_hours: 24,
        }
    }
}

impl IndexConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The configured roots as canonical wire paths.
    pub fn wire_roots(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for r in &self.roots {
            let wire = crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, r)
                .with_context(|| format!("[index] roots: {r:?} is not an absolute path"))?;
            if !out.contains(&wire) {
                out.push(wire);
            }
        }
        Ok(out)
    }

    fn validate(&self) -> Result<()> {
        self.wire_roots()?;
        if self.max_watches == 0 {
            bail!("[index] max_watches must be at least 1");
        }
        if self.rescan_interval_mins == 0 {
            bail!("[index] rescan_interval_mins must be at least 1");
        }
        if self.full_scan_hours == 0 {
            bail!("[index] full_scan_hours must be at least 1");
        }
        Ok(())
    }
}

impl AgentConfig {
    /// Reads and validates a config file.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!(
                "cannot read the agent config {} (run `keepnet-agent join` first)",
                path.display()
            )
        })?;
        let cfg: AgentConfig = toml::from_str(&text)
            .with_context(|| format!("the agent config {} is not valid", path.display()))?;
        cfg.validate()
            .with_context(|| format!("the agent config {} is not usable", path.display()))?;
        Ok(cfg)
    }

    /// Checks every field the agent relies on.
    pub fn validate(&self) -> Result<()> {
        self.endpoints()?;
        path::validate_node_name(&self.node_name)
            .map_err(|e| anyhow::anyhow!("node_name {:?}: {e}", self.node_name))?;
        if self.node_id.trim().is_empty() {
            bail!("node_id is empty");
        }
        if self.credential.trim().is_empty() {
            bail!("credential is empty");
        }
        ReadOnlyPaths::new(&self.read_only_paths).map_err(anyhow::Error::msg)?;
        self.index.validate()?;
        Ok(())
    }

    /// The hub URLs, with the http/loopback rules applied.
    pub fn endpoints(&self) -> Result<HubEndpoints> {
        HubEndpoints::parse(&self.hub_url, self.allow_insecure_http)
    }

    /// The configured read-only paths as a matcher.
    pub fn read_only(&self) -> Result<ReadOnlyPaths> {
        ReadOnlyPaths::new(&self.read_only_paths).map_err(anyhow::Error::msg)
    }

    /// True when a write to `wire_path` must be refused.
    pub fn is_read_only(&self, wire_path: &str) -> bool {
        match self.read_only() {
            Ok(m) => m.is_read_only(wire_path),
            Err(_) => true,
        }
    }

    /// Writes the config atomically (temp file + rename), mode 0600 in a 0700
    /// directory on Unix. On Windows the file lives under the per-user
    /// `%APPDATA%`; tightening its ACL is a later item.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("cannot encode the agent config")?;
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => PathBuf::from("."),
        };
        create_private_dir(&dir)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "agent.toml".into());
        let tmp = dir.join(format!(".{name}.tmp-{:08x}", rand::random::<u32>()));
        let result = (|| -> Result<()> {
            let mut f = open_private(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result.with_context(|| format!("cannot write the agent config {}", path.display()))
    }
}

#[cfg(unix)]
pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))
}

#[cfg(not(unix))]
pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))
}

#[cfg(unix)]
pub(crate) fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
pub(crate) fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// `keepnet/agent.toml` in the OS's per-user config folder: `~/.config` on
/// Linux (honoring `XDG_CONFIG_HOME`), `~/Library/Application Support` on
/// macOS, `%APPDATA%` on Windows.
pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("keepnet")
        .join("agent.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> AgentConfig {
        AgentConfig {
            hub_url: "https://hub.example.lan".into(),
            node_id: "0b0c2c1e-1111-4222-8333-444455556666".into(),
            node_name: "node-a".into(),
            credential: "kac_0b0c.secret".into(),
            allow_insecure_http: false,
            ca_cert: Some(PathBuf::from("/etc/keepnet/hub-ca.pem")),
            read_only_paths: vec!["/srv/data/backup".into()],
            index: IndexConfig::default(),
        }
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("agent.toml");
        let cfg = sample();
        cfg.save(&path).unwrap();
        assert_eq!(AgentConfig::load(&path).unwrap(), cfg);
        // Saving again replaces the file and leaves no temp files behind.
        let mut cfg2 = cfg.clone();
        cfg2.credential = "kac_0b0c.other".into();
        cfg2.save(&path).unwrap();
        assert_eq!(AgentConfig::load(&path).unwrap(), cfg2);
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn permissions_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b").join("agent.toml");
        sample().save(&path).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        // Overwriting keeps the file private.
        sample().save(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn defaults_and_optional_fields() {
        let text = r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
        "#;
        let cfg: AgentConfig = toml::from_str(text).unwrap();
        assert!(!cfg.allow_insecure_http);
        assert!(cfg.ca_cert.is_none());
        assert!(cfg.read_only_paths.is_empty());
        assert_eq!(cfg.index, IndexConfig::default());
        cfg.validate().unwrap();
        let out = toml::to_string_pretty(&cfg).unwrap();
        assert!(!out.contains("ca_cert"), "{out}");
        assert!(!out.contains("[index]"), "{out}");
    }

    #[test]
    fn index_table_defaults_and_round_trip() {
        let d = IndexConfig::default();
        assert!(d.enabled && d.roots.is_empty());
        assert_eq!(
            (d.max_watches, d.rescan_interval_mins, d.full_scan_hours),
            (65536, 60, 24)
        );
        // A partial table fills the rest with defaults.
        let text = r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            [index]
            roots = ["/srv/data"]
            full_scan_hours = 6
        "#;
        let cfg: AgentConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.index.roots, ["/srv/data"]);
        assert_eq!(cfg.index.full_scan_hours, 6);
        assert_eq!(cfg.index.max_watches, 65536);
        assert!(cfg.index.enabled);
        cfg.validate().unwrap();
        assert_eq!(cfg.index.wire_roots().unwrap(), ["/srv/data"]);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.toml");
        cfg.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[index]"), "{saved}");
        assert_eq!(AgentConfig::load(&path).unwrap(), cfg);
    }

    #[test]
    fn index_table_validation() {
        let mut c = sample();
        c.index.roots = vec!["relative/path".into()];
        assert!(c.validate().is_err());
        let mut c = sample();
        c.index.max_watches = 0;
        assert!(c.validate().is_err());
        let mut c = sample();
        c.index.rescan_interval_mins = 0;
        assert!(c.validate().is_err());
        let mut c = sample();
        c.index.full_scan_hours = 0;
        assert!(c.validate().is_err());
        let mut c = sample();
        c.index.enabled = false;
        c.validate().unwrap();
    }

    #[test]
    fn validation_catches_bad_values() {
        let mut c = sample();
        c.hub_url = "http://hub.example.lan".into();
        c.allow_insecure_http = true;
        assert!(c.validate().is_err(), "insecure http off loopback");
        let mut c = sample();
        c.node_name = "Bad Name".into();
        assert!(c.validate().is_err());
        let mut c = sample();
        c.credential = " ".into();
        assert!(c.validate().is_err());
        let mut c = sample();
        c.read_only_paths = vec!["relative".into()];
        assert!(c.validate().is_err());
        let mut c = sample();
        c.hub_url = "http://127.0.0.1:1".into();
        assert!(c.validate().is_err(), "http without the flag");
        c.allow_insecure_http = true;
        c.validate().unwrap();
    }

    #[test]
    fn load_reports_missing_file() {
        let err = AgentConfig::load(Path::new("/nonexistent/agent.toml")).unwrap_err();
        assert!(format!("{err:#}").contains("keepnet-agent join"), "{err:#}");
    }

    #[test]
    fn read_only_convenience() {
        let cfg = sample();
        assert!(cfg.is_read_only("/srv/data/backup/x"));
        assert!(!cfg.is_read_only("/srv/data/other"));
    }

    #[test]
    fn default_path_ends_with_keepnet_agent_toml() {
        let p = default_config_path();
        assert!(p.ends_with(Path::new("keepnet").join("agent.toml")));
    }
}
