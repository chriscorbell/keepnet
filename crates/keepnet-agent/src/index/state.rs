//! `index-state.json`, next to the agent config: what the agent remembers
//! between runs so a restart can pick the right sync mode.

use crate::config::{create_private_dir, open_private};
use anyhow::{Context, Result};
use keepnet_proto::agent::index::IndexSettings;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const STATE_FILE: &str = "index-state.json";

/// What the index on the hub was built with. A change in any part means a
/// full walk.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BuiltWith {
    /// Wire paths of the roots, sorted.
    pub roots: Vec<String>,
    pub ignore: Vec<String>,
    /// Opted-in network mounts, sorted.
    pub network_mounts: Vec<String>,
    /// macOS: protected locations were left out (no Full Disk Access). A
    /// restart under the other state walks again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected_left_out: bool,
}

impl BuiltWith {
    pub fn new(roots: &[String], settings: &IndexSettings) -> Self {
        let mut roots = roots.to_vec();
        roots.sort();
        let mut network_mounts = settings.network_mounts.clone();
        network_mounts.sort();
        network_mounts.dedup();
        Self {
            roots,
            ignore: settings.ignore.clone(),
            network_mounts,
            protected_left_out: false,
        }
    }

    /// Records whether protected macOS locations were left out.
    pub fn with_protected_left_out(mut self, left_out: bool) -> Self {
        self.protected_left_out = left_out;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IndexState {
    /// The last settings the hub pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<IndexSettings>,
    /// When the last complete walk finished (ms since the Unix epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_full_scan_ms: Option<i64>,
    /// Set when a walk completes, cleared when one starts: `None` means the
    /// index may be half built, so the next start must walk again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_with: Option<BuiltWith>,
    /// Every root the hub's index may hold rows for: the roots of the last
    /// complete walk, plus those of walks started since. A root that left
    /// this list's current set is emptied by the next walk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexed_roots: Vec<String>,
}

/// Where the state file lives for a given config path.
pub fn state_path(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(STATE_FILE),
        _ => PathBuf::from(STATE_FILE),
    }
}

impl IndexState {
    /// Reads the state; a missing or unreadable file is an empty state (the
    /// agent then does a full walk, which is always safe).
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(
                    "ignoring the unreadable index state {}: {e}",
                    path.display()
                );
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Writes the state atomically (temp file + rename), owner-only.
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => PathBuf::from("."),
        };
        create_private_dir(&dir)?;
        let tmp = dir.join(format!(".{STATE_FILE}.tmp-{:08x}", rand::random::<u32>()));
        let text = serde_json::to_string_pretty(self).context("cannot encode the index state")?;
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
        result.with_context(|| format!("cannot write the index state {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> IndexState {
        let settings = IndexSettings {
            ignore: vec!["node_modules/".into()],
            network_mounts: vec!["/mnt/share".into(), "/mnt/a".into()],
        };
        IndexState {
            built_with: Some(BuiltWith::new(&["/srv/data".into()], &settings)),
            settings: Some(settings),
            last_full_scan_ms: Some(1_700_000_000_000),
            indexed_roots: vec!["/srv/data".into()],
        }
    }

    #[test]
    fn round_trip_and_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(&dir.path().join("cfg").join("agent.toml"));
        assert!(path.ends_with("cfg/index-state.json"));
        assert_eq!(IndexState::load(&path), IndexState::default());
        let s = sample();
        s.save(&path).unwrap();
        assert_eq!(IndexState::load(&path), s);
        // Saving again leaves exactly one file behind.
        s.save(&path).unwrap();
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn a_broken_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(IndexState::load(&path), IndexState::default());
    }

    #[test]
    fn built_with_ignores_order_of_roots_and_mounts() {
        let a = IndexSettings {
            ignore: vec!["x/".into()],
            network_mounts: vec!["/b".into(), "/a".into()],
        };
        let b = IndexSettings {
            ignore: vec!["x/".into()],
            network_mounts: vec!["/a".into(), "/b".into()],
        };
        assert_eq!(
            BuiltWith::new(&["/2".into(), "/1".into()], &a),
            BuiltWith::new(&["/1".into(), "/2".into()], &b)
        );
        let c = IndexSettings {
            ignore: vec![],
            ..b.clone()
        };
        assert_ne!(
            BuiltWith::new(&["/1".into()], &b),
            BuiltWith::new(&["/1".into()], &c)
        );
    }

    // Unix only: the file is made 0600; on Windows it keeps the ACL of the
    // folder it is saved in, and there is no mode to check.
    #[cfg(unix)]
    #[test]
    fn the_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x").join(STATE_FILE);
        sample().save(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
