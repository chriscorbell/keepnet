//! Trash, list, restore and purge (owner: A2).

use super::guard::Checked;
use super::{Work, WriteCtx};
use keepnet_proto::api::TrashItem;
use keepnet_proto::{ErrorBody, FileEntry};
use std::path::PathBuf;

/// Where trash folders may go, besides each volume's root.
#[derive(Debug, Clone, Default)]
pub struct TrashConfig {
    /// `trash_roots` from the agent config (native paths): a
    /// `.keepnet-trash` folder inside the first one on the item's
    /// filesystem is preferred over the volume root and the home folder.
    pub roots: Vec<PathBuf>,
    /// The agent user's home folder.
    pub home: Option<PathBuf>,
    /// Only `roots`: never a volume root or the home folder (tests, dev).
    pub roots_only: bool,
}

/// Moves the item at `path` to the trash on its filesystem (blocking).
pub fn trash(ctx: &WriteCtx, path: &str, work: &Work) -> Result<TrashItem, ErrorBody> {
    let _ = (ctx, path, work);
    todo!("A2")
}

/// [`trash`] for a path that already passed the guard.
pub fn trash_checked(
    ctx: &WriteCtx,
    target: &Checked,
    work: &Work,
) -> Result<TrashItem, ErrorBody> {
    let _ = (ctx, target, work);
    todo!("A2")
}

/// Every trashed item (newest first) and the trash folders that couldn't be read.
pub fn list(ctx: &WriteCtx, work: &Work) -> Result<(Vec<TrashItem>, Vec<String>), ErrorBody> {
    let _ = (ctx, work);
    todo!("A2")
}

/// Puts a trashed item back; returns the restored entry.
pub fn restore(ctx: &WriteCtx, id: &str, work: &Work) -> Result<FileEntry, ErrorBody> {
    let _ = (ctx, id, work);
    todo!("A2")
}

/// Deletes one trashed item permanently.
pub fn purge(ctx: &WriteCtx, id: &str, work: &Work) -> Result<(), ErrorBody> {
    let _ = (ctx, id, work);
    todo!("A2")
}

/// Deletes every item trashed before `older_than_ms`; returns how many.
pub fn purge_expired(ctx: &WriteCtx, older_than_ms: i64, work: &Work) -> Result<u64, ErrorBody> {
    let _ = (ctx, older_than_ms, work);
    todo!("A2")
}

/// Deletes everything in every trash folder; returns how many items.
pub fn empty(ctx: &WriteCtx, work: &Work) -> Result<u64, ErrorBody> {
    let _ = (ctx, work);
    todo!("A2")
}
