//! Filesystem helpers shared by the write operations (owner: A1).

use super::super::fs::{build_entry, mtime_ms};
use super::super::io_error;
use super::Work;
use keepnet_proto::{ErrorBody, FileEntry, path};
use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Renames `from` to `to`, failing with `ErrorKind::AlreadyExists` instead of
/// replacing an existing `to` (renameat2 `RENAME_NOREPLACE` on Linux,
/// `renamex_np(RENAME_EXCL)` on macOS, `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING` on Windows; elsewhere a checked fallback).
/// Fails with `ErrorKind::CrossesDevices` across filesystems.
///
/// Where the filesystem can't do an atomic no-replace rename, a check and a
/// plain rename stand in: another process could slip a file in between, but
/// the check still catches everything that was there.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rename_noreplace_os(from, to).map_err(crossing)
}

/// Gives "different filesystem" errors their own kind on every platform.
fn crossing(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::CrossesDevices {
        return err;
    }
    #[cfg(unix)]
    let cross = err.raw_os_error() == Some(libc::EXDEV);
    #[cfg(windows)]
    let cross = err.raw_os_error() == Some(17); // ERROR_NOT_SAME_DEVICE
    #[cfg(not(any(unix, windows)))]
    let cross = false;
    if cross {
        io::Error::new(io::ErrorKind::CrossesDevices, err)
    } else {
        err
    }
}

/// The portable stand-in: look, then rename.
///
/// Used only where the filesystem has no atomic no-replace rename. There is a
/// window between the look and the rename in which another process could
/// create `to`; the rename would then replace it (a file) or fail (a folder).
/// Nothing here can close that window, and every caller already treats `to`
/// as a name it just made up or one that was checked a moment ago.
#[cfg_attr(windows, allow(dead_code))]
fn rename_checked(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::rename(from, to),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "linux")]
fn rename_noreplace_os(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    const RENAME_NOREPLACE: libc::c_uint = 1;
    let cstr = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path contains a NUL byte"))
    };
    let (f, t) = (cstr(from)?, cstr(to)?);
    // SAFETY: both pointers are valid NUL-terminated strings that outlive
    // the call; AT_FDCWD makes the paths relative to nothing (they're
    // absolute).
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            f.as_ptr(),
            libc::AT_FDCWD,
            t.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // The kernel or the filesystem doesn't know the flag.
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => rename_checked(from, to),
        _ => Err(err),
    }
}

#[cfg(target_os = "macos")]
fn rename_noreplace_os(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let cstr = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path contains a NUL byte"))
    };
    let (f, t) = (cstr(from)?, cstr(to)?);
    // SAFETY: both pointers are valid NUL-terminated strings that outlive
    // the call.
    let rc = unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // Filesystems without exclusive renames (exFAT, some network shares).
        Some(libc::ENOTSUP | libc::EINVAL) => rename_checked(from, to),
        _ => Err(err),
    }
}

#[cfg(windows)]
fn rename_noreplace_os(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (f, t) = (wide(from), wide(to));
    // SAFETY: both buffers are NUL-terminated UTF-16 that outlive the call.
    // No flags: an existing destination is an error, and a move across
    // volumes isn't attempted.
    let ok = unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_noreplace_os(from: &Path, to: &Path) -> io::Result<()> {
    rename_checked(from, to)
}

/// fsyncs a folder so a rename in it is durable (no-op on Windows).
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        match std::fs::File::open(dir)?.sync_all() {
            // Some filesystems (FUSE, network) can't sync a folder.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(()),
            other => other,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

fn system_time(ms: i64) -> SystemTime {
    match u64::try_from(ms) {
        Ok(ms) => UNIX_EPOCH + Duration::from_millis(ms),
        Err(_) => UNIX_EPOCH - Duration::from_millis(ms.unsigned_abs()),
    }
}

/// Sets a file's or folder's modification time (Unix ms).
pub fn set_mtime(path: &Path, mtime_ms: i64) -> io::Result<()> {
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        // Folders can only be opened with backup semantics.
        std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
    };
    #[cfg(not(windows))]
    let file = std::fs::File::open(path)?;
    file.set_modified(system_time(mtime_ms))
}

/// Removes a file, a symlink (not its target) or a folder tree. Never
/// follows symlinks. Checks `work` for cancellation and counts removed bytes.
pub fn remove_tree(path: &Path, work: &Work) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    remove_entry(path, &meta, work)
}

/// The error a cancelled walk stops with.
fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "the request was cancelled")
}

fn remove_entry(path: &Path, meta: &Metadata, work: &Work) -> io::Result<()> {
    if work.cancelled() {
        return Err(cancelled());
    }
    if meta.is_dir() {
        // Never empties a place macOS would ask about.
        crate::tcc::check_native(path)
            .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, e.message))?;
        for item in std::fs::read_dir(path)? {
            let item = item?;
            // Doesn't follow symlinks.
            let child = item.metadata()?;
            remove_entry(&item.path(), &child, work)?;
        }
        remove_dir(path)
    } else {
        if meta.is_file() {
            work.add_bytes(meta.len());
        }
        remove_file(path, meta)
    }
}

#[cfg(not(windows))]
fn remove_dir(path: &Path) -> io::Result<()> {
    std::fs::remove_dir(path)
}

#[cfg(not(windows))]
fn remove_file(path: &Path, _meta: &Metadata) -> io::Result<()> {
    std::fs::remove_file(path)
}

#[cfg(windows)]
fn remove_dir(path: &Path) -> io::Result<()> {
    std::fs::remove_dir(path).or_else(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied && clear_readonly(path) {
            std::fs::remove_dir(path)
        } else {
            Err(e)
        }
    })
}

#[cfg(windows)]
fn remove_file(path: &Path, meta: &Metadata) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let is_dir_link = meta.file_type().is_symlink_dir();
    let remove = |p: &Path| {
        if is_dir_link {
            std::fs::remove_dir(p)
        } else {
            std::fs::remove_file(p)
        }
    };
    remove(path).or_else(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied && clear_readonly(path) {
            remove(path)
        } else {
            Err(e)
        }
    })
}

/// Windows refuses to delete read-only files; the user asked for the delete,
/// so the attribute goes first.
///
/// Never for a link: `set_permissions` opens the path and so follows a
/// symlink or junction, which would change the attribute of whatever it
/// points at (the user's data, outside what is being deleted). Deleting a link
/// removes the link itself and doesn't need its target's attribute cleared,
/// and where a link's own read-only attribute does get in the way, the delete
/// fails with an error rather than touching the target.
#[cfg(windows)]
fn clear_readonly(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    let mut perms = meta.permissions();
    if !perms.readonly() {
        return false;
    }
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(path, perms).is_ok()
}

/// The entry for `native`, reported as `wire`. A symlink is reported as a
/// link (like a listing does).
pub fn entry_for(native: &Path, wire: &str) -> Result<FileEntry, ErrorBody> {
    let meta = std::fs::symlink_metadata(native).map_err(|e| io_error(&e, wire))?;
    Ok(build_entry(path::file_name(wire), wire, native, &meta))
}

/// Modification time of `meta` in Unix ms, as listings report it.
pub fn mtime_of(meta: &Metadata) -> Option<i64> {
    mtime_ms(meta)
}

/// True when both paths name the same file or folder (same device and inode,
/// or on Windows the same volume and file index). Used for case-only renames
/// on case-insensitive filesystems and to refuse copying a folder into
/// itself. Neither path is followed if it is a symlink.
pub fn same_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        match (file_id(a), file_id(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
}

/// The volume serial number and file index of `p` (Windows' device and
/// inode). A symlink or junction is opened itself, never followed.
#[cfg(windows)]
fn file_id(p: &Path) -> io::Result<(u32, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
    };
    // Backup semantics opens folders too; reading attributes is all it needs.
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(p)?;
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for the duration of the call and `info` is
    // a valid, writable BY_HANDLE_FILE_INFORMATION.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber, index))
}

/// A fresh partial name: `.keepnet-partial-<random>`.
pub fn partial_name() -> String {
    format!(
        "{}-{:016x}",
        keepnet_proto::names::PARTIAL_PREFIX,
        rand::random::<u64>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::symlink;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn rename_noreplace_moves_into_free_names() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, b"one").unwrap();
        rename_noreplace(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&b).unwrap(), b"one");
        // Folders too.
        let (x, y) = (d.path().join("x"), d.path().join("y"));
        std::fs::create_dir(&x).unwrap();
        std::fs::write(x.join("f"), b"f").unwrap();
        rename_noreplace(&x, &y).unwrap();
        assert_eq!(std::fs::read(y.join("f")).unwrap(), b"f");
    }

    #[test]
    fn rename_noreplace_never_overwrites() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"old").unwrap();
        let e = rename_noreplace(&a, &b).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&a).unwrap(), b"new");
        assert_eq!(std::fs::read(&b).unwrap(), b"old");
        // An existing folder, empty or not, and a symlink (even a dangling one).
        let dir = d.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(
            rename_noreplace(&a, &dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        std::fs::write(dir.join("keep"), b"k").unwrap();
        assert_eq!(
            rename_noreplace(&a, &dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let link = d.path().join("link");
        symlink(d.path().join("nowhere"), &link).unwrap();
        assert_eq!(
            rename_noreplace(&a, &link).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(std::fs::read(dir.join("keep")).is_ok());
        assert_eq!(std::fs::read(&a).unwrap(), b"new");
    }

    #[test]
    fn rename_noreplace_reports_a_missing_source() {
        let d = tmp();
        let e = rename_noreplace(&d.path().join("nope"), &d.path().join("x")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_checked_fallback_also_refuses_to_overwrite() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"old").unwrap();
        assert_eq!(
            rename_checked(&a, &b).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let c = d.path().join("c");
        rename_checked(&a, &c).unwrap();
        assert_eq!(std::fs::read(&c).unwrap(), b"new");
    }

    // Unix-only: needs a second filesystem (device numbers).
    #[cfg(unix)]
    #[test]
    fn crossing_filesystems_has_its_own_error_kind() {
        let here = tmp();
        let there = std::path::Path::new("/dev/shm");
        let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev());
        if !there.is_dir() || dev(there).ok() == dev(here.path()).ok() {
            eprintln!("no second filesystem to test with; skipping");
            return;
        }
        let src = here.path().join("f");
        std::fs::write(&src, b"x").unwrap();
        let dst = there.join(format!("keepnet-test-{}", partial_name()));
        let e = rename_noreplace(&src, &dst).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::CrossesDevices, "{e}");
        assert!(src.exists() && !dst.exists());
    }

    #[test]
    fn sync_dir_works_on_folders() {
        let d = tmp();
        sync_dir(d.path()).unwrap();
        // sync_dir does nothing on Windows.
        if cfg!(unix) {
            assert!(sync_dir(&d.path().join("missing")).is_err());
        }
    }

    #[test]
    fn mtimes_are_set_on_files_and_folders() {
        let d = tmp();
        let f = d.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        let sub = d.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        for (p, ms) in [(&f, 1_500_000_000_123_i64), (&sub, 1_400_000_000_456)] {
            set_mtime(p, ms).unwrap();
            let got = mtime_of(&std::fs::metadata(p).unwrap()).unwrap();
            assert_eq!(got, ms);
        }
        // Before 1970.
        set_mtime(&f, -86_400_000).unwrap();
        assert_eq!(mtime_of(&std::fs::metadata(&f).unwrap()), Some(-86_400_000));
        assert!(set_mtime(&d.path().join("missing"), 1).is_err());
    }

    #[test]
    fn remove_tree_removes_everything_and_counts_bytes() {
        let d = tmp();
        let t = d.path().join("t");
        std::fs::create_dir_all(t.join("a/b")).unwrap();
        std::fs::write(t.join("one"), vec![0u8; 100]).unwrap();
        std::fs::write(t.join("a/two"), vec![0u8; 50]).unwrap();
        std::fs::write(t.join("a/b/three"), vec![0u8; 7]).unwrap();
        let work = Work::new();
        remove_tree(&t, &work).unwrap();
        assert!(!t.exists());
        assert_eq!(work.bytes_done(), 157);
        // A single file, and a missing path.
        let f = d.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        remove_tree(&f, &Work::new()).unwrap();
        assert_eq!(
            remove_tree(&f, &Work::new()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn remove_tree_never_follows_symlinks() {
        let d = tmp();
        let outside = d.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("precious"), b"keep me").unwrap();
        let t = d.path().join("t");
        std::fs::create_dir(&t).unwrap();
        symlink(&outside, t.join("dirlink")).unwrap();
        symlink(outside.join("precious"), t.join("filelink")).unwrap();
        symlink(d.path().join("gone"), t.join("dangling")).unwrap();
        remove_tree(&t, &Work::new()).unwrap();
        assert!(!t.exists());
        assert_eq!(std::fs::read(outside.join("precious")).unwrap(), b"keep me");
        // The path itself being a link: only the link goes.
        let l = d.path().join("l");
        symlink(&outside, &l).unwrap();
        remove_tree(&l, &Work::new()).unwrap();
        assert!(std::fs::symlink_metadata(&l).is_err());
        assert!(outside.join("precious").exists());
    }

    #[test]
    fn remove_tree_stops_when_cancelled() {
        let d = tmp();
        let t = d.path().join("t");
        std::fs::create_dir(&t).unwrap();
        std::fs::write(t.join("f"), b"x").unwrap();
        let work = Work::new();
        work.cancel();
        let e = remove_tree(&t, &work).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        assert!(t.join("f").exists());
    }

    #[test]
    fn entries_describe_files_folders_and_links() {
        let d = tmp();
        let f = d.path().join("f.txt");
        std::fs::write(&f, b"hello").unwrap();
        let wire = |p: &Path| crate::paths::wire(p);
        let e = entry_for(&f, &wire(&f)).unwrap();
        assert_eq!((e.name.as_str(), e.size, e.is_symlink), ("f.txt", 5, false));
        assert!(e.mtime_ms.is_some());
        let link = d.path().join("l");
        symlink(&f, &link).unwrap();
        let e = entry_for(&link, &wire(&link)).unwrap();
        assert!(e.is_symlink);
        let target = e.link_target.as_deref().unwrap();
        // Windows can read a link's target back in its `\\?\` form.
        #[cfg(windows)]
        let target = target.strip_prefix(r"\\?\").unwrap_or(target);
        assert_eq!(Some(target), f.to_str());
        let e = entry_for(d.path(), &wire(d.path())).unwrap();
        assert_eq!(e.kind, keepnet_proto::EntryKind::Dir);
        let err = entry_for(&d.path().join("nope"), "/nope").unwrap_err();
        assert_eq!(err.code, keepnet_proto::ErrorCode::NotFound);
    }

    #[test]
    fn same_entry_compares_identity() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();
        std::fs::hard_link(&a, d.path().join("a2")).unwrap();
        assert!(same_entry(&a, &a));
        assert!(same_entry(&a, &d.path().join("a2")));
        assert!(!same_entry(&a, &b));
        assert!(!same_entry(&a, &d.path().join("missing")));
        // A symlink is its own entry.
        symlink(&a, d.path().join("l")).unwrap();
        assert!(!same_entry(&a, &d.path().join("l")));
        // A link to a folder is its own entry too, and a folder is itself.
        symlink(d.path(), d.path().join("dl")).unwrap();
        assert!(same_entry(d.path(), d.path()));
        assert!(!same_entry(d.path(), &d.path().join("dl")));
        // Another spelling of a name on a case-insensitive filesystem is the
        // same entry.
        let upper = d.path().join("A");
        if upper.exists() {
            assert!(same_entry(&a, &upper));
        }
    }

    #[test]
    fn partial_names_are_internal_and_unique() {
        let (a, b) = (partial_name(), partial_name());
        assert_ne!(a, b);
        for n in [&a, &b] {
            assert!(keepnet_proto::names::is_internal_name(n), "{n}");
            let hex = n.strip_prefix(".keepnet-partial-").unwrap();
            assert_eq!(hex.len(), 16);
            assert!(hex.bytes().all(|c| c.is_ascii_hexdigit()));
        }
    }
}
