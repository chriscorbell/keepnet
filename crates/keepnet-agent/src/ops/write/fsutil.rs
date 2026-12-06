//! Filesystem helpers shared by the write operations (owner: A1).

use super::Work;
use keepnet_proto::{ErrorBody, FileEntry};
use std::io;
use std::path::Path;

/// Renames `from` to `to`, failing with `ErrorKind::AlreadyExists` instead of
/// replacing an existing `to` (renameat2 `RENAME_NOREPLACE` on Linux,
/// `renamex_np(RENAME_EXCL)` on macOS, `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING` on Windows; elsewhere a checked fallback).
/// Fails with `ErrorKind::CrossesDevices` across filesystems.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let _ = (from, to);
    todo!("A1")
}

/// fsyncs a folder so a rename in it is durable (no-op on Windows).
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    let _ = dir;
    todo!("A1")
}

/// Sets a file's or folder's modification time (Unix ms).
pub fn set_mtime(path: &Path, mtime_ms: i64) -> io::Result<()> {
    let _ = (path, mtime_ms);
    todo!("A1")
}

/// Removes a file, a symlink (not its target) or a folder tree. Never
/// follows symlinks. Checks `work` for cancellation and counts removed bytes.
pub fn remove_tree(path: &Path, work: &Work) -> io::Result<()> {
    let _ = (path, work);
    todo!("A1")
}

/// The entry for `native`, reported as `wire`. A symlink is reported as a
/// link (like a listing does).
pub fn entry_for(native: &Path, wire: &str) -> Result<FileEntry, ErrorBody> {
    let _ = (native, wire);
    todo!("A1")
}

/// True when both paths name the same file or folder (same device and inode
/// / file id). Used for case-only renames on case-insensitive filesystems.
pub fn same_entry(a: &Path, b: &Path) -> bool {
    let _ = (a, b);
    todo!("A1")
}

/// A fresh partial name: `.keepnet-partial-<random>`.
pub fn partial_name() -> String {
    todo!("A1")
}
