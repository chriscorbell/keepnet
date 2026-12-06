//! Read-only paths and path safety for writes (owner: A1).
//!
//! The hub isn't trusted: every path it names for a change goes through
//! [`WriteGuard::check`] here, which refuses
//!
//! * malformed paths (relative, `.`/`..`, NUL), the root, drive roots and
//!   network share roots, and any segment with a name Keepnet reserves;
//! * paths covered by a read-only path, judged twice: as written, and with
//!   the symlinks in the parent folders resolved (so a link into a read-only
//!   folder doesn't open it up), using the OS's case rules;
//! * paths that contain a read-only path (deleting `/srv` would delete
//!   `/srv/data/backup`).
//!
//! The final component is never followed: a symlink can be renamed, replaced
//! or deleted as itself, and that never touches what it points to.

use super::super::io_error;
use crate::paths::{self, Flavor, Target};
use crate::readonly::{self, ReadOnlyPaths};
use keepnet_proto::{ErrorBody, ErrorCode, names, path};
use std::path::{Path, PathBuf};

/// A path that passed every write check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// Canonical wire path, as the hub named it (normalized).
    pub wire: String,
    /// The native path to operate on: the parent folder with symlinks
    /// resolved, joined with the final name (which is never followed).
    pub native: PathBuf,
}

/// Decides which paths may be changed. Built once per connection.
pub struct WriteGuard {
    /// The configured read-only paths as wire paths.
    configured: Vec<String>,
    case_insensitive: bool,
}

impl WriteGuard {
    /// Uses this OS's case rules.
    pub fn new(read_only_paths: &[String]) -> Result<Self, String> {
        Self::with_case(read_only_paths, readonly::CASE_INSENSITIVE)
    }

    /// Explicit case rules (tests).
    pub fn with_case(read_only_paths: &[String], case_insensitive: bool) -> Result<Self, String> {
        // Validates every entry (and reports the first bad one).
        ReadOnlyPaths::with_case(read_only_paths, case_insensitive)?;
        let configured = read_only_paths
            .iter()
            .filter_map(|p| readonly::to_wire(p))
            .collect();
        Ok(Self {
            configured,
            case_insensitive,
        })
    }

    /// A path Keepnet will create, change or remove (including the source of
    /// a move, rename or trash). Refuses invalid paths, the root, drive and
    /// share roots, the Windows virtual root, any segment with an internal
    /// name, and read-only paths (as given and with the parent's symlinks
    /// resolved).
    pub fn check(&self, wire: &str) -> Result<Checked, ErrorBody> {
        self.check_with(wire, false)
    }

    /// Like [`Self::check`] but allows internal segments (`.keepnet-trash`,
    /// `.keepnet-partial-*`). Only for paths the agent built itself.
    pub fn check_internal(&self, wire: &str) -> Result<Checked, ErrorBody> {
        self.check_with(wire, true)
    }

    /// Read-only check for a native path the agent computed (a trash folder,
    /// a partial file), resolving symlinks in its parents.
    pub fn is_read_only_native(&self, native: &Path) -> bool {
        let Ok(resolved) = resolve_parent(native, "the path") else {
            return true;
        };
        let wire_of = |p: &Path| {
            p.to_str()
                .and_then(|s| paths::native_to_wire(Flavor::CURRENT, s))
        };
        let (Some(lexical), Some(resolved)) = (wire_of(native), wire_of(&resolved)) else {
            return true;
        };
        let m = self.matcher();
        m.is_read_only(&lexical) || m.is_read_only(&resolved)
    }

    /// The configured paths plus where each one really points now (a
    /// read-only path configured through a symlink also covers its target).
    fn matcher(&self) -> ReadOnlyPaths {
        let mut all = self.configured.clone();
        for p in &self.configured {
            if let Some(real) = canonical_wire(p)
                && !all.contains(&real)
            {
                all.push(real);
            }
        }
        // Every entry is a wire path, which always parses.
        ReadOnlyPaths::with_case(&all, self.case_insensitive).unwrap_or_default()
    }

    fn check_with(&self, wire: &str, allow_internal: bool) -> Result<Checked, ErrorBody> {
        let wire = validate_wire(Flavor::CURRENT, wire, allow_internal)?;
        let matcher = self.matcher();
        if matcher.is_read_only(&wire) {
            return Err(read_only(&wire, None));
        }
        if matcher.contains_read_only(&wire) {
            return Err(contains_read_only(&wire));
        }
        let native = match paths::resolve_current(&wire)? {
            Target::Path { native, .. } => native,
            Target::VirtualRoot => return Err(invalid("the root can't be changed")),
        };
        let resolved = resolve_parent(&native, &wire)?;
        let resolved_wire = resolved
            .to_str()
            .and_then(|s| paths::native_to_wire(Flavor::CURRENT, s))
            .ok_or_else(|| invalid(format!("{wire} can't be resolved to a usable path")))?;
        if matcher.is_read_only(&resolved_wire) {
            return Err(read_only(&wire, Some(&resolved_wire)));
        }
        if matcher.contains_read_only(&resolved_wire) {
            return Err(contains_read_only(&wire));
        }
        Ok(Checked {
            wire,
            native: resolved,
        })
    }
}

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

fn read_only(wire: &str, resolved: Option<&str>) -> ErrorBody {
    let message = match resolved {
        Some(r) if r != wire => format!("{wire} is read-only (it leads to {r})"),
        _ => format!("{wire} is read-only"),
    };
    ErrorBody::new(ErrorCode::ReadOnlyPath, message)
}

fn contains_read_only(wire: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::ReadOnlyPath,
        format!("{wire} contains a read-only path"),
    )
}

/// The pure part of the checks: shape of the path, never the disk. `flavor`
/// picks the OS's rules for drive and share roots (so the Windows rules are
/// tested everywhere).
fn validate_wire(flavor: Flavor, wire: &str, allow_internal: bool) -> Result<String, ErrorBody> {
    let wire = path::normalize(wire).map_err(|e| invalid(format!("invalid path: {e}")))?;
    if wire == "/" {
        return Err(invalid("the root can't be changed"));
    }
    let segments: Vec<&str> = path::segments(&wire).collect();
    if flavor == Flavor::Windows {
        if segments.len() == 1 && path::is_drive_segment(segments[0]) {
            return Err(invalid(format!(
                "{wire} is a drive; drives can't be changed"
            )));
        }
        if segments[0] == "UNC" && segments.len() <= 3 {
            return Err(invalid(format!(
                "{wire} is a network share; shares can't be changed"
            )));
        }
    }
    if !allow_internal && let Some(bad) = segments.iter().find(|s| names::is_internal_name(s)) {
        return Err(invalid(format!("\"{bad}\" is reserved for Keepnet")));
    }
    Ok(wire)
}

/// `native` with the symlinks of its parent folders resolved: the longest
/// existing ancestor is canonicalized, then the names below it that don't
/// exist yet and the final name are appended. The final name is never
/// followed. A symlink on the way that leads nowhere is refused: nothing can
/// be created through it.
fn resolve_parent(native: &Path, what: &str) -> Result<PathBuf, ErrorBody> {
    let Some(name) = native.file_name() else {
        return Ok(native.to_path_buf());
    };
    let Some(parent) = native.parent() else {
        return Ok(native.to_path_buf());
    };
    let mut below = Vec::new();
    let mut current = parent.to_path_buf();
    let mut resolved = loop {
        match std::fs::canonicalize(&current) {
            Ok(real) => break real,
            Err(err) => {
                if std::fs::symlink_metadata(&current).is_ok() {
                    // It exists but can't be resolved: a dangling link or a
                    // link loop.
                    return Err(invalid(format!(
                        "{what}: {} can't be resolved ({err})",
                        current.display()
                    )));
                }
                match (current.file_name(), current.parent()) {
                    (Some(n), Some(p)) => {
                        below.push(n.to_os_string());
                        current = p.to_path_buf();
                    }
                    _ => return Err(io_error(&err, what)),
                }
            }
        }
    };
    for n in below.iter().rev() {
        resolved.push(n);
    }
    resolved.push(name);
    Ok(resolved)
}

/// Where the wire path really is now (symlinks followed), as a wire path.
fn canonical_wire(wire: &str) -> Option<String> {
    let Target::Path { native, .. } = paths::resolve_current(wire).ok()? else {
        return None;
    };
    let real = std::fs::canonicalize(native).ok()?;
    paths::native_to_wire(Flavor::CURRENT, real.to_str()?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A temp folder with its symlinks resolved (so expectations match).
    fn base() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        (dir, root)
    }

    fn wire(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    fn guard(ro: &[&Path]) -> WriteGuard {
        let v: Vec<String> = ro.iter().map(|p| wire(p)).collect();
        WriteGuard::with_case(&v, false).unwrap()
    }

    fn code(r: Result<Checked, ErrorBody>) -> ErrorCode {
        r.unwrap_err().code
    }

    #[test]
    fn plain_paths_pass_and_map_to_native() {
        let (_d, root) = base();
        std::fs::create_dir(root.join("a")).unwrap();
        let g = guard(&[]);
        let c = g.check(&format!("{}//a/b.txt/", wire(&root))).unwrap();
        assert_eq!(c.wire, format!("{}/a/b.txt", wire(&root)));
        assert_eq!(c.native, root.join("a/b.txt"));
    }

    #[test]
    fn dot_segments_and_bad_paths_are_rejected() {
        let (_d, root) = base();
        let g = guard(&[]);
        let r = wire(&root);
        for bad in [
            format!("{r}/a/../b"),
            format!("{r}/./b"),
            "relative/path".to_string(),
            String::new(),
            format!("{r}/a\0b"),
        ] {
            assert_eq!(code(g.check(&bad)), ErrorCode::InvalidRequest, "{bad:?}");
        }
    }

    #[test]
    fn the_root_is_refused() {
        let g = guard(&[]);
        assert_eq!(code(g.check("/")), ErrorCode::InvalidRequest);
        assert_eq!(code(g.check("//")), ErrorCode::InvalidRequest);
        assert_eq!(code(g.check_internal("/")), ErrorCode::InvalidRequest);
    }

    #[test]
    fn windows_drive_and_share_roots_are_refused() {
        let w = |p: &str| validate_wire(Flavor::Windows, p, false);
        for bad in [
            "/",
            "/C:",
            "/c:",
            "/UNC",
            "/UNC/server",
            "/UNC/server/share",
        ] {
            assert!(w(bad).is_err(), "{bad}");
        }
        assert_eq!(w("/C:/Users").unwrap(), "/C:/Users");
        assert_eq!(w("/UNC/server/share/x").unwrap(), "/UNC/server/share/x");
        // On Unix those names are ordinary folders.
        let u = |p: &str| validate_wire(Flavor::Unix, p, false);
        assert!(u("/C:").is_ok());
        assert!(u("/UNC/server").is_ok());
    }

    #[test]
    fn internal_names_are_refused_in_any_segment() {
        let (_d, root) = base();
        let g = guard(&[]);
        let r = wire(&root);
        for bad in [
            format!("{r}/.keepnet-trash"),
            format!("{r}/.keepnet-trash/12-ab/x.txt"),
            format!("{r}/a/.keepnet-partial-0123456789abcdef"),
            format!("{r}/.Keepnet-Partial-x/y"),
            format!("{r}/.KEEPNET-TRASH"),
        ] {
            assert_eq!(code(g.check(&bad)), ErrorCode::InvalidRequest, "{bad}");
            // The agent's own paths are allowed.
            assert!(g.check_internal(&bad).is_ok(), "{bad}");
        }
        assert!(g.check(&format!("{r}/.keepnet-trash2")).is_ok());
    }

    #[test]
    fn read_only_paths_cover_themselves_and_everything_below() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        let g = guard(&[&ro]);
        for p in ["ro", "ro/a.txt", "ro/sub/deep/x"] {
            let e = g.check(&wire(&root.join(p))).unwrap_err();
            assert_eq!(e.code, ErrorCode::ReadOnlyPath, "{p}");
            assert!(e.message.contains(p), "{}", e.message);
        }
        // Siblings with a shared prefix are fine.
        assert!(g.check(&wire(&root.join("ro2/a"))).is_ok());
        assert!(g.check(&wire(&root.join("other"))).is_ok());
    }

    #[test]
    fn a_path_that_contains_a_read_only_path_is_refused() {
        let (_d, root) = base();
        let ro = root.join("data/ro");
        std::fs::create_dir_all(&ro).unwrap();
        let g = guard(&[&ro]);
        assert_eq!(code(g.check(&wire(&root))), ErrorCode::ReadOnlyPath);
        assert_eq!(
            code(g.check(&wire(&root.join("data")))),
            ErrorCode::ReadOnlyPath
        );
        assert!(g.check(&wire(&root.join("data/other"))).is_ok());
    }

    #[test]
    fn a_symlink_in_the_parent_that_leads_into_a_read_only_folder_is_refused() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir_all(ro.join("sub")).unwrap();
        symlink(&ro, root.join("link")).unwrap();
        symlink(ro.join("sub"), root.join("sublink")).unwrap();
        let g = guard(&[&ro]);
        for p in [
            "link/a.txt",
            "link/sub/a.txt",
            "sublink/x",
            "link/new/deeper/x",
        ] {
            let e = g.check(&wire(&root.join(p))).unwrap_err();
            assert_eq!(e.code, ErrorCode::ReadOnlyPath, "{p}");
        }
        // The link itself is an entry of its own folder: it can be renamed
        // or deleted without touching the folder it points to.
        let c = g.check(&wire(&root.join("link"))).unwrap();
        assert_eq!(c.native, root.join("link"));
        // A link to a folder that isn't read-only is fine.
        std::fs::create_dir(root.join("open")).unwrap();
        symlink(root.join("open"), root.join("openlink")).unwrap();
        let c = g.check(&wire(&root.join("openlink/f.txt"))).unwrap();
        assert_eq!(c.native, root.join("open/f.txt"));
    }

    #[test]
    fn a_read_only_path_configured_through_a_symlink_protects_the_real_folder() {
        let (_d, root) = base();
        let real = root.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        symlink(&real, root.join("alias")).unwrap();
        let g = guard(&[&root.join("alias")]);
        for p in ["alias", "alias/x", "real", "real/sub/x"] {
            assert_eq!(
                code(g.check(&wire(&root.join(p)))),
                ErrorCode::ReadOnlyPath,
                "{p}"
            );
        }
        assert!(g.check(&wire(&root.join("elsewhere"))).is_ok());
    }

    #[test]
    fn case_insensitive_matching_follows_the_flag() {
        let ro = vec!["/srv/data".to_string()];
        let ci = WriteGuard::with_case(&ro, true).unwrap();
        for p in ["/SRV/Data/a.txt", "/srv/DATA", "/Srv/data/sub/deep/x"] {
            assert_eq!(code(ci.check(p)), ErrorCode::ReadOnlyPath, "{p}");
        }
        assert!(ci.check("/srv/database/a").is_ok());
        let cs = WriteGuard::with_case(&ro, false).unwrap();
        assert!(cs.check("/SRV/Data/a.txt").is_ok());
        assert_eq!(code(cs.check("/srv/data/a.txt")), ErrorCode::ReadOnlyPath);
    }

    #[test]
    fn parents_that_dont_exist_yet_are_still_checked() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        symlink(&ro, root.join("link")).unwrap();
        let g = guard(&[&ro]);
        assert_eq!(
            code(g.check(&wire(&root.join("ro/a/b/c/f.txt")))),
            ErrorCode::ReadOnlyPath
        );
        assert_eq!(
            code(g.check(&wire(&root.join("link/a/b/c/f.txt")))),
            ErrorCode::ReadOnlyPath
        );
        let c = g.check(&wire(&root.join("new/a/b/f.txt"))).unwrap();
        assert_eq!(c.native, root.join("new/a/b/f.txt"));
    }

    #[test]
    fn a_dangling_link_in_the_parents_is_refused() {
        let (_d, root) = base();
        symlink(root.join("missing"), root.join("dead")).unwrap();
        let g = guard(&[]);
        assert_eq!(
            code(g.check(&wire(&root.join("dead/x.txt")))),
            ErrorCode::InvalidRequest
        );
        // The dangling link itself can still be removed or renamed.
        assert!(g.check(&wire(&root.join("dead"))).is_ok());
    }

    #[test]
    fn native_paths_computed_by_the_agent_are_checked_too() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        symlink(&ro, root.join("link")).unwrap();
        let g = guard(&[&ro]);
        assert!(g.is_read_only_native(&ro));
        assert!(g.is_read_only_native(&ro.join(".keepnet-trash")));
        assert!(g.is_read_only_native(&root.join("link/.keepnet-trash")));
        assert!(!g.is_read_only_native(&root.join(".keepnet-trash")));
        // A folder that holds a read-only one is not itself read-only.
        assert!(!g.is_read_only_native(&root));
    }

    #[test]
    fn bad_read_only_config_is_reported() {
        assert!(WriteGuard::with_case(&["relative".to_string()], false).is_err());
        assert!(WriteGuard::new(&[]).is_ok());
    }
}
