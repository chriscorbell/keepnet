//! Picking a destination under a `ConflictMode` (owner: A1).

use super::guard::Checked;
use super::{Work, WriteCtx};
use keepnet_proto::api::ConflictMode;
use keepnet_proto::{ErrorBody, FileEntry};
use std::path::PathBuf;

/// Where the new item may go.
#[derive(Debug)]
pub enum Target {
    /// Nothing is there (any existing item was trashed for `replace`, or a
    /// numbered name was picked for `keep_both`). Still write with
    /// [`super::fsutil::rename_noreplace`]: another process may race.
    Free { wire: String, native: PathBuf },
    /// Taken and the mode was `ask`.
    Conflict(FileEntry),
    /// Taken and the mode was `skip`.
    Skip(FileEntry),
}

/// Resolves `dest` (already checked) for a new item. `is_dir` says what the
/// incoming item is (numbered names don't split a folder's "extension").
/// `replace` trashes the existing item with [`super::trash::trash_checked`]
/// (so it fails with `cannot_trash` when there is no trash there).
pub fn resolve(
    ctx: &WriteCtx,
    dest: &Checked,
    mode: ConflictMode,
    is_dir: bool,
    work: &Work,
) -> Result<Target, ErrorBody> {
    let _ = (ctx, dest, mode, is_dir, work);
    todo!("A1")
}
