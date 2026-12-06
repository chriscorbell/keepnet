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
//! # Big deletes
//!
//! The index has one writer, and a transaction that deletes millions of rows
//! (plus their trigram entries) would hold it for seconds. A batch therefore
//! only deletes a bounded number of rows ([`TX_DELETE_BUDGET`]) inside its
//! transaction. When a `Clear`, `Remove`, kind change or finished listing
//! would delete more, the transaction is rolled back, the rows are deleted
//! in separate small transactions of at most [`DELETE_CHUNK`] rows (other
//! writes interleave between them), and the batch is applied again. Deletes
//! are idempotent: if the hub stops half-way the batch was never
//! acknowledged, and the agent sends it again.
//!
//! # Fencing
//!
//! Every write checks a [`Fence`] inside the writer closure. The apply task
//! passes one that is false once the node was deleted or a newer connection
//! of the same node registered, so a queued batch of a dead connection can
//! neither recreate a deleted node's index nor move a cursor backwards.
//!
//! # Entry counts
//!
//! `GET /api/v1/index/status` shows how many entries each node has.
//! `COUNT(*)` over 10 million rows takes too long for a status poll, so
//! [`EntryCounts`] keeps a per-node count in memory. Every ingest write
//! updates it right after it commits (still inside the writer closure), and
//! [`entry_count`] fills in a node's count with one `COUNT(*)` on a reader
//! connection (never on the writer) the first time it is asked for after a
//! hub start. A version number per node tells whether an ingest write landed
//! while the count ran; if so the count is thrown away and retried. Counts
//! are never persisted.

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
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Rows deleted per write when a whole node or a huge subtree is removed
/// (small in unit tests, so they can cross it with few rows).
const DELETE_CHUNK: i64 = if cfg!(test) { 400 } else { 20_000 };
/// Rows one batch transaction may delete before the batch is applied with
/// the big deletes done in chunks first.
const TX_DELETE_BUDGET: i64 = DELETE_CHUNK;
/// Most times one batch is re-applied after chunked deletes (every round
/// removes at least one row, so this is only a safety net).
const MAX_PRUNE_ROUNDS: usize = 10_000;

/// Decides, inside the writer closure, whether a write may still happen.
/// `false` means the node was deleted or a newer connection took over.
pub type Fence = Arc<dyn Fn() -> bool + Send + Sync>;

/// A fence that always allows the write.
pub fn open_fence() -> Fence {
    Arc::new(|| true)
}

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
    /// Not applied: the fence said the node or connection is gone. Don't
    /// acknowledge.
    Fenced,
}

/// What [`apply_batch`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// The `seq` to acknowledge.
    pub ack_seq: u64,
    pub status: ApplyStatus,
}

/// Per-connection memory of a listing in progress.
#[derive(Debug, Default, Clone)]
pub struct ListingState {
    current: Option<InProgress>,
}

#[derive(Debug, Clone)]
struct InProgress {
    dir: String,
    next_part: u32,
    /// False when the listing's first part was never seen: apply entries
    /// only.
    tracking: bool,
    /// Hashes of the child names seen so far, one shared chunk per part (so
    /// that keeping a copy of the state costs a few pointers, not the
    /// names).
    names: Vec<Arc<Vec<u64>>>,
}

impl InProgress {
    /// All hashes, sorted.
    fn sorted_names(&self) -> Vec<u64> {
        let mut all: Vec<u64> = Vec::with_capacity(self.names.iter().map(|c| c.len()).sum());
        for c in &self.names {
            all.extend_from_slice(c);
        }
        all.sort_unstable();
        all
    }
}

fn name_hash(name: &str) -> u64 {
    let mut h = DefaultHasher::new();
    name.hash(&mut h);
    h.finish()
}

/// In-memory per-node entry counts (see the module docs).
#[derive(Clone, Default)]
pub struct EntryCounts {
    inner: Arc<CountsInner>,
}

#[derive(Default)]
struct CountsInner {
    slots: Mutex<HashMap<String, Slot>>,
    /// Source of slot versions; never reused, so a version seen before a
    /// `forget` can't come back.
    next_version: AtomicU64,
    /// Chunked delete transactions run so far (see the module docs).
    chunk_deletes: AtomicU64,
}

#[derive(Default)]
struct Slot {
    count: Option<i64>,
    version: u64,
}

impl EntryCounts {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many chunked delete transactions big deletes needed so far.
    pub fn chunk_deletes(&self) -> u64 {
        self.inner.chunk_deletes.load(Ordering::Relaxed)
    }

    fn bump(&self) -> u64 {
        self.inner.next_version.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn get(&self, node_id: &str) -> Option<i64> {
        self.inner
            .slots
            .lock()
            .expect("counts poisoned")
            .get(node_id)
            .and_then(|s| s.count)
    }

    /// The node's version: changes with every write that touches its rows.
    fn version(&self, node_id: &str) -> u64 {
        self.inner
            .slots
            .lock()
            .expect("counts poisoned")
            .get(node_id)
            .map_or(0, |s| s.version)
    }

    /// A write changed the node's rows by `delta` (applied only when the
    /// count is known).
    fn changed(&self, node_id: &str, delta: i64) {
        let v = self.bump();
        let mut m = self.inner.slots.lock().expect("counts poisoned");
        let s = m.entry(node_id.to_string()).or_default();
        s.version = v;
        if let Some(n) = s.count.as_mut() {
            *n += delta;
        }
    }

    /// The node had no rows before this write: its count is exactly `n`.
    fn set_exact(&self, node_id: &str, n: i64) {
        let v = self.bump();
        let mut m = self.inner.slots.lock().expect("counts poisoned");
        let s = m.entry(node_id.to_string()).or_default();
        s.version = v;
        s.count = Some(n);
    }

    /// Stores a counted value, unless a write touched the node since
    /// `version` was read.
    fn set_if_unchanged(&self, node_id: &str, version: u64, n: i64) -> bool {
        let mut m = self.inner.slots.lock().expect("counts poisoned");
        let s = m.entry(node_id.to_string()).or_default();
        if s.version != version {
            return false;
        }
        s.count = Some(n);
        true
    }

    fn forget(&self, node_id: &str) {
        let v = self.bump();
        let mut m = self.inner.slots.lock().expect("counts poisoned");
        let s = m.entry(node_id.to_string()).or_default();
        s.version = v;
        s.count = None;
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

/// Whether a reconcile of `node_id` was started and not carried through to
/// its last rescan request (see [`set_reconcile_pending`]).
pub async fn reconcile_pending(store: &IndexStore, node_id: &str) -> Result<bool, DbError> {
    let id = node_id.to_string();
    store
        .read(move |c| {
            c.query_row(
                "SELECT reconcile_pending FROM index_nodes WHERE node_id = ?1",
                [&id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map(|v| v == Some(1))
        })
        .await
}

/// Records that a reconcile of `node_id` is under way (`true`, before the
/// folder stamps are asked for) or was carried through (`false`, once the
/// agent accepted the last rescan request). Never creates the node's row: a
/// node without one gets a full walk anyway. Nothing is written when `fence`
/// says the connection is gone.
pub async fn set_reconcile_pending(
    store: &IndexStore,
    node_id: &str,
    fence: &Fence,
    pending: bool,
) -> Result<(), DbError> {
    let (id, fence) = (node_id.to_string(), fence.clone());
    store
        .write(move |c| {
            if fence() {
                c.execute(
                    "UPDATE index_nodes SET reconcile_pending = ?2 WHERE node_id = ?1",
                    params![id, i64::from(pending)],
                )?;
            }
            Ok(())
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
    apply_fenced(store, counts, node_id, &open_fence(), state, batch).await
}

/// [`apply_batch`] with a [`Fence`] checked inside every write.
pub async fn apply_fenced(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
    fence: &Fence,
    state: ListingState,
    batch: IndexBatch,
) -> (ListingState, Result<Applied, DbError>) {
    let batch = Arc::new(batch);
    let mut state = state;
    for _ in 0..MAX_PRUNE_ROUNDS {
        let (id, counts2, fence2, b) = (
            node_id.to_string(),
            counts.clone(),
            fence.clone(),
            batch.clone(),
        );
        let outcome = store
            .write(move |conn| {
                let mut state = state;
                let backup = state.clone();
                let res = apply_in_tx(conn, &id, &b, &mut state, &counts2, &fence2);
                let res = match res {
                    Ok(Step::Done(applied)) => Ok(Step::Done(applied)),
                    Ok(Step::Heavy(h)) => {
                        // Rolled back: the batch runs again after the prune.
                        state = backup;
                        Ok(Step::Heavy(h))
                    }
                    Err(e) => {
                        state = ListingState::default();
                        Err(e)
                    }
                };
                Ok((state, res))
            })
            .await;
        let heavy = match outcome {
            Ok((st, Ok(Step::Done(applied)))) => return (st, Ok(applied)),
            Ok((st, Ok(Step::Heavy(h)))) => {
                state = st;
                h
            }
            Ok((_, Err(e))) => return (ListingState::default(), Err(DbError::from(e))),
            Err(e) => return (ListingState::default(), Err(e)),
        };
        match prune(store, counts, node_id, fence, heavy).await {
            Ok(true) => {}
            Ok(false) => {
                return (
                    state,
                    Ok(Applied {
                        ack_seq: batch.seq,
                        status: ApplyStatus::Fenced,
                    }),
                );
            }
            Err(e) => return (ListingState::default(), Err(e)),
        }
    }
    (
        ListingState::default(),
        Err(DbError::Task(
            "a batch kept hitting big deletes; giving up".into(),
        )),
    )
}

/// Work a batch left for the chunked deleter.
enum Heavy {
    /// Everything below this folder.
    Subtree(String),
    /// The children of `dir` that a finished listing didn't name.
    Gone { dir: String, seen: Vec<u64> },
}

enum Step {
    Done(Applied),
    Heavy(Heavy),
}

/// Why applying a batch stopped.
enum Abort {
    Db(rusqlite::Error),
    Heavy(Heavy),
}

impl From<rusqlite::Error> for Abort {
    fn from(e: rusqlite::Error) -> Self {
        Abort::Db(e)
    }
}

type R<T> = Result<T, Abort>;

struct Ctx<'a> {
    tx: &'a Transaction<'a>,
    nkey: i64,
    /// Rows added minus rows removed.
    delta: i64,
    /// Rows removed so far by this transaction (against the budget).
    removed: i64,
}

fn apply_in_tx(
    conn: &mut Connection,
    node_id: &str,
    batch: &IndexBatch,
    state: &mut ListingState,
    counts: &EntryCounts,
    fence: &Fence,
) -> Result<Step, rusqlite::Error> {
    if !fence() {
        return Ok(Step::Done(Applied {
            ack_seq: batch.seq,
            status: ApplyStatus::Fenced,
        }));
    }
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
        return Ok(Step::Done(Applied {
            ack_seq: batch.seq,
            status: ApplyStatus::Duplicate,
        }));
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
        removed: 0,
    };
    for change in &batch.changes {
        match apply_change(&mut ctx, state, change) {
            Ok(()) => {}
            Err(Abort::Db(e)) => return Err(e),
            Err(Abort::Heavy(h)) => return Ok(Step::Heavy(h)),
        }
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
        counts.changed(node_id, delta);
    } else {
        counts.set_exact(node_id, delta);
    }
    Ok(Step::Done(Applied {
        ack_seq: batch.seq,
        status: if gap {
            ApplyStatus::Gap
        } else {
            ApplyStatus::Applied
        },
    }))
}

fn apply_change(ctx: &mut Ctx<'_>, state: &mut ListingState, change: &IndexChange) -> R<()> {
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
            upsert_entry(ctx, &parent, entry)
        }
        IndexChange::Remove { path: p } => {
            let Ok(p) = path::normalize(p) else {
                return Ok(());
            };
            if p == "/" {
                return clear_dir(ctx, "/");
            }
            let (parent, name) = split_path(&p);
            let n = ctx
                .tx
                .prepare_cached(
                    "DELETE FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
                )?
                .execute(params![ctx.nkey, parent, name])? as i64;
            ctx.delta -= n;
            ctx.removed += n;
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

/// The name an entry is stored under: drive segments directly below the root
/// are upper case, like the normalized request paths that look them up.
fn stored_name<'a>(parent: &str, name: &'a str) -> Cow<'a, str> {
    if parent == "/" && path::is_drive_segment(name) && name.as_bytes()[0].is_ascii_lowercase() {
        Cow::Owned(name.to_ascii_uppercase())
    } else {
        Cow::Borrowed(name)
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
) -> R<()> {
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

    let mut chunk: Vec<u64> = Vec::new();
    for e in entries {
        if !path::is_valid_name(&e.name) {
            continue;
        }
        if cur.tracking {
            chunk.push(name_hash(&stored_name(dir, &e.name)));
        }
        upsert_entry(ctx, dir, e)?;
    }
    if !chunk.is_empty() {
        cur.names.push(Arc::new(chunk));
    }

    if last {
        let finished = state.current.take().expect("set above");
        if finished.tracking {
            finish_listing(ctx, dir, dir_mtime_ms, &finished)?;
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
    finished: &InProgress,
) -> R<()> {
    let seen = finished.sorted_names();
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
    // Would this delete too much for one transaction? Count what is below
    // the folders that go (stopping once the budget is spent).
    let room = (TX_DELETE_BUDGET - ctx.removed).max(0);
    let mut needed = gone.len() as i64;
    if needed <= room {
        for (_, name, kind) in &gone {
            if *kind == KIND_DIR {
                needed += count_below(ctx.tx, ctx.nkey, &join_path(dir, name), room - needed + 1)?;
                if needed > room {
                    break;
                }
            }
        }
    }
    if needed > room {
        return Err(Abort::Heavy(Heavy::Gone {
            dir: dir.to_string(),
            seen,
        }));
    }
    for (id, name, kind) in gone {
        if kind == KIND_DIR {
            delete_below_unchecked(ctx, &join_path(dir, &name))?;
        }
        let n = ctx
            .tx
            .prepare_cached("DELETE FROM entries WHERE id = ?1")?
            .execute([id])? as i64;
        ctx.delta -= n;
        ctx.removed += n;
    }
    mark_listed(ctx, dir, dir_mtime_ms)?;
    Ok(())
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
fn upsert_entry(ctx: &mut Ctx<'_>, parent: &str, e: &IndexEntry) -> R<()> {
    if !path::is_valid_name(&e.name) {
        return Ok(());
    }
    let name = stored_name(parent, &e.name);
    let name: &str = &name;
    let kind = kind_code(e.kind);
    let flags =
        (if e.symlink { FLAG_SYMLINK } else { 0 }) | (if e.hidden { FLAG_HIDDEN } else { 0 });
    let size = e.size.min(i64::MAX as u64) as i64;
    let existing: Option<(i64, i64, i64, Option<i64>, i64)> = ctx
        .tx
        .prepare_cached(
            "SELECT id, kind, size, mtime, flags FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
        )?
        .query_row(params![ctx.nkey, parent, name], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let category = category_code(FileCategory::from_name(name, e.kind));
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
                    name,
                    ext_of(name),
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
            // A folder that became something else, or a symlink (never
            // followed, so nothing is below it): forget what was below it
            // and its listing mark. Checked first: it can need the chunked
            // deleter, which abandons this transaction.
            let loses_subtree = old_kind == KIND_DIR && (kind != KIND_DIR || e.symlink);
            if loses_subtree {
                delete_below(ctx, &join_path(parent, name))?;
            }
            ctx.tx
                .prepare_cached(
                    "UPDATE entries SET ext = ?2, kind = ?3, category = ?4, size = ?5, mtime = ?6, flags = ?7 \
                     WHERE id = ?1",
                )?
                .execute(params![
                    id,
                    ext_of(name),
                    kind,
                    category,
                    size,
                    e.mtime_ms,
                    flags
                ])?;
            if loses_subtree {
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

/// How many rows are below folder `dir`, counting at most `limit`.
fn count_below(tx: &Connection, nkey: i64, dir: &str, limit: i64) -> rusqlite::Result<i64> {
    let (d, lo, hi) = below_bounds(dir);
    tx.prepare_cached(&format!(
        "SELECT COUNT(*) FROM (SELECT 1 FROM entries WHERE nkey = ?1 AND {} LIMIT ?5)",
        below_sql(2)
    ))?
    .query_row(params![nkey, d, lo, hi, limit.max(0)], |r| r.get(0))
}

/// Deletes every row below folder `dir` (not `dir` itself), or hands the
/// work to the chunked deleter when it doesn't fit in this transaction.
fn delete_below(ctx: &mut Ctx<'_>, dir: &str) -> R<()> {
    let room = (TX_DELETE_BUDGET - ctx.removed).max(0);
    if count_below(ctx.tx, ctx.nkey, dir, room + 1)? > room {
        return Err(Abort::Heavy(Heavy::Subtree(dir.to_string())));
    }
    delete_below_unchecked(ctx, dir)?;
    Ok(())
}

/// [`delete_below`] for callers that already checked the budget.
fn delete_below_unchecked(ctx: &mut Ctx<'_>, dir: &str) -> rusqlite::Result<()> {
    let (d, lo, hi) = below_bounds(dir);
    let n = ctx
        .tx
        .prepare_cached(&format!(
            "DELETE FROM entries WHERE nkey = ?1 AND {}",
            below_sql(2)
        ))?
        .execute(params![ctx.nkey, d, lo, hi])? as i64;
    ctx.delta -= n;
    ctx.removed += n;
    Ok(())
}

/// `Clear`: delete everything below `dir`, keep `dir`, forget its listing.
fn clear_dir(ctx: &mut Ctx<'_>, dir: &str) -> R<()> {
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

// --- Chunked deletes ------------------------------------------------------

/// Does the work a rolled-back batch needs done in small transactions.
/// `Ok(false)` when the fence closed while it ran.
async fn prune(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
    fence: &Fence,
    heavy: Heavy,
) -> Result<bool, DbError> {
    let id = node_id.to_string();
    let Some(nkey) = store.read(move |c| node_key(c, &id, false)).await? else {
        return Ok(true);
    };
    match heavy {
        Heavy::Subtree(dir) => prune_subtree(store, counts, node_id, fence, nkey, &dir).await,
        Heavy::Gone { dir, seen } => {
            let d = dir.clone();
            let gone: Vec<(i64, String, i64)> = store
                .read(move |c| {
                    let mut stmt = c.prepare_cached(
                        "SELECT id, name, kind FROM entries WHERE nkey = ?1 AND parent = ?2",
                    )?;
                    let rows = stmt
                        .query_map(params![nkey, d], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                    let mut gone = Vec::new();
                    for row in rows {
                        let (id, name, kind): (i64, String, i64) = row?;
                        if seen.binary_search(&name_hash(&name)).is_err() {
                            gone.push((id, name, kind));
                        }
                    }
                    Ok(gone)
                })
                .await?;
            let gone = Arc::new(gone);
            let mut at = 0;
            while at < gone.len() {
                let (g, id, counts2, fence2, d) = (
                    gone.clone(),
                    node_id.to_string(),
                    counts.clone(),
                    fence.clone(),
                    dir.clone(),
                );
                let step = store
                    .write(move |c| {
                        if !fence2() {
                            return Ok(None);
                        }
                        let tx = c.transaction()?;
                        let (consumed, removed) = prune_step(&tx, nkey, &d, &g[at..])?;
                        tx.commit()?;
                        counts2.changed(&id, -removed);
                        counts2.inner.chunk_deletes.fetch_add(1, Ordering::Relaxed);
                        Ok(Some(consumed))
                    })
                    .await?;
                let Some(consumed) = step else {
                    return Ok(false);
                };
                at += consumed;
                tokio::task::yield_now().await;
            }
            Ok(true)
        }
    }
}

/// Deletes everything below `dir`, [`DELETE_CHUNK`] rows per transaction.
async fn prune_subtree(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
    fence: &Fence,
    nkey: i64,
    dir: &str,
) -> Result<bool, DbError> {
    loop {
        let (id, counts2, fence2, d) = (
            node_id.to_string(),
            counts.clone(),
            fence.clone(),
            dir.to_string(),
        );
        let n = store
            .write(move |c| {
                if !fence2() {
                    return Ok(None);
                }
                let tx = c.transaction()?;
                let n = delete_below_limited(&tx, nkey, &d, DELETE_CHUNK)?;
                tx.commit()?;
                counts2.changed(&id, -n);
                counts2.inner.chunk_deletes.fetch_add(1, Ordering::Relaxed);
                Ok(Some(n))
            })
            .await?;
        match n {
            None => return Ok(false),
            Some(n) if n < DELETE_CHUNK => return Ok(true),
            Some(_) => tokio::task::yield_now().await,
        }
    }
}

/// Deletes up to `limit` rows below `dir`; returns how many went.
fn delete_below_limited(
    tx: &Connection,
    nkey: i64,
    dir: &str,
    limit: i64,
) -> rusqlite::Result<i64> {
    let (d, lo, hi) = below_bounds(dir);
    let n = tx
        .prepare_cached(&format!(
            "DELETE FROM entries WHERE id IN \
             (SELECT id FROM entries WHERE nkey = ?1 AND {} LIMIT ?5)",
            below_sql(2)
        ))?
        .execute(params![nkey, d, lo, hi, limit])?;
    Ok(n as i64)
}

/// One bounded transaction of deleting the children `items` of folder
/// `parent` (a folder's own row goes after everything below it). Returns how
/// many items are completely gone and how many rows were deleted. Always
/// makes progress: at least one row goes, or `items` is empty.
fn prune_step(
    tx: &Connection,
    nkey: i64,
    parent: &str,
    items: &[(i64, String, i64)],
) -> rusqlite::Result<(usize, i64)> {
    let mut used = 0i64;
    let mut consumed = 0usize;
    for (id, name, kind) in items {
        let room = DELETE_CHUNK - used;
        if room <= 0 {
            break;
        }
        if *kind == KIND_DIR {
            let dir = join_path(parent, name);
            let below = count_below(tx, nkey, &dir, room + 1)?;
            if below + 1 > room {
                if used == 0 {
                    // Bigger than a chunk by itself: take a chunk of it and
                    // come back for the rest.
                    used += delete_below_limited(tx, nkey, &dir, DELETE_CHUNK)?;
                }
                break;
            }
            if below > 0 {
                used += delete_below_limited(tx, nkey, &dir, below)?;
            }
        }
        used += tx.execute("DELETE FROM entries WHERE id = ?1", [id])? as i64;
        consumed += 1;
    }
    Ok((consumed, used))
}

/// Deletes a node's index (all rows and the `index_nodes` row), in chunks so
/// that other writes (other nodes' batches) can interleave. The last chunk
/// and the `index_nodes` row go in one transaction.
pub async fn remove_node(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
) -> Result<(), DbError> {
    loop {
        let (id, counts2) = (node_id.to_string(), counts.clone());
        let done = store
            .write(move |c| {
                let tx = c.transaction()?;
                // Looked up on the writer, in every chunk: a batch that got
                // past the fence before the node was deleted may still be
                // committing its first rows (and the node's row) ahead of us.
                let Some(nkey) = node_key(&tx, &id, false)? else {
                    counts2.forget(&id);
                    return Ok(true);
                };
                let n = tx.execute(
                    "DELETE FROM entries WHERE id IN (SELECT id FROM entries WHERE nkey = ?1 LIMIT ?2)",
                    params![nkey, DELETE_CHUNK],
                )?;
                let done = (n as i64) < DELETE_CHUNK;
                if done {
                    tx.execute("DELETE FROM index_nodes WHERE nkey = ?1", [nkey])?;
                }
                tx.commit()?;
                if done {
                    counts2.forget(&id);
                } else {
                    counts2.changed(&id, -(n as i64));
                }
                Ok(done)
            })
            .await?;
        if done {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
}

/// The node ids in the index that no longer exist in the main database (an
/// interrupted [`remove_node`], or a batch that raced a node deletion). The
/// index's node list is read before the main database's, so a node enrolled
/// in between is never taken for an orphan.
pub async fn orphans(store: &IndexStore, db: &crate::db::Db) -> Result<Vec<String>, DbError> {
    let indexed: Vec<String> = store
        .read(|c| {
            let mut stmt = c.prepare("SELECT node_id FROM index_nodes")?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .await?;
    if indexed.is_empty() {
        return Ok(Vec::new());
    }
    let known: std::collections::HashSet<String> = db
        .call(|c| {
            let mut stmt = c.prepare("SELECT id FROM nodes")?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .await?;
    Ok(indexed
        .into_iter()
        .filter(|id| !known.contains(id))
        .collect())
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
/// counted). Fast after the first call; see the module docs. The counting
/// runs on a reader, never on the writer.
pub async fn entry_count(
    store: &IndexStore,
    counts: &EntryCounts,
    node_id: &str,
) -> Result<u64, DbError> {
    let mut last = 0;
    for _ in 0..4 {
        if let Some(n) = counts.get(node_id) {
            return Ok(n.max(0) as u64);
        }
        let version = counts.version(node_id);
        let id = node_id.to_string();
        let counted: Option<i64> = store
            .read(move |c| {
                let Some(nkey) = node_key(c, &id, false)? else {
                    return Ok(None);
                };
                c.query_row(
                    "SELECT COUNT(*) FROM entries WHERE nkey = ?1 AND parent != ''",
                    [nkey],
                    |r| r.get(0),
                )
                .map(Some)
            })
            .await?;
        let Some(n) = counted else {
            return Ok(0);
        };
        last = n;
        // Stored only when no write touched the node while we counted;
        // otherwise the number may be stale: count again.
        if counts.set_if_unchanged(node_id, version, n) {
            return Ok(n.max(0) as u64);
        }
    }
    // Ingest kept changing the node under us (a busy initial index): answer
    // with the latest count without keeping it.
    Ok(last.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::EntryKind;
    use std::time::Duration;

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

    fn many_files(prefix: &str, n: usize) -> Vec<IndexEntry> {
        (0..n)
            .map(|i| file(&format!("{prefix}{i}.txt"), 1))
            .collect()
    }

    async fn row_count(s: &IndexStore) -> i64 {
        s.read(|c| c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0)))
            .await
            .unwrap()
    }

    /// Rows other than the hidden root row.
    async fn entry_rows(s: &IndexStore) -> i64 {
        s.read(|c| {
            c.query_row("SELECT COUNT(*) FROM entries WHERE parent != ''", [], |r| {
                r.get(0)
            })
        })
        .await
        .unwrap()
    }

    async fn fts_count(s: &IndexStore) -> i64 {
        s.read(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM entries_fts WHERE entries_fts MATCH '\"txt\"'",
                [],
                |r| r.get(0),
            )
        })
        .await
        .unwrap()
    }

    /// Applies `listing` parts for one folder with `n` files, 100 per part.
    async fn fill(s: &IndexStore, counts: &EntryCounts, seq: u64, dir_path: &str, n: usize) {
        let mut st = ListingState::default();
        let parts = n.div_ceil(100);
        let mut changes = Vec::new();
        for p in 0..parts {
            changes.push(listing(
                dir_path,
                p as u32,
                p + 1 == parts,
                many_files(&format!("p{p}-"), 100),
            ));
        }
        let (st2, r) = apply_batch(
            s,
            counts,
            "n1",
            std::mem::take(&mut st),
            batch("e", seq, changes),
        )
        .await;
        drop(st2);
        r.unwrap();
    }

    #[tokio::test]
    async fn clearing_a_big_folder_deletes_in_chunks_then_moves_the_cursor() {
        let (_d, s, counts) = store().await;
        fill(&s, &counts, 1, "/big", 1500).await;
        assert_eq!(counts.chunk_deletes(), 0);
        assert!(row_count(&s).await > 1500);
        let b = batch(
            "e",
            2,
            vec![
                IndexChange::Upsert {
                    parent: "/".into(),
                    entry: file("marker.txt", 1),
                },
                IndexChange::Clear { dir: "/big".into() },
            ],
        );
        let (_st, r) = apply_batch(&s, &counts, "n1", ListingState::default(), b).await;
        assert_eq!(r.unwrap().status, ApplyStatus::Applied);
        assert!(
            counts.chunk_deletes() >= 3,
            "1500 rows at 400 per write: {}",
            counts.chunk_deletes()
        );
        // The batch's other effects and the cursor landed together.
        let rows = paths(&s).await;
        assert!(rows.contains(&"/marker.txt".to_string()));
        assert!(rows.contains(&"/big".to_string()));
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(cursor(&s, "n1").await.unwrap().map(|c| c.seq), Some(2));
        assert_eq!(
            fts_count(&s).await,
            1,
            "only marker.txt is left in the trigram index"
        );
        assert_eq!(
            entry_count(&s, &counts, "n1").await.unwrap() as i64,
            entry_rows(&s).await
        );
    }

    #[tokio::test]
    async fn removing_a_big_tree_and_relisting_without_it_are_chunked_too() {
        let (_d, s, counts) = store().await;
        // /a and /b each have three folders of 300 files.
        let mut changes = vec![listing(
            "/",
            0,
            true,
            vec![dir("a"), dir("b"), file("keep", 1)],
        )];
        for top in ["a", "b"] {
            changes.push(listing(
                &format!("/{top}"),
                0,
                true,
                vec![dir("x"), dir("y"), dir("z")],
            ));
            for sub in ["x", "y", "z"] {
                changes.push(listing(
                    &format!("/{top}/{sub}"),
                    0,
                    true,
                    many_files("f", 300),
                ));
            }
        }
        let (_st, r) = apply_batch(
            &s,
            &counts,
            "n1",
            ListingState::default(),
            batch("e", 1, changes),
        )
        .await;
        r.unwrap();
        let full = row_count(&s).await;
        assert!(full > 1800);

        // Remove one tree.
        let (_st, r) = apply_batch(
            &s,
            &counts,
            "n1",
            ListingState::default(),
            batch("e", 2, vec![IndexChange::Remove { path: "/a".into() }]),
        )
        .await;
        r.unwrap();
        assert!(counts.chunk_deletes() >= 2);
        assert!(!paths(&s).await.iter().any(|p| p.starts_with("/a")));
        assert_eq!(row_count(&s).await, full - 904, "/a, x y z and 900 files");

        // Relist the root without "b": the finished listing deletes it.
        let before = counts.chunk_deletes();
        let (_st, r) = apply_batch(
            &s,
            &counts,
            "n1",
            ListingState::default(),
            batch("e", 3, vec![listing("/", 0, true, vec![file("keep", 1)])]),
        )
        .await;
        r.unwrap();
        assert!(counts.chunk_deletes() > before);
        assert_eq!(paths(&s).await, ["/", "/keep"]);
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), 1);
        assert_eq!(cursor(&s, "n1").await.unwrap().map(|c| c.seq), Some(3));
        assert_eq!(fts_count(&s).await, 0);
    }

    #[tokio::test]
    async fn a_folder_replaced_by_a_symlink_loses_its_subtree() {
        let (_d, s, counts) = store().await;
        let b = batch(
            "e",
            1,
            vec![
                listing("/", 0, true, vec![dir("d"), dir("e")]),
                listing("/d", 0, true, vec![file("x", 1), dir("sub")]),
                listing("/d/sub", 0, true, vec![file("y", 1)]),
                listing("/e", 0, true, vec![file("z", 1)]),
            ],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        // "d" is now a symlink to a folder (a dir entry carrying the flag).
        let mut link = dir("d");
        link.symlink = true;
        let b = batch(
            "e",
            2,
            vec![IndexChange::Upsert {
                parent: "/".into(),
                entry: link,
            }],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        assert_eq!(paths(&s).await, ["/", "/d", "/e", "/e/z"]);
        let (listed, mtime, flags): (i64, Option<i64>, i64) = s
            .read(|c| {
                c.query_row(
                    "SELECT listed, listed_mtime, flags FROM entries WHERE parent = '/' AND name = 'd'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!((listed, mtime, flags), (0, None, 1));
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), 3);
    }

    #[tokio::test]
    async fn drive_names_under_the_root_are_stored_in_upper_case() {
        let (_d, s, counts) = store().await;
        let b = batch(
            "e",
            1,
            vec![
                listing("/", 0, true, vec![dir("c:"), dir("D:"), file("notes", 1)]),
                listing("/c:", 0, true, vec![file("a", 1)]),
            ],
        );
        let mut st = ListingState::default();
        let (st1, r) = apply_batch(&s, &counts, "n1", std::mem::take(&mut st), b).await;
        r.unwrap();
        assert_eq!(paths(&s).await, ["/", "/C:", "/C:/a", "/D:", "/notes"]);
        // Listing again with the lower-case spelling doesn't delete the row
        // (the names seen must match the stored ones) or duplicate it.
        let b = batch(
            "e",
            2,
            vec![
                listing("/", 0, true, vec![dir("c:"), dir("d:"), file("notes", 1)]),
                IndexChange::Upsert {
                    parent: "/".into(),
                    entry: dir("e:"),
                },
            ],
        );
        let (_st, r) = apply_batch(&s, &counts, "n1", st1, b).await;
        r.unwrap();
        assert_eq!(
            paths(&s).await,
            ["/", "/C:", "/C:/a", "/D:", "/E:", "/notes"]
        );
        // Only the top level is normalized.
        let b = batch(
            "e",
            3,
            vec![IndexChange::Upsert {
                parent: "/x".into(),
                entry: file("q:", 1),
            }],
        );
        apply_batch(&s, &counts, "n1", ListingState::default(), b)
            .await
            .1
            .unwrap();
        assert!(paths(&s).await.contains(&"/x/q:".to_string()));
    }

    #[tokio::test]
    async fn fenced_batches_write_nothing() {
        let (_d, s, counts) = store().await;
        let closed: Fence = Arc::new(|| false);
        let b = batch("e", 1, vec![listing("/", 0, true, vec![file("a", 1)])]);
        let (_st, r) = apply_fenced(&s, &counts, "n1", &closed, ListingState::default(), b).await;
        assert_eq!(r.unwrap().status, ApplyStatus::Fenced);
        assert_eq!(row_count(&s).await, 0);
        assert_eq!(cursor(&s, "n1").await.unwrap(), None);
        let nodes: i64 = s
            .read(|c| c.query_row("SELECT COUNT(*) FROM index_nodes", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(nodes, 0, "no index_nodes row is created for a fenced node");
    }

    #[tokio::test]
    async fn the_fence_also_stops_a_prune_half_way() {
        let (_d, s, counts) = store().await;
        fill(&s, &counts, 1, "/big", 1500).await;
        let rows = row_count(&s).await;
        // Open for the first checks, closed after two writes.
        let polls = Arc::new(AtomicU64::new(0));
        let fence: Fence = {
            let polls = polls.clone();
            Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) < 3)
        };
        let b = batch("e", 2, vec![IndexChange::Clear { dir: "/big".into() }]);
        let (_st, r) = apply_fenced(&s, &counts, "n1", &fence, ListingState::default(), b).await;
        assert_eq!(r.unwrap().status, ApplyStatus::Fenced);
        let left = row_count(&s).await;
        assert!(left < rows && left > 2, "partly pruned: {left} of {rows}");
        assert_eq!(cursor(&s, "n1").await.unwrap().map(|c| c.seq), Some(1));
    }

    #[tokio::test]
    async fn entry_count_never_waits_for_the_writer() {
        let (_d, s, counts) = store().await;
        fill(&s, &counts, 1, "/big", 300).await;
        // A hub restart forgets the counts.
        let counts = EntryCounts::new();
        // Keep the writer busy for a while.
        let s2 = s.clone();
        let hold = tokio::spawn(async move {
            s2.write(|_| {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                Ok(())
            })
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        let n = entry_count(&s, &counts, "n1").await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1000),
            "counting waited for the writer"
        );
        assert_eq!(n, 300 + 1, "the files and /big itself");
        hold.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn counts_stay_exact_while_ingest_runs() {
        let (_d, s, counts) = store().await;
        fill(&s, &counts, 1, "/big", 200).await;
        let counts = EntryCounts::new(); // as after a restart
        let writer = {
            let (s, counts) = (s.clone(), counts.clone());
            tokio::spawn(async move {
                let mut st = ListingState::default();
                for seq in 2..40u64 {
                    let b = batch(
                        "e",
                        seq,
                        vec![listing(
                            &format!("/more/d{seq}"),
                            0,
                            true,
                            many_files("n", 50),
                        )],
                    );
                    let (st2, r) = apply_batch(&s, &counts, "n1", st, b).await;
                    st = st2;
                    r.unwrap();
                }
            })
        };
        let mut seen = Vec::new();
        for _ in 0..10 {
            seen.push(entry_count(&s, &counts, "n1").await.unwrap());
            tokio::task::yield_now().await;
        }
        writer.await.unwrap();
        let actual = entry_rows(&s).await as u64;
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), actual);
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    }

    #[tokio::test]
    async fn removing_a_node_takes_its_cursor_row_with_the_last_chunk() {
        let (_d, s, counts) = store().await;
        fill(&s, &counts, 1, "/big", 1000).await;
        remove_node(&s, &counts, "n1").await.unwrap();
        assert_eq!(row_count(&s).await, 0);
        assert_eq!(cursor(&s, "n1").await.unwrap(), None);
        assert_eq!(entry_count(&s, &counts, "n1").await.unwrap(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn removing_a_node_waits_for_a_first_batch_already_in_the_writer_queue() {
        let (_d, s, counts) = store().await;
        // The writer is busy; the node's first batch (which creates its row)
        // queues behind it, and the removal behind that.
        let hold = {
            let s = s.clone();
            tokio::spawn(async move {
                s.write(|_| {
                    std::thread::sleep(Duration::from_millis(300));
                    Ok(())
                })
                .await
                .unwrap();
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let first = {
            let (s, counts) = (s.clone(), counts.clone());
            tokio::spawn(async move {
                apply_batch(
                    &s,
                    &counts,
                    "n1",
                    ListingState::default(),
                    batch("e", 1, vec![listing("/", 0, true, many_files("f", 10))]),
                )
                .await
                .1
                .unwrap();
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        remove_node(&s, &counts, "n1").await.unwrap();
        hold.await.unwrap();
        first.await.unwrap();
        assert_eq!(row_count(&s).await, 0, "no orphaned rows");
        assert_eq!(cursor(&s, "n1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_reconcile_flag_lives_on_the_node_row() {
        let (_d, s, counts) = store().await;
        let fence = open_fence();
        // No row yet: nothing is created.
        set_reconcile_pending(&s, "n1", &fence, true).await.unwrap();
        assert!(!reconcile_pending(&s, "n1").await.unwrap());
        assert_eq!(cursor(&s, "n1").await.unwrap(), None);
        fill(&s, &counts, 1, "/a", 10).await;
        set_reconcile_pending(&s, "n1", &fence, true).await.unwrap();
        assert!(reconcile_pending(&s, "n1").await.unwrap());
        // A closed fence writes nothing.
        let closed: Fence = Arc::new(|| false);
        set_reconcile_pending(&s, "n1", &closed, false)
            .await
            .unwrap();
        assert!(reconcile_pending(&s, "n1").await.unwrap());
        set_reconcile_pending(&s, "n1", &fence, false)
            .await
            .unwrap();
        assert!(!reconcile_pending(&s, "n1").await.unwrap());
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
