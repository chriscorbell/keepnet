//! Wire path <-> native path mapping.
//!
//! The mapping logic is pure and takes a [`Flavor`], so the Windows rules are
//! unit-tested on every OS. Only the drive probe that asks Windows which
//! drives exist is `#[cfg(windows)]`.

use keepnet_proto::path;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileEntry};
use std::path::PathBuf;

/// The wire path of a native one, for tests (`/C:/Users/...` on Windows).
#[cfg(test)]
pub(crate) fn wire(p: &std::path::Path) -> String {
    native_to_wire(Flavor::CURRENT, p.to_str().unwrap()).unwrap()
}

/// Makes a symlink for tests on any OS: a folder link or a file link on
/// Windows (which needs to know; a dangling link is a file link), a plain
/// symlink elsewhere.
#[cfg(test)]
pub(crate) fn symlink(
    target: impl AsRef<std::path::Path>,
    link: impl AsRef<std::path::Path>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let target = target.as_ref();
        if target.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

/// Which OS's path rules to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Unix,
    Windows,
}

impl Flavor {
    /// The flavor of the OS this binary runs on.
    pub const CURRENT: Flavor = if cfg!(windows) {
        Flavor::Windows
    } else {
        Flavor::Unix
    };
}

/// What a wire path points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The Windows wire root `/`: a virtual folder listing drives.
    VirtualRoot,
    /// A real path on disk, with its canonical wire form.
    Path { wire: String, native: PathBuf },
}

impl Target {
    pub fn wire(&self) -> &str {
        match self {
            Target::VirtualRoot => "/",
            Target::Path { wire, .. } => wire,
        }
    }
}

/// Validates a path from the hub and maps it to a native path. The hub is not
/// trusted: relative paths, `.`/`..` segments and NUL bytes are rejected as
/// `InvalidRequest`.
pub fn resolve(flavor: Flavor, wire: &str) -> Result<Target, ErrorBody> {
    let wire = path::normalize(wire)
        .map_err(|e| ErrorBody::new(ErrorCode::InvalidRequest, format!("invalid path: {e}")))?;
    match flavor {
        Flavor::Unix => Ok(Target::Path {
            native: PathBuf::from(&wire),
            wire,
        }),
        Flavor::Windows => {
            if wire == "/" {
                return Ok(Target::VirtualRoot);
            }
            let native = path::wire_to_windows(&wire).map_err(|e| {
                ErrorBody::new(ErrorCode::InvalidRequest, format!("invalid path: {e}"))
            })?;
            Ok(Target::Path {
                native: PathBuf::from(native),
                wire,
            })
        }
    }
}

/// [`resolve`] for the OS this binary runs on.
pub fn resolve_current(wire: &str) -> Result<Target, ErrorBody> {
    resolve(Flavor::CURRENT, wire)
}

/// [`resolve_current`] for a request that will open the path: a path in a
/// macOS-protected location (Desktop, iCloud Drive, volumes, ...) fails with
/// `PermissionDenied` while Full Disk Access isn't detected, so the agent
/// never makes macOS ask on screen (see [`crate::tcc`]). Everything that opens
/// a path the hub named goes through this; the indexer, which judges
/// protected locations by its scope, uses [`resolve_current`].
pub fn resolve_checked(wire: &str) -> Result<Target, ErrorBody> {
    let target = resolve_current(wire)?;
    if let Target::Path { wire, .. } = &target {
        crate::tcc::check_wire(wire)?;
    }
    Ok(target)
}

/// Maps a native absolute path (for example a mount point) to a wire path.
pub fn native_to_wire(flavor: Flavor, native: &str) -> Option<String> {
    match flavor {
        Flavor::Unix => {
            if native.starts_with('/') {
                path::normalize(native).ok()
            } else {
                None
            }
        }
        Flavor::Windows => path::windows_to_wire(native),
    }
}

/// The folder entries for the Windows wire root: one `Dir` per drive letter
/// for which `exists` is true, named `C:` with path `/C:`.
pub fn drive_entries(exists: impl Fn(char) -> bool) -> Vec<FileEntry> {
    ('A'..='Z')
        .filter(|&c| exists(c))
        .map(|c| {
            let name = format!("{c}:");
            FileEntry::new(name.clone(), format!("/{name}"), EntryKind::Dir, 0)
        })
        .collect()
}

/// Drive letters present on this machine (`A`..`Z`). Only meaningful on Windows.
#[cfg(windows)]
pub fn present_drives() -> u32 {
    // SAFETY: GetLogicalDrives takes no arguments and only returns a bitmask.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() }
}

/// The entries of the Windows wire root as seen on this machine.
#[cfg(windows)]
pub fn current_drive_entries() -> Vec<FileEntry> {
    let mask = present_drives();
    drive_entries(|c| mask & (1 << (c as u8 - b'A')) != 0)
}

#[cfg(not(windows))]
pub fn current_drive_entries() -> Vec<FileEntry> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_paths() {
        let t = resolve(Flavor::Unix, "//srv/data//a/").unwrap();
        assert_eq!(
            t,
            Target::Path {
                wire: "/srv/data/a".into(),
                native: PathBuf::from("/srv/data/a")
            }
        );
        assert_eq!(
            resolve(Flavor::Unix, "/").unwrap(),
            Target::Path {
                wire: "/".into(),
                native: PathBuf::from("/")
            }
        );
    }

    #[test]
    fn hub_paths_are_not_trusted() {
        for bad in ["relative", "/a/../b", "/a/./b", "/a\0b", ""] {
            for flavor in [Flavor::Unix, Flavor::Windows] {
                let err = resolve(flavor, bad).unwrap_err();
                assert_eq!(err.code, ErrorCode::InvalidRequest, "{bad:?}");
            }
        }
    }

    #[test]
    fn windows_paths() {
        assert_eq!(resolve(Flavor::Windows, "/").unwrap(), Target::VirtualRoot);
        assert_eq!(
            resolve(Flavor::Windows, "/c:/Users/me").unwrap(),
            Target::Path {
                wire: "/C:/Users/me".into(),
                native: PathBuf::from(r"C:\Users\me")
            }
        );
        assert_eq!(
            resolve(Flavor::Windows, "/C:").unwrap(),
            Target::Path {
                wire: "/C:".into(),
                native: PathBuf::from(r"C:\")
            }
        );
        assert_eq!(
            resolve(Flavor::Windows, "/UNC/srv/share/x").unwrap(),
            Target::Path {
                wire: "/UNC/srv/share/x".into(),
                native: PathBuf::from(r"\\srv\share\x")
            }
        );
        // Not a drive: nothing to open on Windows.
        assert_eq!(
            resolve(Flavor::Windows, "/home/me").unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        // Characters Windows can't hold in a name never reach the OS.
        assert_eq!(
            resolve(Flavor::Windows, "/C:/a:b").unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn native_to_wire_both_flavors() {
        assert_eq!(
            native_to_wire(Flavor::Unix, "/mnt/disk/").unwrap(),
            "/mnt/disk"
        );
        assert_eq!(native_to_wire(Flavor::Unix, "/").unwrap(), "/");
        assert_eq!(native_to_wire(Flavor::Unix, "relative"), None);
        assert_eq!(native_to_wire(Flavor::Windows, r"C:\").unwrap(), "/C:");
        assert_eq!(
            native_to_wire(Flavor::Windows, r"d:\Data").unwrap(),
            "/D:/Data"
        );
        assert_eq!(native_to_wire(Flavor::Windows, "/mnt"), None);
    }

    #[test]
    fn drive_listing() {
        let entries = drive_entries(|c| matches!(c, 'C' | 'D' | 'Z'));
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["C:", "D:", "Z:"]);
        assert_eq!(entries[0].path, "/C:");
        assert_eq!(entries[0].kind, EntryKind::Dir);
        assert!(drive_entries(|_| false).is_empty());
        assert_eq!(drive_entries(|_| true).len(), 26);
    }
}
