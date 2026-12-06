//! Cached folder listings and stats for offline nodes, answered from the
//! index. Online nodes never come here.
//!
//! A folder is "in the index" when it has rows below it or its own row says a
//! complete listing was applied (`listed = 1`, so an empty folder lists as
//! empty). Anything else, including a folder the index deliberately skips
//! (an excluded mount point), is reported as unknown. Symlink targets and the
//! `unreadable` flag aren't kept in the index.

use super::IndexStore;
use super::store::{ENTRY_COLS, KIND_DIR, node_key, row_to_entry, split_path};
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
                return Ok(Listed::Unknown);
            };
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {ENTRY_COLS} FROM entries WHERE nkey = ?1 AND parent = ?2"
            ))?;
            let rows = stmt.query_map(params![nkey, dir], |r| row_to_entry(r, 0))?;
            let entries: Vec<FileEntry> = rows.collect::<Result<_, _>>()?;
            if !entries.is_empty() {
                return Ok(Listed::Entries(entries));
            }
            let (parent, name) = split_path(&dir);
            let own: Option<(i64, i64)> = c
                .query_row(
                    "SELECT kind, listed FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
                    params![nkey, parent, name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(match own {
                // An indexed file (or other non-folder): say so, like an
                // online node does.
                Some((kind, _)) if kind != KIND_DIR => Listed::NotAFolder,
                Some((_, 1)) => Listed::Entries(Vec::new()),
                _ => Listed::Unknown,
            })
        })
        .await
        .map_err(|e| {
            tracing::error!("reading the cached listing failed: {e}");
            ErrorBody::new(ErrorCode::Internal, "internal error")
        })?;
    match found {
        Listed::Entries(entries) => Ok(entries),
        Listed::NotAFolder => Err(ErrorBody::new(
            ErrorCode::NotADirectory,
            format!("not a folder: {wire}"),
        )),
        Listed::Unknown => Err(ErrorBody::new(
            ErrorCode::NodeOffline,
            format!("{node_name} is offline and this folder isn't in the index"),
        )),
    }
}

enum Listed {
    Entries(Vec<FileEntry>),
    NotAFolder,
    Unknown,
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
