//! Read-only path matching.
//!
//! The agent config can mark paths as read-only. Write operations (M4) call
//! [`ReadOnlyPaths::is_read_only`] and refuse with `ReadOnlyPath`. Matching is by
//! whole path segments: `/srv/data/backup` covers `/srv/data/backup` and
//! everything below it, but not `/srv/data/backup2`.

use keepnet_proto::path;

/// Whether comparisons ignore case on this OS (Windows and macOS file systems
/// are case-insensitive by default).
pub const CASE_INSENSITIVE: bool = cfg!(any(windows, target_os = "macos"));

/// A validated set of read-only wire-path prefixes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyPaths {
    prefixes: Vec<String>,
    case_insensitive: bool,
}

impl ReadOnlyPaths {
    /// Builds a matcher using this OS's case rules.
    pub fn new(paths: &[String]) -> Result<Self, String> {
        Self::with_case(paths, CASE_INSENSITIVE)
    }

    /// Builds a matcher with explicit case rules (used by tests).
    pub fn with_case(paths: &[String], case_insensitive: bool) -> Result<Self, String> {
        let mut prefixes = Vec::with_capacity(paths.len());
        for p in paths {
            let wire = to_wire(p)
                .ok_or_else(|| format!("read_only_paths: {p:?} is not an absolute path"))?;
            prefixes.push(fold(&wire, case_insensitive));
        }
        Ok(Self {
            prefixes,
            case_insensitive,
        })
    }

    /// True when `wire_path` is one of the configured paths or below one.
    /// A path that can't be normalized is treated as read-only: the safe answer.
    pub fn is_read_only(&self, wire_path: &str) -> bool {
        let Ok(p) = path::normalize(wire_path) else {
            return true;
        };
        let p = fold(&p, self.case_insensitive);
        self.prefixes.iter().any(|prefix| covers(prefix, &p))
    }

    /// True when a read-only path lies strictly below `wire_path`: changing
    /// or removing `wire_path` as a whole would change it (deleting `/srv`
    /// when `/srv/data` is read-only). An unparseable path counts as one.
    pub fn contains_read_only(&self, wire_path: &str) -> bool {
        let Ok(p) = path::normalize(wire_path) else {
            return true;
        };
        let p = fold(&p, self.case_insensitive);
        self.prefixes
            .iter()
            .any(|prefix| *prefix != p && covers(&p, prefix))
    }

    pub fn is_empty(&self) -> bool {
        self.prefixes.is_empty()
    }
}

/// Accepts wire paths (`/srv/data`) everywhere, and native Windows paths
/// (`C:\data`, `\\server\share`) on Windows only. On Unix a leading `//` is
/// just a path (normalized to `/srv/data`), not a UNC share, so it must not
/// become `/UNC/srv/data`, which would protect nothing.
pub(crate) fn to_wire(p: &str) -> Option<String> {
    to_wire_for(cfg!(windows), p)
}

fn to_wire_for(windows: bool, p: &str) -> Option<String> {
    if windows {
        path::windows_to_wire(p).or_else(|| path::normalize(p).ok())
    } else {
        path::normalize(p).ok()
    }
}

fn fold(p: &str, case_insensitive: bool) -> String {
    if case_insensitive {
        p.to_lowercase()
    } else {
        p.to_string()
    }
}

fn covers(prefix: &str, p: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    p == prefix || (p.starts_with(prefix) && p.as_bytes().get(prefix.len()) == Some(&b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ro(paths: &[&str], ci: bool) -> ReadOnlyPaths {
        let v: Vec<String> = paths.iter().map(|s| s.to_string()).collect();
        ReadOnlyPaths::with_case(&v, ci).unwrap()
    }

    #[test]
    fn prefix_on_segment_boundaries() {
        let m = ro(&["/srv/data/backup"], false);
        assert!(m.is_read_only("/srv/data/backup"));
        assert!(m.is_read_only("/srv/data/backup/2024/a.txt"));
        assert!(m.is_read_only("/srv/data/backup/"));
        assert!(!m.is_read_only("/srv/data/backup2"));
        assert!(!m.is_read_only("/srv/data"));
        assert!(!m.is_read_only("/srv/data/backu"));
        assert!(!m.is_read_only("/other"));
    }

    #[test]
    fn case_rules() {
        let sensitive = ro(&["/srv/Data"], false);
        assert!(!sensitive.is_read_only("/srv/data/x"));
        let insensitive = ro(&["/srv/Data"], true);
        assert!(insensitive.is_read_only("/SRV/data/x"));
        assert!(!insensitive.is_read_only("/srv/database"));
    }

    #[test]
    fn root_and_windows_forms() {
        assert!(ro(&["/"], false).is_read_only("/anything/at/all"));
        // Native `C:\Backups` is only understood on Windows; the wire form
        // works everywhere.
        let first = if cfg!(windows) {
            r"C:\Backups"
        } else {
            "/C:/Backups"
        };
        let m = ro(&[first, "/d:/photos"], true);
        assert!(m.is_read_only("/C:/Backups/2024"));
        assert!(m.is_read_only("/c:/backups"));
        assert!(m.is_read_only("/D:/Photos/x.jpg"));
        assert!(!m.is_read_only("/C:/Users"));
    }

    #[test]
    fn unix_double_slash_is_not_unc() {
        assert_eq!(
            to_wire_for(false, "//srv/data").as_deref(),
            Some("/srv/data")
        );
        assert_eq!(
            to_wire_for(false, "/srv//data/").as_deref(),
            Some("/srv/data")
        );
        // Windows keeps reading it as a UNC share.
        assert_eq!(
            to_wire_for(true, "//srv/data").as_deref(),
            Some("/UNC/srv/data")
        );
        if !cfg!(windows) {
            let m = ro(&["//srv/data"], false);
            assert!(m.is_read_only("/srv/data/x"));
            assert!(!m.is_read_only("/UNC/srv/data/x"));
        }
    }

    #[test]
    fn a_path_that_contains_a_read_only_path() {
        let m = ro(&["/srv/data/backup"], false);
        assert!(m.contains_read_only("/srv"));
        assert!(m.contains_read_only("/srv/data"));
        assert!(m.contains_read_only("/"));
        assert!(!m.contains_read_only("/srv/data/backup"));
        assert!(!m.contains_read_only("/srv/data/backup/x"));
        assert!(!m.contains_read_only("/srv/data/other"));
        assert!(!m.contains_read_only("/srv/data/backup2"));
        assert!(ro(&["/srv/Data/x"], true).contains_read_only("/SRV"));
        assert!(!ro(&[], false).contains_read_only("/srv"));
    }

    #[test]
    fn invalid_and_empty() {
        assert!(ReadOnlyPaths::with_case(&["relative/path".to_string()], false).is_err());
        let none = ReadOnlyPaths::default();
        assert!(none.is_empty());
        assert!(!none.is_read_only("/x"));
        // Unparseable query paths fail safe.
        assert!(ro(&["/a"], false).is_read_only("/a/../b"));
    }
}
