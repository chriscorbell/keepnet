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
    /// Paths the agent refuses to write under. The agent enforces this for
    /// every write, including the source of a move, rename or trash.
    #[serde(default)]
    pub read_only_paths: Vec<String>,
    /// Folders (absolute native paths) where the agent may keep a
    /// `.keepnet-trash` folder, tried before the volume root and the home
    /// folder for items on the same filesystem. Useful when volume roots
    /// aren't writable (a network share, a container mount).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trash_roots: Vec<String>,
    /// Keep trash only in `trash_roots`: never at a volume root or in the
    /// home folder (items elsewhere can't be trashed). For tests and
    /// development setups.
    #[serde(default, skip_serializing_if = "is_false")]
    pub trash_roots_only: bool,
    /// The folder the UI opens this machine at (absolute native path). The
    /// owner's own "Set as start folder" choice wins over it; without either
    /// the UI opens the home folder, else `/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_path: Option<String>,
    /// Extra sidebar shortcuts, listed after the default places (`[[places]]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<PlaceConfig>,
    /// `false`: don't report Home and the well-known user folders as places
    /// (a container whose data lives under `/data` wants only its own).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub default_places: bool,
    /// Machine-level indexing knobs (the `[index]` table). The ignore list
    /// and network-mount opt-ins live on the hub.
    #[serde(default, skip_serializing_if = "IndexConfig::is_default")]
    pub index: IndexConfig,
}

/// One `[[places]]` entry: a named shortcut to a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceConfig {
    /// Shown in the UI's sidebar (1 to 64 characters).
    pub name: String,
    /// Absolute native path of the folder.
    pub path: String,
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

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

fn default_true() -> bool {
    true
}

impl AgentConfig {
    /// Reads and validates the config file only, without the environment
    /// overlay. This is what `join` uses, so environment values are never
    /// written into the file.
    pub fn load_file(path: &Path) -> Result<Self> {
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

    /// Reads the config file, applies the `KEEPNET_*` environment overlay
    /// (see [`AgentConfig::apply_env`]) and validates the result.
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_with(path, |k| std::env::var(k).ok())
    }

    /// [`AgentConfig::load`] with the environment supplied by `get`.
    pub fn load_with(path: &Path, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let mut cfg = Self::load_file(path)?;
        cfg.apply_env(get)
            .with_context(|| format!("the agent config {} is not usable", path.display()))?;
        cfg.validate()
            .with_context(|| format!("the agent config {} is not usable", path.display()))?;
        Ok(cfg)
    }

    /// Applies the environment overlay, for containers where editing the file
    /// is awkward. Lists use the platform's `PATH` syntax (`:` on Unix, `;` on
    /// Windows); empty entries are ignored; every entry must be absolute.
    ///
    /// - `KEEPNET_READ_ONLY_PATHS` is added to `read_only_paths` (the
    ///   environment can only add protection).
    /// - `KEEPNET_INDEX_ROOTS` replaces `[index] roots` when it names at least
    ///   one path.
    /// - `KEEPNET_START_PATH` (one absolute path, not a list) replaces
    ///   `start_path` when it is not empty.
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> Result<()> {
        for path in env_path_list(&get, ENV_READ_ONLY_PATHS)? {
            if !self.read_only_paths.contains(&path) {
                self.read_only_paths.push(path);
            }
        }
        let roots = env_path_list(&get, ENV_INDEX_ROOTS)?;
        if !roots.is_empty() {
            self.index.roots = roots;
        }
        if let Some(start) = get(ENV_START_PATH)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            if !Path::new(&start).is_absolute() {
                bail!("{ENV_START_PATH}: {start} is not an absolute path");
            }
            self.start_path = Some(start);
        }
        Ok(())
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
        crate::places::validate(self)?;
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

    /// Writes the config atomically (temp file + rename), owner-only: mode 0600
    /// in a 0700 folder on Unix, and on Windows a protected ACL that grants
    /// only the current user, on the file and on the folder when this call
    /// creates it (see [`crate::private`]).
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

pub(crate) use crate::private::{create_private_dir, open_private};

/// Environment variable: paths added to `read_only_paths`.
pub const ENV_READ_ONLY_PATHS: &str = "KEEPNET_READ_ONLY_PATHS";
/// Environment variable: paths that replace `[index] roots`.
pub const ENV_INDEX_ROOTS: &str = "KEEPNET_INDEX_ROOTS";

/// Environment variable: replaces `start_path`.
pub const ENV_START_PATH: &str = "KEEPNET_START_PATH";

/// The absolute paths listed in the environment variable `name`, in
/// `PATH` syntax. Unset or empty gives an empty list.
fn env_path_list(get: &impl Fn(&str) -> Option<String>, name: &str) -> Result<Vec<String>> {
    let Some(value) = get(name) else {
        return Ok(Vec::new());
    };
    let mut out: Vec<String> = Vec::new();
    for entry in std::env::split_paths(&value) {
        if entry.as_os_str().is_empty() {
            continue;
        }
        if !entry.is_absolute() {
            bail!("{name}: {} is not an absolute path", entry.display());
        }
        let Some(text) = entry.to_str() else {
            bail!("{name}: {} is not valid UTF-8", entry.display());
        };
        if !out.iter().any(|p| p == text) {
            out.push(text.to_string());
        }
    }
    Ok(out)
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

    /// A native absolute path for the Unix-style `p` (`/srv/data` becomes
    /// `C:\srv\data` on Windows), so the tests use paths the OS accepts.
    fn abs(p: &str) -> String {
        if cfg!(windows) {
            format!("C:{}", p.replace('/', "\\"))
        } else {
            p.to_string()
        }
    }

    /// The wire form of [`abs`]: `/srv/data` becomes `/C:/srv/data` on Windows.
    fn wire(p: &str) -> String {
        if cfg!(windows) {
            format!("/C:{p}")
        } else {
            p.to_string()
        }
    }

    fn sample() -> AgentConfig {
        AgentConfig {
            hub_url: "https://hub.example.lan".into(),
            node_id: "0b0c2c1e-1111-4222-8333-444455556666".into(),
            node_name: "node-a".into(),
            credential: "kac_0b0c.secret".into(),
            allow_insecure_http: false,
            ca_cert: Some(PathBuf::from("/etc/keepnet/hub-ca.pem")),
            read_only_paths: vec![abs("/srv/data/backup")],
            trash_roots: Vec::new(),
            trash_roots_only: false,
            start_path: None,
            places: Vec::new(),
            default_places: true,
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
        let text = format!(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            [index]
            roots = ['{}']
            full_scan_hours = 6
        "#,
            abs("/srv/data")
        );
        let cfg: AgentConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg.index.roots, [abs("/srv/data")]);
        assert_eq!(cfg.index.full_scan_hours, 6);
        assert_eq!(cfg.index.max_watches, 65536);
        assert!(cfg.index.enabled);
        cfg.validate().unwrap();
        assert_eq!(cfg.index.wire_roots().unwrap(), [wire("/srv/data")]);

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
    fn places_keys_parse_validate_and_stay_out_of_a_default_file() {
        // Literal TOML strings, so a Windows path's backslashes stay as they are.
        let text = format!(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            start_path = '{data}'
            default_places = false

            [[places]]
            name = "Media"
            path = '{media}'

            [[places]]
            name = "Backups"
            path = '{backups}'

            [index]
            roots = ['{data}']
        "#,
            data = abs("/data"),
            media = abs("/data/media"),
            backups = abs("/data/backups"),
        );
        let cfg: AgentConfig = toml::from_str(&text).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.start_path, Some(abs("/data")));
        assert!(!cfg.default_places);
        assert_eq!(cfg.places.len(), 2);
        assert_eq!(
            cfg.places[1],
            PlaceConfig {
                name: "Backups".into(),
                path: abs("/data/backups"),
            }
        );
        // They survive a save and load.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.toml");
        cfg.save(&path).unwrap();
        assert_eq!(AgentConfig::load_file(&path).unwrap(), cfg);

        // A config that sets none of them writes none of them.
        let plain: AgentConfig = toml::from_str(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
        "#,
        )
        .unwrap();
        assert!(plain.default_places && plain.start_path.is_none() && plain.places.is_empty());
        let out = toml::to_string_pretty(&plain).unwrap();
        for key in ["start_path", "places", "default_places"] {
            assert!(!out.contains(key), "{out}");
        }
    }

    #[test]
    fn places_validation_through_the_config() {
        let mut c = sample();
        c.start_path = Some("relative".into());
        let e = format!("{:#}", c.validate().unwrap_err());
        assert!(e.contains("start_path"), "{e}");
        let mut c = sample();
        c.places = vec![PlaceConfig {
            name: "".into(),
            path: "/srv/data".into(),
        }];
        assert!(c.validate().is_err());
        let mut c = sample();
        c.places = vec![
            PlaceConfig {
                name: "Media".into(),
                path: "/srv/data".into()
            };
            65
        ];
        assert!(c.validate().is_err());
    }

    #[test]
    fn env_replaces_the_start_path() {
        let mut c = sample();
        c.start_path = Some(abs("/old"));
        c.apply_env(env(&[(ENV_START_PATH, &abs("/data"))]))
            .unwrap();
        assert_eq!(c.start_path, Some(abs("/data")));
        // Empty keeps the file's value; a relative path is an error naming it.
        c.apply_env(env(&[(ENV_START_PATH, " ")])).unwrap();
        assert_eq!(c.start_path, Some(abs("/data")));
        let err = c.apply_env(env(&[(ENV_START_PATH, "data")])).unwrap_err();
        assert!(format!("{err:#}").contains(ENV_START_PATH));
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
        assert!(cfg.is_read_only(&wire("/srv/data/backup/x")));
        assert!(!cfg.is_read_only(&wire("/srv/data/other")));
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    /// Joins paths with the platform's list separator.
    fn list(parts: &[&str]) -> String {
        std::env::join_paths(parts).unwrap().into_string().unwrap()
    }

    #[test]
    fn env_adds_read_only_paths_and_never_removes() {
        let mut c = sample();
        let (media, backup) = (abs("/srv/data/media"), abs("/srv/data/backup"));
        let value = list(&[&media, "", &backup, &media]);
        c.apply_env(env(&[(ENV_READ_ONLY_PATHS, &value)])).unwrap();
        assert_eq!(c.read_only_paths, [backup, media]);
        c.validate().unwrap();
        // Unset or empty changes nothing.
        let before = c.clone();
        c.apply_env(env(&[])).unwrap();
        c.apply_env(env(&[(ENV_READ_ONLY_PATHS, ""), (ENV_INDEX_ROOTS, "")]))
            .unwrap();
        assert_eq!(c, before);
    }

    #[test]
    fn env_replaces_index_roots_when_set() {
        let mut c = sample();
        c.index.roots = vec![abs("/old")];
        let (data, extra) = (abs("/srv/data"), abs("/mnt/extra"));
        let value = list(&[&data, &extra]);
        c.apply_env(env(&[(ENV_INDEX_ROOTS, &value)])).unwrap();
        assert_eq!(c.index.roots, [data.clone(), extra.clone()]);
        // An entry-less value (only separators) keeps the file's roots.
        let sep = list(&["", ""]);
        c.apply_env(env(&[(ENV_INDEX_ROOTS, &sep)])).unwrap();
        assert_eq!(c.index.roots, [data, extra]);
    }

    #[test]
    fn env_entries_must_be_absolute_and_the_error_names_the_variable() {
        let mut c = sample();
        let value = list(&[&abs("/srv/data"), "relative/dir"]);
        let err = c
            .apply_env(env(&[(ENV_READ_ONLY_PATHS, &value)]))
            .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains(ENV_READ_ONLY_PATHS), "{text}");
        assert!(text.contains("relative/dir"), "{text}");
        let err = c.apply_env(env(&[(ENV_INDEX_ROOTS, "data")])).unwrap_err();
        assert!(format!("{err:#}").contains(ENV_INDEX_ROOTS));
    }

    #[test]
    fn load_file_ignores_the_environment_and_load_applies_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.toml");
        sample().save(&path).unwrap();
        let extra = abs("/srv/data/extra");
        let value = list(&[&extra]);
        let get = env(&[(ENV_READ_ONLY_PATHS, &value)]);
        let merged = AgentConfig::load_with(&path, get).unwrap();
        assert_eq!(merged.read_only_paths, [abs("/srv/data/backup"), extra]);
        // The file itself is untouched, and load_file never reads the overlay.
        assert_eq!(AgentConfig::load_file(&path).unwrap(), sample());
        // A bad value is an error that names the config and the variable.
        let err = AgentConfig::load_with(&path, env(&[(ENV_INDEX_ROOTS, "nope")])).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("agent.toml") && text.contains(ENV_INDEX_ROOTS),
            "{text}"
        );
    }

    #[test]
    fn default_path_ends_with_keepnet_agent_toml() {
        let p = default_config_path();
        assert!(p.ends_with(Path::new("keepnet").join("agent.toml")));
    }
}
