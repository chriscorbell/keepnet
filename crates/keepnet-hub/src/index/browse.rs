//! Cached folder listings and stats for offline nodes, answered from the
//! index. Online nodes never come here.
//!
//! A folder is "in the index" when it has rows below it or its own row says a
//! complete listing was applied (`listed = 1`, so an empty folder lists as
//! empty). Anything else, including a folder the index deliberately skips
//! (an excluded mount point), is reported as unknown. Symlink targets and the
//! `unreadable` flag aren't kept in the index.

use super::IndexStore;
use super::store::{ENTRY_COLS, node_key, row_to_entry, split_path};
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileEntry};
use rusqlite::{OptionalExtension, params};

/// The children of `wire` from the index, or a `node_offline` error saying
/// the folder isn't in the index.
pub async fn list_dir(
    store: &IndexStore,
    node_id: &str,
    node_name: &str,
    wire: &str,
) -> Result<Vec<FileEntry>, ErrorBody> {
    let (id, dir) = (node_id.to_string(), wire.to_string());
    let found = store
        .read(move |c| {
            let Some(nkey) = node_key(c, &id, false)? else {
                return Ok(None);
            };
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {ENTRY_COLS} FROM entries WHERE nkey = ?1 AND parent = ?2"
            ))?;
            let rows = stmt.query_map(params![nkey, dir], |r| row_to_entry(r, 0))?;
            let entries: Vec<FileEntry> = rows.collect::<Result<_, _>>()?;
            if !entries.is_empty() {
                return Ok(Some(entries));
            }
            let (parent, name) = split_path(&dir);
            let listed: Option<i64> = c
                .query_row(
                    "SELECT listed FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
                    params![nkey, parent, name],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(match listed {
                Some(1) => Some(Vec::new()),
                _ => None,
            })
        })
        .await
        .map_err(|e| {
            tracing::error!("reading the cached listing failed: {e}");
            ErrorBody::new(ErrorCode::Internal, "internal error")
        })?;
    found.ok_or_else(|| {
        ErrorBody::new(
            ErrorCode::NodeOffline,
            format!("{node_name} is offline and this folder isn't in the index"),
        )
    })
}

/// One entry from the index, `None` when it isn't there (or the index can't
/// be read; the caller then reports the node as offline).
pub async fn stat(store: &IndexStore, node_id: &str, wire: &str) -> Option<FileEntry> {
    let (id, p) = (node_id.to_string(), wire.to_string());
    let result = store
        .read(move |c| {
            let Some(nkey) = node_key(c, &id, false)? else {
                return Ok(None);
            };
            if p == "/" {
                let root: bool = c
                    .prepare_cached(
                        "SELECT 1 FROM entries WHERE nkey = ?1 AND parent = '' AND name = ''",
                    )?
                    .exists([nkey])?;
                return Ok(root.then(|| FileEntry::new("/", "/", EntryKind::Dir, 0)));
            }
            let (parent, name) = split_path(&p);
            c.query_row(
                &format!(
                    "SELECT {ENTRY_COLS} FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3"
                ),
                params![nkey, parent, name],
                |r| row_to_entry(r, 0),
            )
            .optional()
        })
        .await;
    match result {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("reading the cached entry failed: {e}");
            None
        }
    }
}
