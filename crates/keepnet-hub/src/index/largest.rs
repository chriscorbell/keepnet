//! The largest files across the index, for the Storage page
//! (`GET /api/v1/storage/largest`).
//!
//! Files only (`kind = 0`), biggest first; ties go to the higher row id, so
//! the order is total and stable while the index doesn't change. Pages use a
//! keyset cursor over `(size, id)`: a page is one index range scan, however
//! deep it is. Each node is read on its own (`nkey` first in
//! [`LARGEST_SCHEMA`]'s index) and the sorted streams are merged here, so
//! the query never sorts.
//!
//! With `exclude_hidden` the walk checks every row it reads with the same
//! rule as search's `exclude_hidden` ([`is_hidden`], below each node's index
//! roots), so a node whose biggest files are mostly hidden reads more rows
//! before it fills a page (about a microsecond per row: see
//! `docs/performance.md`). That walk has a time budget ([`DEFAULT_BUDGET`]);
//! when it runs out, the page holds what was found so far and `next_cursor`
//! points just past the last row looked at. A page can therefore hold fewer
//! than `limit` files (even none) while `next_cursor` is set: keep following
//! it. Without `exclude_hidden` a page never ends early.

use super::search::{SearchNode, hidden_roots, is_hidden};
use super::store::{ENTRY_COLS, IndexStore, KIND_FILE, row_to_entry};
use crate::db::DbError;
use keepnet_proto::api::{LargestFile, LargestFilesResponse};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Extra schema for the largest-files query, created with
/// `CREATE INDEX IF NOT EXISTS` every time `index.db` is opened, after the
/// versioned schema. It is additive on purpose: it adds no table and changes
/// no row, so an index built by an earlier release just gains it (one pass
/// over the files at the first start) instead of being deleted and walked
/// again by every agent, which a [`super::store::SCHEMA_VERSION`] bump would
/// do. A new database gets it the same way.
///
/// `entries_largest` is partial (files only, so folders add nothing to it),
/// starts with `nkey` (a node's files are one range, and the per-node merge
/// needs no sort) and ends with the sort key, so a page is a range scan that
/// stops after `LIMIT` rows.
pub const LARGEST_SCHEMA: &str = "
CREATE INDEX IF NOT EXISTS entries_largest ON entries(nkey, size DESC, id DESC) WHERE kind = 0;
";

/// How long the `exclude_hidden` walks of one request may read in all (each
/// node gets an equal share). Real indexes finish in a few milliseconds; this
/// only stops an index whose biggest files are nearly all hidden from tying
/// up an index reader for seconds.
pub const DEFAULT_BUDGET: Duration = Duration::from_millis(1500);
/// Rows an `exclude_hidden` walk reads between looks at the clock.
pub const CHECK_EVERY: usize = 256;

/// The cursor of a page: the sort key of its last row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
    pub size: i64,
    pub id: i64,
}

/// Version tag, so a future cursor format can't be mistaken for this one.
const CURSOR_TAG: &str = "s1";

impl Cursor {
    pub fn encode(self) -> String {
        format!("{CURSOR_TAG}.{}.{}", self.size, self.id)
    }

    /// `None` when `s` is not a cursor this module wrote.
    pub fn decode(s: &str) -> Option<Cursor> {
        let mut parts = s.split('.');
        if parts.next()? != CURSOR_TAG {
            return None;
        }
        let size: i64 = parts.next()?.parse().ok()?;
        let id: i64 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || size < 0 || id < 0 {
            return None;
        }
        Some(Cursor { size, id })
    }
}

/// One page request.
#[derive(Debug, Clone)]
pub struct LargestRequest {
    /// The nodes to list (already narrowed to the one asked for, if any).
    pub nodes: Vec<SearchNode>,
    /// Already clamped, at least 1.
    pub limit: usize,
    pub after: Option<Cursor>,
    pub exclude_hidden: bool,
    /// Time for the hidden-file walks, [`DEFAULT_BUDGET`] in the hub.
    pub budget: Duration,
}

/// The page for `req`. Nodes with no rows in the index are skipped.
pub async fn largest(
    index: &IndexStore,
    req: LargestRequest,
) -> Result<LargestFilesResponse, DbError> {
    index.read(move |c| page(c, &req)).await
}

/// One row of a node's stream, before the merge.
struct Row {
    key: Cursor,
    node: usize,
    entry: keepnet_proto::FileEntry,
}

/// What reading one node gave.
struct Walk {
    rows: Vec<Row>,
    /// Set when the walk ran out of time: the last row looked at. Everything
    /// of this node after it (smaller keys) is unread.
    cut_at: Option<Cursor>,
}

fn page(c: &Connection, req: &LargestRequest) -> rusqlite::Result<LargestFilesResponse> {
    let nkeys = node_keys(c)?;
    // One more row than a page tells whether there is a next page.
    let want = req.limit + 1;
    let started = Instant::now();
    let present: Vec<(usize, i64)> = req
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| nkeys.get(&n.id).map(|k| (i, *k)))
        .collect();
    let mut rows: Vec<Row> = Vec::new();
    let mut cut: Option<Cursor> = None;
    for (turn, (i, nkey)) in present.iter().enumerate() {
        // Each node gets an equal share of the budget, counted from the start.
        let deadline = started + req.budget.mul_f64((turn + 1) as f64 / present.len() as f64);
        let walk = node_rows(c, req, *i, *nkey, &req.nodes[*i], want, deadline)?;
        rows.extend(walk.rows);
        // The page may only hold rows no unread row can precede: those at or
        // before the earliest place any walk stopped.
        if let Some(at) = walk.cut_at {
            cut = Some(cut.map_or(at, |c: Cursor| c.max(at)));
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.key));
    if let Some(at) = cut {
        rows.retain(|r| r.key >= at);
    }
    let more_rows = rows.len() > req.limit;
    rows.truncate(req.limit);
    let next_cursor = if more_rows {
        rows.last().map(|r| r.key)
    } else {
        cut
    }
    .map(Cursor::encode);
    let items = rows
        .into_iter()
        .map(|r| {
            let node = &req.nodes[r.node];
            LargestFile {
                node: node.name.clone(),
                online: node.online,
                entry: r.entry,
            }
        })
        .collect();
    Ok(LargestFilesResponse { items, next_cursor })
}

/// `nkey` by node id, for the nodes the index has rows for.
fn node_keys(c: &Connection) -> rusqlite::Result<HashMap<String, i64>> {
    let mut stmt = c.prepare("SELECT node_id, nkey FROM index_nodes")?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The SQL for one node's walk, in index order, stopping after `?2` rows
/// (`-1`: never, for the walks that check every row themselves).
fn walk_sql(with_cursor: bool) -> String {
    // `size <= ?3` is redundant with the next condition but is what lets
    // SQLite start the range scan at the cursor instead of at the biggest file.
    let after = if with_cursor {
        " AND e.size <= ?3 AND (e.size < ?3 OR e.id < ?4)"
    } else {
        ""
    };
    format!(
        // INDEXED BY pins the plan: with statistics in the file (a manual
        // ANALYZE, a future `PRAGMA optimize`) SQLite could otherwise pick
        // entries_loc and sort every file of the node on each page.
        "SELECT e.id, {cols} FROM entries e INDEXED BY entries_largest \
         WHERE e.nkey = ?1 AND e.kind = {KIND_FILE}{after} \
         ORDER BY e.size DESC, e.id DESC LIMIT ?2",
        cols = ENTRY_COLS
            .split(", ")
            .map(|col| format!("e.{col}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// Columns of a walk row: `id` first, then [`ENTRY_COLS`].
const COL_PARENT: usize = 1;
const COL_NAME: usize = 2;
const COL_FLAGS: usize = 7;

/// The first `want` files of one node after the cursor, biggest first,
/// reading no later than `deadline` when hidden files are left out.
fn node_rows(
    c: &Connection,
    req: &LargestRequest,
    node_idx: usize,
    nkey: i64,
    node: &SearchNode,
    want: usize,
    deadline: Instant,
) -> rusqlite::Result<Walk> {
    let mut stmt = c.prepare_cached(&walk_sql(req.after.is_some()))?;
    let sql_limit = if req.exclude_hidden { -1 } else { want as i64 };
    let mut rows = match req.after {
        Some(a) => stmt.query(params![nkey, sql_limit, a.size, a.id])?,
        None => stmt.query(params![nkey, sql_limit])?,
    };
    let roots: HashMap<i64, Vec<String>> = if req.exclude_hidden {
        let rs = hidden_roots(node);
        if rs.is_empty() {
            HashMap::new()
        } else {
            HashMap::from([(nkey, rs)])
        }
    } else {
        HashMap::new()
    };
    let mut walk = Walk {
        rows: Vec::new(),
        cut_at: None,
    };
    let mut looked_at = 0usize;
    while let Some(r) = rows.next()? {
        let key = Cursor {
            size: r.get(5)?,
            id: r.get(0)?,
        };
        looked_at += 1;
        let hidden = req.exclude_hidden
            && is_hidden(
                &roots,
                nkey,
                r.get(COL_FLAGS)?,
                r.get_ref(COL_NAME)?.as_str()?,
                r.get_ref(COL_PARENT)?.as_str()?,
            );
        if !hidden {
            walk.rows.push(Row {
                key,
                node: node_idx,
                entry: row_to_entry(r, 1)?,
            });
            if walk.rows.len() >= want {
                break;
            }
        }
        if req.exclude_hidden && looked_at.is_multiple_of(CHECK_EVERY) && Instant::now() >= deadline
        {
            walk.cut_at = Some(key);
            break;
        }
    }
    Ok(walk)
}

/// The query plan of a node's page, for tests and the benchmark.
pub fn explain(c: &Connection, nkey: i64, with_cursor: bool) -> rusqlite::Result<String> {
    let sql = format!("EXPLAIN QUERY PLAN {}", walk_sql(with_cursor));
    let mut stmt = c.prepare(&sql)?;
    let args: Vec<i64> = (0..stmt.parameter_count())
        .map(|i| if i == 0 { nkey } else { 50 })
        .collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
    let mut plan = Vec::new();
    while let Some(r) = rows.next()? {
        plan.push(r.get::<_, String>(3)?);
    }
    Ok(plan.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_reject_junk() {
        let c = Cursor {
            size: 1_234_567_890_123,
            id: 42,
        };
        assert_eq!(Cursor::decode(&c.encode()), Some(c));
        for bad in [
            "", "s1", "s1.1", "s1.1.2.3", "s2.1.2", "s1.-1.2", "s1.1.-2", "s1.a.2", "1.2", "s1..",
        ] {
            assert_eq!(Cursor::decode(bad), None, "{bad:?}");
        }
    }
}
