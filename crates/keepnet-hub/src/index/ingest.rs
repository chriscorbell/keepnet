//! Applying change batches from agents to `index.db`.
//!
//! [`apply_batch`] applies one [`IndexBatch`] in a single transaction on
//! [`IndexStore::write`] and moves the node's change cursor (`epoch`, `seq`,
//! `last_update` in `index_nodes`) in the same transaction, so the stored
//! cursor always describes exactly the rows that are there. The caller sends
//! the ack once the call returns.
//!
//! # Listings
//!
//! A [`IndexChange::Listing`] arrives in parts (possibly spread over several
//! batches). The hub upserts each part's entries as they come and remembers
//! which names it has seen in a per-connection [`ListingState`] (held by the
//! connection's apply task, so it disappears with the connection). On the
//! last part it deletes the folder's children that no part named (with their
//! subtrees) and records the folder's `listed` mark and mtime. A part > 0 that
//! doesn't continue the state (the hub or agent restarted mid-listing) only
//! upserts: no deletes and no mark.
//!
//! The names seen are kept as 64-bit hashes (8 bytes each) rather than
//! strings, so even a folder with millions of entries costs tens of
//! megabytes. A hash collision could keep a deleted child around until the
//! folder's next listing; it can't remove a live one.
//!
//! # Entry counts
//!
//! `GET /api/v1/index/status` shows how many entries each node has.
//! `COUNT(*)` over 10 million rows takes too long for a status poll, so
//! [`EntryCounts`] keeps a per-node count in memory. Every ingest write
//! updates it inside the writer closure (so it can't race another write), and
//! [`entry_count`] fills in a node's count with one `COUNT(*)` the first time
//! it is asked for after a hub start. Counts are never persisted.

use super::IndexStore;
use super::store::{
    FLAG_HIDDEN, FLAG_SYMLINK, KIND_DIR, below_bounds, below_sql, category_code, ext_of, join_path,
    kind_code, node_key, split_path,
};
use crate::db::DbError;
use crate::util::now_ms;
use keepnet_proto::agent::index::{IndexBatch, IndexChange, IndexCursor, IndexEntry};
use keepnet_proto::{FileCategory, path};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex};

/// Rows deleted per write when a whole node is removed.
const REMOVE_CHUNK: i64 = 20_000;

/// How a batch was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyStatus {
    /// Applied; the cursor moved.
    Applied,
    /// Same epoch and `seq` <= the cursor: already applied, skipped.
    Duplicate,
    /// Applied, but batches between the cursor and this one are missing: the
    /// caller should run a reconcile.
    Gap,
}

/// What [`apply_batch`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// The `seq` to acknowledge.
    pub ack_seq: u64,
    pub status: ApplyStatus,
}

/// Per-connection memory of a listing in progress.
#[derive(Debug, Default)]
pub struct ListingState {
    current: Option<InProgress>,
}

#[derive(Debug)]
struct InProgress {
    dir: String,
    next_part: u32,
    /// False when the listing's first part was never seen: apply entries
    /// only.
    tracking: bool,
    /// Hashes of the child names seen so far.
    names: Vec<u64>,
}

fn name_hash(name: &str) -> u64 {
    let mut h = DefaultHasher::new();
    name.hash(&mut h);
    h.finish()
}

/// In-memory per-node entry counts (see the module docs).
#[derive(Clone, Default)]
pub struct EntryCounts {
    inner: Arc<Mutex<HashMap<String, i64>>>,
}

impl EntryCounts {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, node_id: &str) -> Option<i64> {
        self.inner
            .lock()
            .expect("counts poisoned")
            .get(node_id)
            .copied()
    }

    fn set(&self, node_id: &str, n: i64) {
        self.inner
            .lock()
            .expect("counts poisoned")
            .insert(node_id.to_string(), n);
    }

    fn add(&self, node_id: &str, delta: i64) {
        if let Some(n) = self.inner.lock().expect("counts poisoned").get_mut(node_id) {
            *n += delta;
        }
    }

    fn forget(&self, node_id: &str) {
        self.inner.lock().expect("counts poisoned").remove(node_id);
    }
}

/// The stored change cursor of a node, `None` when the hub has no applied
/// batch for it.
pub async fn cursor(store: &IndexStore, node_id: &str) -> Result<Option<IndexCursor>, DbError> {
    let id = node_id.to_string();
    store
        .read(move |c| {
            let row: Option<(Option<String>, i64)> = c
                .query_row(
                    "SELECT epoch, seq FROM index_nodes WHERE node_id = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(match row {
                Some((Some(epoch), seq)) => Some(IndexCursor {
                    epoch,
                    seq: seq.max(0) as u64,
                }),
                _ => None,
            })
        })
        .await
}

/// Applies one batch for `node_id`. Always returns the listing state to keep
/// using; after a failure it is reset (so a continuing listing only upserts).
pub async fn apply_batch(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
    state: ListingState,
    batch: IndexBatch,
) -> (ListingState, Result<Applied, DbError>) {
    let id = node_id.to_string();
    let counts = counts.clone();
    let outcome = store
        .write(move |conn| {
            let mut state = state;
            let res = apply_in_tx(conn, &id, &batch, &mut state, &counts);
            if res.is_err() {
                state = ListingState::default();
            }
            Ok((state, res))
        })
        .await;
    match outcome {
        Ok((state, Ok(applied))) => (state, Ok(applied)),
        Ok((state, Err(e))) => (state, Err(DbError::from(e))),
        Err(e) => (ListingState::default(), Err(e)),
    }
}

struct Ctx<'a> {
    tx: &'a Transaction<'a>,
    nkey: i64,
    /// Rows added minus rows removed.
    delta: i64,
}

fn apply_in_tx(
    conn: &mut Connection,
    node_id: &str,
    batch: &IndexBatch,
    state: &mut ListingState,
    counts: &EntryCounts,
) -> rusqlite::Result<Applied> {
    let tx = conn.transaction()?;
    let existed = node_key(&tx, node_id, false)?.is_some();
    let nkey = node_key(&tx, node_id, true)?.expect("created");
    let (epoch, seq): (Option<String>, i64) = tx.query_row(
        "SELECT epoch, seq FROM index_nodes WHERE nkey = ?1",
        [nkey],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let seq = seq.max(0) as u64;
    let same_epoch = epoch.as_deref() == Some(batch.epoch.as_str());
    if same_epoch && batch.seq <= seq {
        // Nothing to write; dropping the transaction also drops a node row
        // created just above (it can't be here: same_epoch implies it
        // existed).
        return Ok(Applied {
            ack_seq: batch.seq,
            status: ApplyStatus::Duplicate,
        });
    }
    let gap = if same_epoch {
        batch.seq > seq + 1
    } else {
        // A new epoch (a new agent process) starts at 1.
        *state = ListingState::default();
        batch.seq != 1
    };

    let mut ctx = Ctx {
        tx: &tx,
        nkey,
        delta: 0,
    };
    for change in &batch.changes {
        apply_change(&mut ctx, state, change)?;
    }
    tx.execute(
        "UPDATE index_nodes SET epoch = ?2, seq = ?3, last_update = ?4 WHERE nkey = ?1",
        params![nkey, batch.epoch, batch.seq as i64, now_ms()],
    )?;
    let delta = ctx.delta;
    tx.commit()?;
    // Still inside the serialized writer closure, so no other write can
    // slip between the commit and the count update.
    if existed {
        counts.add(node_id, delta);
    } else {
        counts.set(node_id, delta);
    }
    Ok(Applied {
        ack_seq: batch.seq,
        status: if gap {
            ApplyStatus::Gap
        } else {
            ApplyStatus::Applied
        },
    })
}

fn apply_change(
    ctx: &mut Ctx<'_>,
    state: &mut ListingState,
    change: &IndexChange,
) -> rusqlite::Result<()> {
    match change {
        IndexChange::Listing {
            dir,
            dir_mtime_ms,
            part,
            last,
            entries,
        } => {
            let Ok(dir) = path::normalize(dir) else {
                tracing::debug!("index listing with a bad path ignored");
                return Ok(());
            };
            apply_listing(ctx, state, &dir, *dir_mtime_ms, *part, *last, entries)
        }
        IndexChange::Upsert { parent, entry } => {
            let Ok(parent) = path::normalize(parent) else {
                return Ok(());
            };
            upsert_entry(ctx, &parent, entry)?;
            Ok(())
        }
        IndexChange::Remove { path: p } => {
            let Ok(p) = path::normalize(p) else {
                return Ok(());
            };
            if p == "/" {
                return clear_dir(ctx, "/");
            }
            let (parent, name) = split_path(&p);
            ctx.delta -= ctx
                .tx
                .prepare_cached(
                    "DELETE FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
                )?
                .execute(params![ctx.nkey, parent, name])? as i64;
            delete_below(ctx, &p)
        }
        IndexChange::Clear { dir } => {
            let Ok(dir) = path::normalize(dir) else {
                return Ok(());
            };
            clear_dir(ctx, &dir)
        }
    }
}

fn apply_listing(
    ctx: &mut Ctx<'_>,
    state: &mut ListingState,
    dir: &str,
    dir_mtime_ms: Option<i64>,
    part: u32,
    last: bool,
    entries: &[IndexEntry],
) -> rusqlite::Result<()> {
    // Decide whether this part continues a listing we have been following.
    let continues = matches!(
        &state.current,
        Some(s) if s.tracking && s.dir == dir && s.next_part == part
    );
    if part == 0 {
        state.current = Some(InProgress {
            dir: dir.to_string(),
            next_part: 0,
            tracking: true,
            names: Vec::new(),
        });
    } else if !continues {
        state.current = Some(InProgress {
            dir: dir.to_string(),
            next_part: part,
            tracking: false,
            names: Vec::new(),
        });
    }
    let cur = state.current.as_mut().expect("set above");
    cur.next_part = part.saturating_add(1);

    for e in entries {
        if !path::is_valid_name(&e.name) {
            continue;
        }
        if cur.tracking {
            cur.names.push(name_hash(&e.name));
        }
        upsert_entry(ctx, dir, e)?;
    }

    if last {
        let finished = state.current.take().expect("set above");
        if finished.tracking {
            finish_listing(ctx, dir, dir_mtime_ms, finished.names)?;
        }
    }
    Ok(())
}

/// The last part of a followed listing: drop the children it didn't name and
/// mark the folder as listed.
fn finish_listing(
    ctx: &mut Ctx<'_>,
    dir: &str,
    dir_mtime_ms: Option<i64>,
    mut seen: Vec<u64>,
) -> rusqlite::Result<()> {
    seen.sort_unstable();
    let gone: Vec<(i64, String, i64)> = {
        let mut stmt = ctx
            .tx
            .prepare_cached("SELECT id, name, kind FROM entries WHERE nkey = ?1 AND parent = ?2")?;
        let rows = stmt.query_map(params![ctx.nkey, dir], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        let mut gone = Vec::new();
        for row in rows {
            let (id, name, kind): (i64, String, i64) = row?;
            if seen.binary_search(&name_hash(&name)).is_err() {
                gone.push((id, name, kind));
            }
        }
        gone
    };
    for (id, name, kind) in gone {
        if kind == KIND_DIR {
            delete_below(ctx, &join_path(dir, &name))?;
        }
        ctx.delta -= ctx
            .tx
            .prepare_cached("DELETE FROM entries WHERE id = ?1")?
            .execute([id])? as i64;
    }
    mark_listed(ctx, dir, dir_mtime_ms)
}

/// Sets `listed`/`listed_mtime` on the folder's own row, creating the row
/// (and the root row `/`) when it isn't there yet.
fn mark_listed(ctx: &mut Ctx<'_>, dir: &str, mtime: Option<i64>) -> rusqlite::Result<()> {
    let (parent, name) = split_path(dir);
    let changed = ctx
        .tx
        .prepare_cached(
            "UPDATE entries SET listed = 1, listed_mtime = ?4 \
             WHERE nkey = ?1 AND parent = ?2 AND name = ?3 \
             AND (listed != 1 OR listed_mtime IS NOT ?4)",
        )?
        .execute(params![ctx.nkey, parent, name, mtime])?;
    if changed == 0 {
        let exists: bool = ctx
            .tx
            .prepare_cached("SELECT 1 FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3")?
            .exists(params![ctx.nkey, parent, name])?;
        if !exists {
            ctx.tx
                .prepare_cached(
                    "INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags, listed_mtime, listed) \
                     VALUES (?1, ?2, ?3, '', ?4, ?5, 0, ?6, 0, ?6, 1)",
                )?
                .execute(params![
                    ctx.nkey,
                    parent,
                    name,
                    KIND_DIR,
                    category_code(FileCategory::Folder),
                    mtime
                ])?;
            if !parent.is_empty() {
                // The root row isn't an entry; it is never counted.
                ctx.delta += 1;
            }
        }
    }
    Ok(())
}

/// Adds or updates one child of `parent`. Writes nothing when the stored
/// values already match.
fn upsert_entry(ctx: &mut Ctx<'_>, parent: &str, e: &IndexEntry) -> rusqlite::Result<()> {
    if !path::is_valid_name(&e.name) {
        return Ok(());
    }
    let kind = kind_code(e.kind);
    let flags =
        (if e.symlink { FLAG_SYMLINK } else { 0 }) | (if e.hidden { FLAG_HIDDEN } else { 0 });
    let size = e.size.min(i64::MAX as u64) as i64;
    let existing: Option<(i64, i64, i64, Option<i64>, i64)> = ctx
        .tx
        .prepare_cached(
            "SELECT id, kind, size, mtime, flags FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
        )?
        .query_row(params![ctx.nkey, parent, e.name], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let category = category_code(FileCategory::from_name(&e.name, e.kind));
    match existing {
        None => {
            ctx.tx
                .prepare_cached(
                    "INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )?
                .execute(params![
                    ctx.nkey,
                    parent,
                    e.name,
                    ext_of(&e.name),
                    kind,
                    category,
                    size,
                    e.mtime_ms,
                    flags
                ])?;
            ctx.delta += 1;
        }
        Some((id, old_kind, old_size, old_mtime, old_flags)) => {
            if old_kind == kind && old_size == size && old_mtime == e.mtime_ms && old_flags == flags
            {
                return Ok(());
            }
            ctx.tx
                .prepare_cached(
                    "UPDATE entries SET ext = ?2, kind = ?3, category = ?4, size = ?5, mtime = ?6, flags = ?7 \
                     WHERE id = ?1",
                )?
                .execute(params![
                    id,
                    ext_of(&e.name),
                    kind,
                    category,
                    size,
                    e.mtime_ms,
                    flags
                ])?;
            if old_kind == KIND_DIR && kind != KIND_DIR {
                // A folder was replaced by something else: forget what was
                // below it and its listing mark.
                delete_below(ctx, &join_path(parent, &e.name))?;
                ctx.tx
                    .prepare_cached(
                        "UPDATE entries SET listed = 0, listed_mtime = NULL WHERE id = ?1",
                    )?
                    .execute([id])?;
            }
        }
    }
    Ok(())
}

/// Deletes every row below folder `dir` (not `dir` itself).
fn delete_below(ctx: &mut Ctx<'_>, dir: &str) -> rusqlite::Result<()> {
    let (d, lo, hi) = below_bounds(dir);
    let n = ctx
        .tx
        .prepare_cached(&format!(
            "DELETE FROM entries WHERE nkey = ?1 AND {}",
            below_sql(2)
        ))?
        .execute(params![ctx.nkey, d, lo, hi])?;
    ctx.delta -= n as i64;
    Ok(())
}

/// `Clear`: delete everything below `dir`, keep `dir`, forget its listing.
fn clear_dir(ctx: &mut Ctx<'_>, dir: &str) -> rusqlite::Result<()> {
    delete_below(ctx, dir)?;
    let (parent, name) = split_path(dir);
    ctx.tx
        .prepare_cached(
            "UPDATE entries SET listed = 0, listed_mtime = NULL \
             WHERE nkey = ?1 AND parent = ?2 AND name = ?3 AND (listed != 0 OR listed_mtime IS NOT NULL)",
        )?
        .execute(params![ctx.nkey, parent, name])?;
    Ok(())
}

/// Deletes a node's index (all rows and the `index_nodes` row), in chunks so
/// that other writes (other nodes' batches) can interleave.
pub async fn remove_node(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
) -> Result<(), DbError> {
    let id = node_id.to_string();
    let Some(nkey) = store.read(move |c| node_key(c, &id, false)).await? else {
        counts.forget(node_id);
        return Ok(());
    };
    loop {
        let n = store
            .write(move |c| {
                c.execute(
                    "DELETE FROM entries WHERE id IN (SELECT id FROM entries WHERE nkey = ?1 LIMIT ?2)",
                    params![nkey, REMOVE_CHUNK],
                )
            })
            .await?;
        if (n as i64) < REMOVE_CHUNK {
            break;
        }
        tokio::task::yield_now().await;
    }
    let (id, counts2) = (node_id.to_string(), counts.clone());
    store
        .write(move |c| {
            c.execute("DELETE FROM index_nodes WHERE node_id = ?1", [&id])?;
            counts2.forget(&id);
            Ok(())
        })
        .await
}

/// Removes the index of every node that no longer exists in the main
/// database (an interrupted [`remove_node`], or a batch that raced a node
/// deletion). The index's node list is read before the main database's, so
/// a node enrolled in between is never taken for an orphan.
pub async fn purge_orphans(
    store: &IndexStore,
    counts: &EntryCounts,
    db: &crate::db::Db,
) -> Result<usize, DbError> {
    let indexed: Vec<String> = store
        .read(|c| {
            let mut stmt = c.prepare("SELECT node_id FROM index_nodes")?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .await?;
    if indexed.is_empty() {
        return Ok(0);
    }
    let known: std::collections::HashSet<String> = db
        .call(|c| {
            let mut stmt = c.prepare("SELECT id FROM nodes")?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .await?;
    let mut n = 0;
    for id in indexed {
        if !known.contains(&id) {
            remove_node(store, counts, &id).await?;
            n += 1;
        }
    }
    Ok(n)
}

/// When the hub last applied a batch, by node id.
pub async fn last_updates(store: &IndexStore) -> Result<HashMap<String, i64>, DbError> {
    store
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT node_id, last_update FROM index_nodes WHERE last_update IS NOT NULL",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .await
}

/// How many entries the hub holds for a node (the hidden root row `/` isn't
/// counted). Fast after the first call; see the module docs.
pub async fn entry_count(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
) -> Result<u64, DbError> {
    if let Some(n) = counts.get(node_id) {
        return Ok(n.max(0) as u64);
    }
    let (id, counts) = (node_id.to_string(), counts.clone());
    // On the writer so the count can't race an ingest's own update.
    let n = store
        .write(move |c| {
            if let Some(n) = counts.get(&id) {
                return Ok(Some(n));
            }
            let Some(nkey) = node_key(c, &id, false)? else {
                return Ok(None);
            };
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM entries WHERE nkey = ?1 AND parent != ''",
                [nkey],
                |r| r.get(0),
            )?;
            counts.set(&id, n);
            Ok(Some(n))
        })
        .await?;
    Ok(n.unwrap_or(0).max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::EntryKind;

    fn file(name: &str, size: u64) -> IndexEntry {
        IndexEntry {
            name: name.into(),
            kind: EntryKind::File,
            size,
            mtime_ms: Some(1000),
            symlink: false,
            hidden: false,
        }
    }

    fn dir(name: &str) -> IndexEntry {
        IndexEntry {
            name: name.into(),
            kind: EntryKind::Dir,
            size: 0,
            mtime_ms: Some(1000),
            symlink: false,
            hidden: false,
        }
    }

    fn listing(d: &str, part: u32, last: bool, entries: Vec<IndexEntry>) -> IndexChange {
        IndexChange::Listing {
            dir: d.into(),
            dir_mtime_ms: Some(77),
            part,
            last,
            entries,
        }
    }

    fn batch(epoch: &str, seq: u64, changes: Vec<IndexChange>) -> IndexBatch {
        IndexBatch {
            epoch: epoch.into(),
            seq,
            changes,
        }
    }

    async fn store() -> (tempfile::TempDir, IndexStore, EntryCounts) {
        let d = tempfile::tempdir().unwrap();
        let s = IndexStore::open(&d.path().join("index.db")).unwrap();
        (d, s, EntryCounts::new())
    }

    async fn paths(s: &IndexStore) -> Vec<String> {
        s.read(|c| {
            let mut stmt = c.prepare("SELECT parent, name FROM entries ORDER BY parent, name")?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            let mut all: Vec<String> = rows.iter().map(|(p, n)| join_path(p, n)).collect();
            all.sort();
            Ok(all)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn listing_parts_delete_missing_children_and_subtrees() {
        let (_d, s, counts) = store().await;
        let mut st = ListingState::default();
        // Full tree: /a (dir with a file and a subdir) and /b.txt
        let b1 = batch(
            "e",
            1,
            vec![
                listing("/", 0, true, vec![dir("a"), file("b.txt", 1)]),
                listing("/a", 0, true, vec![dir("sub"), file("x.txt", 2)]),
                listing("/a/sub", 0, true, vec![file("deep.txt", 3)]),
            ],
        );
        let (s1, r) = apply_batch(&s, &counts, "n1", st, b1).await;
        st = s1;
        assert_eq!(r.unwrap().status, ApplyStatus::Applied);
        assert_eq!(
            paths(&s).await,
            ["/", "/a", "/a/sub", "/a/sub/deep.txt", "/a/x.txt", "/b.txt"]
        );
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), 5);

        // Re-list "/" in two parts across two batches, without "a": the
        // folder and everything below it goes; b.txt stays.
        let b2 = batch("e", 2, vec![listing("/", 0, false, vec![file("b.txt", 1)])]);
        let (s2, r) = apply_batch(&s, &counts, "n1", st, b2).await;
        st = s2;
        r.unwrap();
        // Nothing deleted before the last part.
        assert!(paths(&s).await.contains(&"/a/sub/deep.txt".to_string()));
        let b3 = batch("e", 3, vec![listing("/", 1, true, vec![file("c.txt", 5)])]);
        let (s3, r) = apply_batch(&s, &counts, "n1", st, b3).await;
        st = s3;
        r.unwrap();
        assert_eq!(paths(&s).await, ["/", "/b.txt", "/c.txt"]);
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), 2);

        // A listing part > 0 with no part 0 seen: upsert only, no deletes,
        // no listed mark.
        let b4 = batch("e", 4, vec![listing("/", 3, true, vec![file("d.txt", 1)])]);
        let (_st, r) = apply_batch(&s, &counts, "n1", st, b4).await;
        r.unwrap();
        assert_eq!(paths(&s).await, ["/", "/b.txt", "/c.txt", "/d.txt"]);
    }

    #[tokio::test]
    async fn marks_listed_and_creates_the_root_row() {
        let (_d, s, counts) = store().await;
        let b = batch(
            "e",
            1,
            vec![listing("/srv/data", 0, true, vec![file("a", 1)])],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        let row: (i64, Option<i64>) = s
            .read(|c| {
                c.query_row(
                    "SELECT listed, listed_mtime FROM entries WHERE parent = '/srv' AND name = 'data'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(row, (1, Some(77)));
        let b = batch("e", 2, vec![listing("/", 0, true, vec![dir("srv")])]);
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        let root: (String, String, i64) = s
            .read(|c| {
                c.query_row(
                    "SELECT parent, name, listed FROM entries WHERE parent = ''",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(root, ("".into(), "".into(), 1));
    }

    #[tokio::test]
    async fn unchanged_rows_are_not_rewritten() {
        let (_d, s, counts) = store().await;
        let ch = || vec![listing("/", 0, true, vec![file("a.txt", 1), dir("d")])];
        apply_batch(
            &s,
            &counts,
            "n1",
            ListingState::default(),
            batch("e", 1, ch()),
        )
        .await
        .1
        .unwrap();
        let before: i64 = s.write(|c| Ok(c.total_changes() as i64)).await.unwrap();
        // The same listing again: only the cursor row (and the root's
        // listed mark, which already matches) is written.
        apply_batch(
            &s,
            &counts,
            "n1",
            ListingState::default(),
            batch("e", 2, ch()),
        )
        .await
        .1
        .unwrap();
        let after: i64 = s.write(|c| Ok(c.total_changes() as i64)).await.unwrap();
        assert_eq!(after - before, 1, "only index_nodes changed");
    }

    #[tokio::test]
    async fn upsert_remove_clear_and_kind_changes() {
        let (_d, s, counts) = store().await;
        let b = batch(
            "e",
            1,
            vec![
                listing("/", 0, true, vec![dir("a")]),
                listing("/a", 0, true, vec![file("x.TXT", 4), dir("sub")]),
                listing("/a/sub", 0, true, vec![file("y", 1)]),
                IndexChange::Upsert {
                    parent: "/a".into(),
                    entry: IndexEntry {
                        name: ".hid.png".into(),
                        kind: EntryKind::File,
                        size: 9,
                        mtime_ms: None,
                        symlink: true,
                        hidden: true,
                    },
                },
            ],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        let (ext, cat, flags): (String, i64, i64) = s
            .read(|c| {
                c.query_row(
                    "SELECT ext, category, flags FROM entries WHERE name = 'x.TXT'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!((ext.as_str(), cat, flags), ("txt", 4, 0));
        let flags: i64 = s
            .read(|c| {
                c.query_row(
                    "SELECT flags FROM entries WHERE name = '.hid.png'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(flags, 3);

        // Upsert changes size; a folder replaced by a file loses its subtree.
        let b = batch(
            "e",
            2,
            vec![
                IndexChange::Upsert {
                    parent: "/a".into(),
                    entry: file("x.TXT", 10),
                },
                IndexChange::Upsert {
                    parent: "/a".into(),
                    entry: file("sub", 1),
                },
            ],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        assert_eq!(
            paths(&s).await,
            ["/", "/a", "/a/.hid.png", "/a/sub", "/a/x.TXT"]
        );
        // Remove a file; Clear a folder.
        let b = batch(
            "e",
            3,
            vec![
                IndexChange::Remove {
                    path: "/a/x.TXT".into(),
                },
                IndexChange::Clear { dir: "/a".into() },
            ],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        assert_eq!(paths(&s).await, ["/", "/a"]);
        let listed: i64 = s
            .read(|c| {
                c.query_row("SELECT listed FROM entries WHERE name = 'a'", [], |r| {
                    r.get(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(listed, 0, "Clear forgets the listing mark");
        // Remove a folder with subtree.
        let b = batch("e", 4, vec![IndexChange::Remove { path: "/a".into() }]);
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        assert_eq!(paths(&s).await, ["/"]);
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn cursor_duplicates_epochs_and_gaps() {
        let (_d, s, counts) = store().await;
        let apply = |b: IndexBatch| {
            let (s, counts) = (s.clone(), counts.clone());
            async move {
                apply_batch(&s, &counts, "n1", ListingState::default(), b)
                    .await
                    .1
                    .unwrap()
            }
        };
        assert_eq!(cursor(&s, "n1").await.unwrap(), None);
        let r = apply(batch(
            "e1",
            1,
            vec![listing("/", 0, true, vec![file("a", 1)])],
        ))
        .await;
        assert_eq!(r.status, ApplyStatus::Applied);
        let r = apply(batch("e1", 2, vec![])).await;
        assert_eq!(r.status, ApplyStatus::Applied);
        // Duplicate: acked, skipped (the change would otherwise add "dup").
        let r = apply(batch(
            "e1",
            2,
            vec![listing("/", 0, true, vec![file("dup", 1)])],
        ))
        .await;
        assert_eq!((r.status, r.ack_seq), (ApplyStatus::Duplicate, 2));
        assert!(!paths(&s).await.contains(&"/dup".to_string()));
        assert_eq!(
            cursor(&s, "n1").await.unwrap(),
            Some(IndexCursor {
                epoch: "e1".into(),
                seq: 2
            })
        );
        // Gap: applied, flagged.
        let r = apply(batch(
            "e1",
            5,
            vec![listing("/", 0, true, vec![file("a", 1), file("late", 1)])],
        ))
        .await;
        assert_eq!(r.status, ApplyStatus::Gap);
        assert!(paths(&s).await.contains(&"/late".to_string()));
        // A new epoch replaces the stored one; seq 1 is not a gap.
        let r = apply(batch("e2", 1, vec![])).await;
        assert_eq!(r.status, ApplyStatus::Applied);
        assert_eq!(
            cursor(&s, "n1").await.unwrap(),
            Some(IndexCursor {
                epoch: "e2".into(),
                seq: 1
            })
        );
        // A new epoch that doesn't start at 1 is a gap.
        let r = apply(batch("e3", 4, vec![])).await;
        assert_eq!(r.status, ApplyStatus::Gap);
    }

    #[tokio::test]
    async fn remove_node_deletes_everything_in_chunks() {
        let (_d, s, counts) = store().await;
        let entries: Vec<_> = (0..300).map(|i| file(&format!("f{i}.txt"), 1)).collect();
        for node in ["n1", "n2"] {
            apply_batch(
                &s,
                &counts,
                node,
                ListingState::default(),
                batch("e", 1, vec![listing("/", 0, true, entries.clone())]),
            )
            .await
            .1
            .unwrap();
        }
        remove_node(&s, &counts, "n1").await.unwrap();
        let (n1, n2): (i64, i64) = s
            .read(|c| {
                let k1: i64 = c.query_row(
                    "SELECT COUNT(*) FROM entries e JOIN index_nodes n USING(nkey) WHERE n.node_id = 'n1'",
                    [],
                    |r| r.get(0),
                )?;
                let k2: i64 = c.query_row(
                    "SELECT COUNT(*) FROM entries e JOIN index_nodes n USING(nkey) WHERE n.node_id = 'n2'",
                    [],
                    |r| r.get(0),
                )?;
                Ok((k1, k2))
            })
            .await
            .unwrap();
        assert_eq!((n1, n2), (0, 301));
        assert_eq!(cursor(&s, "n1").await.unwrap(), None);
        // The trigram index was cleaned too.
        let hits: i64 = s
            .read(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM entries_fts WHERE entries_fts MATCH '\"f12\"'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(hits, 11, "f12 and f120..f129 of n2 only");
    }

    /// Rough throughput check; prints rows per second. Run with
    /// `cargo test -p keepnet-hub --release ingest_throughput -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn ingest_throughput() {
        let (_d, s, counts) = store().await;
        let mut st = ListingState::default();
        let start = std::time::Instant::now();
        let total = 200_000u32;
        let mut seq = 0;
        for chunk in 0..(total / 2000) {
            let entries: Vec<_> = (0..2000)
                .map(|i| file(&format!("file-{chunk}-{i}.dat"), i as u64))
                .collect();
            seq += 1;
            let b = batch(
                "e",
                seq,
                vec![listing(&format!("/data/d{chunk}"), 0, true, entries)],
            );
            let (st2, r) = apply_batch(&s, &counts, "n1", st, b).await;
            st = st2;
            r.unwrap();
        }
        let secs = start.elapsed().as_secs_f64();
        println!(
            "{total} rows in {secs:.2}s = {:.0} rows/s",
            total as f64 / secs
        );
    }
}
