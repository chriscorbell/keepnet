//! Read-only paths and path safety for writes (owner: A1).
//!
//! The hub isn't trusted: every path it names for a change goes through
//! [`WriteGuard::check`] here, which refuses
//!
//! * malformed paths (relative, `.`/`..`, NUL), the root, drive roots and
//!   network share roots, and any segment with a name Keepnet reserves;
//! * paths covered by a read-only path, judged three ways: as written, with
//!   the symlinks in the parent folders resolved (so a link into a read-only
//!   folder doesn't open it up), and by file identity (see below);
//! * paths that contain a read-only path (deleting `/srv` would delete
//!   `/srv/data/backup`).
//!
//! Spelling alone can't tell two names of one folder apart: a
//! case-insensitive mount on Linux (vfat, exfat, ntfs3, CIFS, ext4 casefold),
//! a bind mount, macOS's Unicode normalization, a hard link. So on Unix each
//! check also compares file identity (device and inode): the target, and every
//! existing folder above it, must not be a read-only path, and the target must
//! not be a folder that holds one. Read-only paths are resolved afresh on each
//! check (nothing is cached), and one that doesn't exist yet is resolved
//! through the longest part of it that does, so a symlinked parent can't hide
//! it. On Windows there is no stable identity API in `std`: matching stays
//! case-insensitive by spelling, and the final name, when it exists and isn't
//! a link, is resolved by the system as well (which expands 8.3 short names).
//! A hard link to a read-only *file* counts as read-only too.
//!
//! The final component is never followed: a symlink can be renamed, replaced
//! or deleted as itself, and that never touches what it points to.

use super::super::io_error;
use crate::paths::{self, Flavor, Target};
use crate::readonly::{self, ReadOnlyPaths};
use keepnet_proto::{ErrorBody, ErrorCode, names, path};
use std::path::{Path, PathBuf};

/// The identity of a file system entry: device and inode.
pub(crate) type FileId = (u64, u64);

/// Looks an entry up: `(path, follow a final symlink)`. `None` when it
/// doesn't exist or this platform has no identities.
pub(crate) type IdFn = fn(&Path, bool) -> Option<FileId>;

#[cfg(unix)]
fn file_id(p: &Path, follow: bool) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = if follow {
        std::fs::metadata(p)
    } else {
        std::fs::symlink_metadata(p)
    }
    .ok()?;
    // Some network and FUSE filesystems report inode 0 for everything.
    (meta.ino() != 0).then_some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_p: &Path, _follow: bool) -> Option<FileId> {
    None
}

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
    /// How identities are looked up (tests swap in a simulated filesystem).
    id_of: IdFn,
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
            id_of: file_id,
        })
    }

    /// Replaces the identity lookup (tests; Windows has no file identities).
    #[cfg(all(test, unix))]
    fn with_id_fn(mut self, id_of: IdFn) -> Self {
        self.id_of = id_of;
        self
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
        // A place macOS would ask about is never opened to find out: it
        // counts as not writable.
        if crate::tcc::blocked_native(native).is_some() {
            return true;
        }
        let Ok(resolved) = resolve_parent(native, "the path") else {
            return true;
        };
        let wire_of = |p: &Path| {
            p.to_str()
                .and_then(|s| paths::native_to_wire(Flavor::CURRENT, s))
        };
        let (Some(lexical), Some(resolved_wire)) = (wire_of(native), wire_of(&resolved)) else {
            return true;
        };
        let m = self.matcher();
        m.is_read_only(&lexical)
            || m.is_read_only(&resolved_wire)
            || self.identities().read_only(&resolved, &self.id_of)
    }

    /// The configured paths plus where each one really points now (a
    /// read-only path configured through a symlink also covers its target,
    /// and one that doesn't exist yet is resolved through its existing
    /// ancestors).
    fn matcher(&self) -> ReadOnlyPaths {
        let mut all = self.configured.clone();
        for p in &self.configured {
            // A path in a place macOS would ask about is matched by its
            // spelling only: resolving it would open that place.
            if crate::tcc::blocked_wire(p).is_some() {
                continue;
            }
            if let Some(real) = resolved_wire(p)
                && !all.contains(&real)
            {
                all.push(real);
            }
        }
        // Every entry is a wire path, which always parses.
        ReadOnlyPaths::with_case(&all, self.case_insensitive).unwrap_or_default()
    }

    /// The identities of the read-only paths and of the folders above them,
    /// looked up now.
    fn identities(&self) -> Identities {
        let natives: Vec<PathBuf> = self
            .configured
            .iter()
            // Not looked up inside a place macOS would ask about.
            .filter(|w| crate::tcc::blocked_wire(w).is_none())
            .filter_map(|w| match paths::resolve_current(w).ok()? {
                Target::Path { native, .. } => Some(resolve_full(&native)),
                Target::VirtualRoot => None,
            })
            .collect();
        Identities::collect(&natives, &self.id_of)
    }

    fn check_with(&self, wire: &str, allow_internal: bool) -> Result<Checked, ErrorBody> {
        let wire = validate_wire(Flavor::CURRENT, wire, allow_internal)?;
        // Changing things in a place macOS asks about (or opening one to
        // find out) isn't done without Full Disk Access.
        crate::tcc::check_change(&wire)?;
        let matcher = self.matcher();
        let identities = self.identities();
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
        // A link in an ordinary folder that leads into a protected one is
        // refused before the parent is resolved: resolving it would open it.
        if let Some(parent) = path::parent(&wire)
            && let Some(location) = crate::tcc::blocked_wire(parent)
        {
            return Err(crate::tcc::denied(&wire, &location));
        }
        let resolved = resolve_parent(&native, &wire)?;
        let resolved_wire = resolved
            .to_str()
            .and_then(|s| paths::native_to_wire(Flavor::CURRENT, s))
            .ok_or_else(|| invalid(format!("{wire} can't be resolved to a usable path")))?;
        crate::tcc::check_change(&resolved_wire)?;
        if matcher.is_read_only(&resolved_wire) {
            return Err(read_only(&wire, Some(&resolved_wire)));
        }
        if matcher.contains_read_only(&resolved_wire) {
            return Err(contains_read_only(&wire));
        }
        // By identity: another spelling or another path to the same place.
        if identities.read_only(&resolved, &self.id_of) {
            return Err(same_place(&wire));
        }
        if identities.contains(&resolved, &self.id_of) {
            return Err(contains_read_only(&wire));
        }
        // Windows: the final name, resolved by the system (8.3 short names,
        // the stored case). A link is changed as itself, so it isn't followed.
        if cfg!(windows)
            && let Some(real_wire) = final_name_resolved(&resolved)
        {
            if matcher.is_read_only(&real_wire) {
                return Err(read_only(&wire, Some(&real_wire)));
            }
            if matcher.contains_read_only(&real_wire) {
                return Err(contains_read_only(&wire));
            }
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

/// Checks the final name of a path the agent is about to *create* (a new
/// folder, an upload, a quick edit of a missing file, a folder made for a
/// restore) against the names the node's OS allows. The hub validates names
/// too, but it isn't trusted. Never call it for the name of an item that
/// already exists: people have odd names on disk.
pub(super) fn validate_new_name(wire: &str) -> Result<(), ErrorBody> {
    names::validate_name(path::file_name(wire), cfg!(windows)).map_err(invalid)
}

/// The folders above `target` that don't exist yet, as wire paths, nearest
/// first (the last one is the topmost). `target.native` ends with the same
/// names as `target.wire`, so walking both up together pairs them.
pub(super) fn missing_parents(target: &Checked) -> Vec<String> {
    let mut out = Vec::new();
    let mut native = target.native.parent();
    let mut wire = path::parent(&target.wire);
    while let (Some(n), Some(w)) = (native, wire) {
        match std::fs::symlink_metadata(n) {
            // A name the OS can't hold (Windows) can't exist either.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename
                ) =>
            {
                out.push(w.to_string());
                native = n.parent();
                wire = path::parent(w);
            }
            _ => break,
        }
    }
    out
}

fn read_only(wire: &str, resolved: Option<&str>) -> ErrorBody {
    let message = match resolved {
        Some(r) if r != wire => format!("{wire} is read-only (it leads to {r})"),
        _ => format!("{wire} is read-only"),
    };
    ErrorBody::new(ErrorCode::ReadOnlyPath, message)
}

fn same_place(wire: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::ReadOnlyPath,
        format!("{wire} is read-only (it is the same place as a read-only path)"),
    )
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
/// A path that doesn't exist is resolved through its longest existing
/// ancestor.
fn resolved_wire(wire: &str) -> Option<String> {
    let Target::Path { native, .. } = paths::resolve_current(wire).ok()? else {
        return None;
    };
    let real = resolve_full(&native);
    paths::native_to_wire(Flavor::CURRENT, real.to_str()?)
}

/// `native` with every symlink resolved as far as it exists: the longest
/// existing ancestor (the path itself when it exists) is canonicalized and
/// the names below it are appended unchanged. A dangling link or a loop on
/// the way leaves the path as it is.
fn resolve_full(native: &Path) -> PathBuf {
    let mut below = Vec::new();
    let mut current = native.to_path_buf();
    loop {
        match std::fs::canonicalize(&current) {
            Ok(mut real) => {
                for n in below.iter().rev() {
                    real.push(n);
                }
                return real;
            }
            Err(_) => {
                if std::fs::symlink_metadata(&current).is_ok() {
                    return native.to_path_buf();
                }
                match (current.file_name(), current.parent()) {
                    (Some(n), Some(p)) => {
                        below.push(n.to_os_string());
                        current = p.to_path_buf();
                    }
                    _ => return native.to_path_buf(),
                }
            }
        }
    }
}

/// `native` (whose parents are already resolved) with its final name
/// resolved too, as a wire path; `None` when it doesn't exist, is a link, or
/// can't be resolved.
fn final_name_resolved(native: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(native).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let real = std::fs::canonicalize(native).ok()?;
    paths::native_to_wire(Flavor::CURRENT, real.to_str()?)
}

/// The file identities of the read-only paths (`own`) and of every existing
/// folder above them (`above`), looked up once per check.
#[derive(Default)]
struct Identities {
    own: Vec<FileId>,
    above: Vec<FileId>,
}

impl Identities {
    /// `read_only` are the configured paths, symlinks resolved as far as
    /// they exist. Ancestors that don't exist have no identity and are
    /// skipped.
    fn collect(read_only: &[PathBuf], id_of: &IdFn) -> Self {
        let mut out = Identities::default();
        for p in read_only {
            if let Some(id) = id_of(p, true) {
                out.own.push(id);
            }
            for a in p.ancestors().skip(1) {
                if a.as_os_str().is_empty() {
                    continue;
                }
                if let Some(id) = id_of(a, true) {
                    out.above.push(id);
                }
            }
        }
        out
    }

    /// `native` (its parents resolved) is a read-only path, or lies below
    /// one: the entry itself (a final link isn't followed) or any folder
    /// above it has a read-only path's identity.
    fn read_only(&self, native: &Path, id_of: &IdFn) -> bool {
        if self.own.is_empty() {
            return false;
        }
        native.ancestors().enumerate().any(|(depth, a)| {
            !a.as_os_str().is_empty()
                && id_of(a, depth > 0).is_some_and(|id| self.own.contains(&id))
        })
    }

    /// `native` is a folder that holds a read-only path: changing it as a
    /// whole would change that path.
    fn contains(&self, native: &Path, id_of: &IdFn) -> bool {
        !self.above.is_empty() && id_of(native, false).is_some_and(|id| self.above.contains(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    /// A temp folder with its symlinks resolved (so expectations match).
    fn base() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        (dir, root)
    }

    /// The wire path of a native one (`/C:/Users/...` on Windows).
    fn wire(p: &Path) -> String {
        paths::native_to_wire(Flavor::CURRENT, p.to_str().unwrap()).unwrap()
    }

    /// The same place, however the OS spells the path (`\\?\C:\...` or not).
    fn same(a: &Path, b: &Path) {
        assert_eq!(wire(a), wire(b));
    }

    /// A wire-path prefix that makes `/srv/data` valid on this OS.
    fn drive() -> &'static str {
        if cfg!(windows) { "/C:" } else { "" }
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
        same(&c.native, &root.join("a/b.txt"));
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

    // Symlinks need a privilege on Windows, so the tests that make them are
    // Unix-only.
    #[cfg(unix)]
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

    #[cfg(unix)]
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
        let d = drive();
        let ro = vec![format!("{d}/srv/data")];
        let ci = WriteGuard::with_case(&ro, true).unwrap();
        for p in ["/SRV/Data/a.txt", "/srv/DATA", "/Srv/data/sub/deep/x"] {
            assert_eq!(
                code(ci.check(&format!("{d}{p}"))),
                ErrorCode::ReadOnlyPath,
                "{p}"
            );
        }
        assert!(ci.check(&format!("{d}/srv/database/a")).is_ok());
        let cs = WriteGuard::with_case(&ro, false).unwrap();
        assert!(cs.check(&format!("{d}/SRV/Data/a.txt")).is_ok());
        assert_eq!(
            code(cs.check(&format!("{d}/srv/data/a.txt"))),
            ErrorCode::ReadOnlyPath
        );
    }

    #[test]
    fn parents_that_dont_exist_yet_are_still_checked() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        let g = guard(&[&ro]);
        assert_eq!(
            code(g.check(&wire(&root.join("ro/a/b/c/f.txt")))),
            ErrorCode::ReadOnlyPath
        );
        #[cfg(unix)]
        {
            symlink(&ro, root.join("link")).unwrap();
            assert_eq!(
                code(g.check(&wire(&root.join("link/a/b/c/f.txt")))),
                ErrorCode::ReadOnlyPath
            );
        }
        let c = g.check(&wire(&root.join("new/a/b/f.txt"))).unwrap();
        same(&c.native, &root.join("new/a/b/f.txt"));
    }

    #[cfg(unix)]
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
        let g = guard(&[&ro]);
        assert!(g.is_read_only_native(&ro));
        assert!(g.is_read_only_native(&ro.join(".keepnet-trash")));
        #[cfg(unix)]
        {
            symlink(&ro, root.join("link")).unwrap();
            assert!(g.is_read_only_native(&root.join("link/.keepnet-trash")));
        }
        assert!(!g.is_read_only_native(&root.join(".keepnet-trash")));
        // A folder that holds a read-only one is not itself read-only.
        assert!(!g.is_read_only_native(&root));
    }

    /// A filesystem that ignores case, simulated on the real one: each name
    /// is looked up exactly first, then without regard to case.
    #[cfg(unix)]
    fn ci_id(p: &Path, follow: bool) -> Option<FileId> {
        let mut cur = PathBuf::from("/");
        for c in p.components() {
            let std::path::Component::Normal(n) = c else {
                continue;
            };
            let direct = cur.join(n);
            cur = if std::fs::symlink_metadata(&direct).is_ok() {
                direct
            } else {
                let want = n.to_string_lossy().to_lowercase();
                std::fs::read_dir(&cur)
                    .ok()?
                    .filter_map(Result::ok)
                    .find(|e| e.file_name().to_string_lossy().to_lowercase() == want)?
                    .path()
            };
        }
        file_id(&cur, follow)
    }

    // Identities (and symlinks) are Unix-only: Windows has no file identities.
    #[cfg(unix)]
    #[test]
    fn another_spelling_of_a_read_only_folder_is_refused_by_identity() {
        let (_d, root) = base();
        let ro = root.join("Backup");
        std::fs::create_dir_all(ro.join("sub")).unwrap();
        std::fs::create_dir(root.join("other")).unwrap();
        let g = guard(&[&ro]).with_id_fn(ci_id);
        // Strings differ in case, the filesystem says they're one folder.
        for p in [
            "backup",
            "BACKUP/x",
            "backup/sub/deep/x.txt",
            "backup/new/deeper/x",
        ] {
            let e = g.check(&wire(&root.join(p))).unwrap_err();
            assert_eq!(e.code, ErrorCode::ReadOnlyPath, "{p}");
        }
        assert!(g.check(&wire(&root.join("other/x"))).is_ok());
        assert!(g.check(&wire(&root.join("backup2/x"))).is_ok());
        // Without the identity check the spelling gets through (that's the
        // hole this closes).
        let plain = guard(&[&ro]).with_id_fn(|_, _| None);
        assert!(plain.check(&wire(&root.join("backup"))).is_ok());
    }

    // Identities (and symlinks) are Unix-only: Windows has no file identities.
    #[cfg(unix)]
    #[test]
    fn another_spelling_of_a_folder_that_holds_a_read_only_one_is_refused() {
        let (_d, root) = base();
        let ro = root.join("Data/ro");
        std::fs::create_dir_all(&ro).unwrap();
        let g = guard(&[&ro]).with_id_fn(ci_id);
        for p in ["data", "DATA"] {
            let e = g.check(&wire(&root.join(p))).unwrap_err();
            assert_eq!(e.code, ErrorCode::ReadOnlyPath, "{p}");
            assert!(
                e.message.contains("contains a read-only path"),
                "{}",
                e.message
            );
        }
        assert!(g.check(&wire(&root.join("data/other"))).is_ok());
    }

    // Identities (and symlinks) are Unix-only: Windows has no file identities.
    #[cfg(unix)]
    #[test]
    fn a_hard_link_to_a_read_only_file_is_refused() {
        let (_d, root) = base();
        let ro = root.join("ro.txt");
        std::fs::write(&ro, b"x").unwrap();
        std::fs::hard_link(&ro, root.join("alias.txt")).unwrap();
        std::fs::write(root.join("free.txt"), b"y").unwrap();
        let g = guard(&[&ro]);
        assert_eq!(
            code(g.check(&wire(&root.join("alias.txt")))),
            ErrorCode::ReadOnlyPath
        );
        assert!(g.check(&wire(&root.join("free.txt"))).is_ok());
        assert!(g.is_read_only_native(&root.join("alias.txt")));
    }

    // Identities (and symlinks) are Unix-only: Windows has no file identities.
    #[cfg(unix)]
    #[test]
    fn a_read_only_path_that_doesnt_exist_yet_is_found_through_a_symlinked_parent() {
        let (_d, root) = base();
        std::fs::create_dir(root.join("real")).unwrap();
        symlink(root.join("real"), root.join("link")).unwrap();
        // Configured through the link, not created yet.
        let g = guard(&[&root.join("link/later/ro")]);
        for p in ["real/later/ro", "real/later/ro/x/y", "link/later/ro/x"] {
            let e = g.check(&wire(&root.join(p))).unwrap_err();
            assert_eq!(e.code, ErrorCode::ReadOnlyPath, "{p}");
        }
        // The folder that will hold it is protected from removal too.
        assert_eq!(
            code(g.check(&wire(&root.join("real/later")))),
            ErrorCode::ReadOnlyPath
        );
        assert!(g.check(&wire(&root.join("real/other"))).is_ok());
    }

    /// Identities by spelling only, as a case-insensitive filesystem with a
    /// bind mount would answer.
    fn fake_id(p: &Path, _follow: bool) -> Option<FileId> {
        match p.to_str()?.to_lowercase().as_str() {
            "/" => Some((1, 2)),
            "/mnt" => Some((1, 9)),
            "/mnt/share" => Some((1, 10)),
            "/mnt/share/backup" | "/bind" => Some((1, 11)),
            "/mnt/share/backup/x" => Some((1, 12)),
            _ => None,
        }
    }

    #[test]
    fn identities_match_spellings_and_aliases() {
        let ids = Identities::collect(&[PathBuf::from("/mnt/share/Backup")], &(fake_id as IdFn));
        assert_eq!(ids.own, [(1, 11)]);
        assert_eq!(ids.above, [(1, 10), (1, 9), (1, 2)]);
        let f: IdFn = fake_id;
        // Below, by another spelling and through an alias.
        assert!(ids.read_only(Path::new("/mnt/share/BACKUP/new"), &f));
        assert!(ids.read_only(Path::new("/bind/x/y"), &f));
        assert!(ids.read_only(Path::new("/bind"), &f));
        assert!(!ids.read_only(Path::new("/mnt/share/other"), &f));
        assert!(!ids.read_only(Path::new("/mnt/share"), &f));
        // Holding folders.
        assert!(ids.contains(Path::new("/MNT/share"), &f));
        assert!(ids.contains(Path::new("/mnt"), &f));
        assert!(!ids.contains(Path::new("/mnt/share/backup"), &f));
        assert!(!ids.contains(Path::new("/mnt/share/backup/x"), &f));
        assert!(!ids.contains(Path::new("/bind"), &f));
        // Nothing configured, nothing matches.
        let none = Identities::collect(&[], &f);
        assert!(!none.read_only(Path::new("/bind"), &f));
        assert!(!none.contains(Path::new("/mnt"), &f));
    }

    #[test]
    fn the_final_name_is_resolved_unless_it_is_a_link() {
        let (_d, root) = base();
        std::fs::write(root.join("f"), b"x").unwrap();
        assert_eq!(
            final_name_resolved(&root.join("f")).unwrap(),
            wire(&root.join("f"))
        );
        #[cfg(unix)]
        {
            symlink(root.join("f"), root.join("l")).unwrap();
            assert!(final_name_resolved(&root.join("l")).is_none());
        }
        assert!(final_name_resolved(&root.join("missing")).is_none());
    }

    #[test]
    fn bad_read_only_config_is_reported() {
        assert!(WriteGuard::with_case(&["relative".to_string()], false).is_err());
        assert!(WriteGuard::new(&[]).is_ok());
    }

    /// Everything the spy identity lookup was asked about.
    #[cfg(unix)]
    static ASKED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    #[cfg(unix)]
    fn spy_id(p: &Path, follow: bool) -> Option<FileId> {
        ASKED.lock().unwrap().push(p.to_path_buf());
        file_id(p, follow)
    }

    // Models macOS rules on Unix paths with symlinks.
    #[cfg(unix)]
    #[test]
    fn read_only_paths_in_protected_places_are_matched_by_spelling_only() {
        let (_d, root) = base();
        let home = root.join("home");
        let docs = home.join("Documents");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        // A read-only path inside Documents that is a link to somewhere else.
        symlink(root.join("other"), docs.join("ro")).unwrap();
        let ro = docs.join("ro");
        let policy = crate::tcc::force_policy_for_tests(&home, false);
        ASKED.lock().unwrap().clear();
        let g = guard(&[&ro]).with_id_fn(spy_id);
        // Not resolved (that would open Documents), so its target isn't
        // read-only without the grant; nothing inside Documents was asked.
        assert!(g.check(&wire(&root.join("other/x"))).is_ok());
        assert!(!g.is_read_only_native(&root.join("other/x")));
        assert!(
            ASKED.lock().unwrap().iter().all(|p| !p.starts_with(&docs)),
            "{:?}",
            ASKED.lock().unwrap()
        );
        // Judged by spelling it is still read-only, and anything native in a
        // protected place counts as not writable.
        assert!(g.is_read_only_native(&docs.join("a.txt")));
        // With the grant it is resolved as always.
        policy.set_granted(true);
        assert_eq!(
            code(g.check(&wire(&root.join("other/x")))),
            ErrorCode::ReadOnlyPath
        );
    }

    // Models macOS rules on Unix paths with symlinks.
    #[cfg(unix)]
    #[test]
    fn a_link_into_a_protected_folder_is_refused_before_it_is_resolved() {
        let (_d, root) = base();
        let home = root.join("home");
        std::fs::create_dir_all(home.join("Documents/sub")).unwrap();
        std::fs::create_dir_all(root.join("srv")).unwrap();
        symlink(home.join("Documents"), root.join("srv/link")).unwrap();
        let policy = crate::tcc::force_policy_for_tests(&home, false);
        let g = guard(&[]);
        let err = g.check(&wire(&root.join("srv/link/sub/new"))).unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(err.message.contains("Full Disk Access"), "{}", err.message);
        // The link itself is changed as itself; ordinary places pass.
        assert!(g.check(&wire(&root.join("srv/link"))).is_ok());
        assert!(g.check(&wire(&root.join("srv/new"))).is_ok());
        policy.set_granted(true);
        assert!(g.check(&wire(&root.join("srv/link/sub/new"))).is_ok());
    }
}
