//! Search over the index (`GET /api/v1/search`).
//!
//! # Semantics
//!
//! The query is split on whitespace into terms (lower-cased, Latin
//! diacritics stripped, see [`fold`]). Every term must occur in an entry's
//! path (`parent || '/' || name`). Results are ranked by class, then newest
//! first (`mtime` descending, entries without one last, ties by row id):
//!
//! 1. **exact**: the name equals the whole query (case-insensitive)
//! 2. **prefix**: the name starts with the whole query
//! 3. **substring**: the name contains every term
//! 4. **path**: some terms occur only in folders above the entry
//!
//! Terms of one or two characters can't use the trigram index. When every
//! term is that short only classes 1 and 2 are searched (and the response
//! carries a note). Mixed queries search with the long terms and check the
//! short ones on the candidates.
//!
//! # How it stays fast
//!
//! Classes are fetched in rank order and the search stops as soon as
//! `limit + 1` hits are found. Exact matches come from the name index.
//! Prefix matches (a range of it) and the text classes (substring and path,
//! one trigram query for both: every entry whose name or folders contain all
//! long terms, classed in Rust by whether the name alone has every term) have
//! the same problem: the newest hits are wanted, but an index can't be read
//! "newest first" and "contains this word" at once. Each first asks its index
//! how many candidates there are (a capped count) and picks a plan:
//!
//! 1. **sorted**: up to `T` candidates (`sqrt(rows * limit)`, a few thousand
//!    to 25,000): fetch them all, sort by mtime. Exact.
//! 2. **walk**: more candidates means the term is common, so walking entries
//!    newest-first and testing each one finds `limit` hits after few rows
//!    (about `limit * rows / candidates`). The walk gives up after `T` rows.
//!    Exact when it finishes.
//! 3. **sample**: when a walk gives up (the matches are mostly old, or other
//!    conditions make them rare), sort the first `T` candidates in index
//!    order. Every hit is a real match, but newer ones may be missing: the
//!    response says so in `note`.
//!
//! The worst case per query is a few times `T` row reads (about 50 ms at 5M
//! entries). A walk also stops at [`SCAN_BUDGET`] (a filter-only query with a
//! very rare filter) and says so.
//!
//! Plans 1 and 2 return identical results: the tests run each query both
//! ways against a brute-force model. The name index folds ASCII case only;
//! the trigram index and the Rust checks also fold diacritics.

use super::store::{ENTRY_COLS, IndexStore, category_code, row_to_entry};
use crate::db::DbError;
use keepnet_proto::FileCategory;
use keepnet_proto::api::{
    MatchKind, SEARCH_DEFAULT_LIMIT, SEARCH_MAX_LIMIT, SEARCH_MAX_QUERY_CHARS, SearchHit,
    SearchQuery, SearchResponse,
};
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Extra schema for search (indexes), run after the base schema when
/// `index.db` is created. Owned by the search engine. Changing it means
/// bumping [`super::store::SCHEMA_VERSION`].
///
/// - `entries_name`: exact (equality) and prefix (range) lookups, newest first
///   within one name.
/// - `entries_mtime`: newest-first walks, for common terms and filter-only
///   queries (also serves a modified-time range).
pub const SEARCH_SCHEMA: &str = "
CREATE INDEX entries_name ON entries(name COLLATE NOCASE, mtime DESC);
CREATE INDEX entries_mtime ON entries(mtime DESC);
";

/// How long a newest-first walk may run before it gives up.
pub const SCAN_BUDGET: Duration = Duration::from_millis(750);

/// Shown when every term is too short for the substring index.
pub const SHORT_NOTE: &str = "Short searches only match the start of a name. Type at least 3 characters to search inside names and folders.";
/// Shown when a walk ran out of time.
pub const BUDGET_NOTE: &str =
    "The search ran out of time before finishing. Type more or add a filter to narrow it.";
/// Shown when matches were ranked from a sample.
pub const SAMPLE_NOTE: &str = "That matches a lot of files, so the newest may be missing. Type more or add a filter to narrow it.";

/// A node the search may return results from (from the main database).
#[derive(Debug, Clone)]
pub struct SearchNode {
    pub id: String,
    pub name: String,
    pub online: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// The query is not acceptable (`invalid_request`).
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Test and benchmark knobs. The default is what the hub uses.
#[derive(Debug, Clone, Default)]
pub struct Tuning {
    /// Always walk newest-first (no visit budget) instead of sorting.
    pub force_scan: bool,
    /// Always use the sorted plan (never walk or sample).
    pub force_sorted: bool,
    /// Overrides the candidate count `T` that separates the plans.
    pub threshold: Option<usize>,
    /// Overrides [`SCAN_BUDGET`].
    pub scan_budget: Option<Duration>,
}

/// Lower-cases and strips common Latin diacritics, like the trigram index
/// does (`remove_diacritics 1`), so Rust-side checks agree with it.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else {
            for l in c.to_lowercase() {
                out.push(strip_diacritic(l));
            }
        }
    }
    out
}

fn strip_diacritic(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

fn is_short(term: &str) -> bool {
    term.chars().count() < 3
}

/// What a query asks for, normalized.
#[derive(Debug)]
struct Plan {
    /// Trimmed, whitespace collapsed (as shown in the response).
    q: String,
    q_fold: String,
    /// Folded terms, unique, in order.
    terms: Vec<String>,
    /// Phrases for the trigram index (3+ characters, no `/`).
    fts: Vec<String>,
    /// Some term contains `/`: names can't match, only paths.
    slash: bool,
    limit: usize,
}

impl Plan {
    fn new(q: &SearchQuery) -> Result<Plan, String> {
        validate(q)?;
        let words: Vec<&str> =
            q.q.split(|c: char| c.is_whitespace() || c.is_control())
                .filter(|w| !w.is_empty())
                .collect();
        let text = words.join(" ");
        let mut terms: Vec<String> = Vec::new();
        for w in &words {
            let t = fold(w);
            if !terms.contains(&t) {
                terms.push(t);
            }
        }
        let mut fts: Vec<String> = Vec::new();
        for t in &terms {
            for seg in t.split('/') {
                if !is_short(seg) && !fts.iter().any(|f| f == seg) {
                    fts.push(seg.to_string());
                }
            }
        }
        Ok(Plan {
            q_fold: fold(&text),
            q: text,
            slash: terms.iter().any(|t| t.contains('/')),
            terms,
            fts,
            limit: q.limit.unwrap_or(SEARCH_DEFAULT_LIMIT) as usize,
        })
    }
}

/// Checks a query without running it. The message is fit to show the user.
pub fn validate(q: &SearchQuery) -> Result<(), String> {
    if q.q.chars().count() > SEARCH_MAX_QUERY_CHARS {
        return Err(format!(
            "query is too long (at most {SEARCH_MAX_QUERY_CHARS} characters)"
        ));
    }
    if q.kind.contains(&FileCategory::Unknown) {
        return Err("unknown kind".into());
    }
    if let Some(limit) = q.limit
        && !(1..=SEARCH_MAX_LIMIT).contains(&limit)
    {
        return Err(format!("limit must be between 1 and {SEARCH_MAX_LIMIT}"));
    }
    if let (Some(a), Some(b)) = (q.min_size, q.max_size)
        && a > b
    {
        return Err("min_size is larger than max_size".into());
    }
    if let (Some(a), Some(b)) = (q.modified_after, q.modified_before)
        && a > b
    {
        return Err("modified_after is later than modified_before".into());
    }
    let has_terms =
        q.q.split(|c: char| c.is_whitespace() || c.is_control())
            .any(|w| !w.is_empty());
    let has_filter = !q.node.is_empty()
        || !q.kind.is_empty()
        || q.min_size.is_some()
        || q.max_size.is_some()
        || q.modified_after.is_some()
        || q.modified_before.is_some();
    if !has_terms && !has_filter {
        return Err("enter something to search for, or set a filter".into());
    }
    Ok(())
}

/// Runs a search. `nodes` are the nodes that exist in the main database;
/// index rows of any other node are ignored.
pub async fn search(
    index: &IndexStore,
    nodes: &[SearchNode],
    query: &SearchQuery,
) -> Result<SearchResponse, SearchError> {
    search_with(index, nodes, query, Tuning::default()).await
}

/// [`search`] with explicit [`Tuning`].
pub async fn search_with(
    index: &IndexStore,
    nodes: &[SearchNode],
    query: &SearchQuery,
    tuning: Tuning,
) -> Result<SearchResponse, SearchError> {
    let started = Instant::now();
    let plan = Plan::new(query).map_err(SearchError::Invalid)?;
    let nodes = nodes.to_vec();
    let query = query.clone();
    let mut resp = index
        .read(move |conn| run(conn, &plan, &nodes, &query, &tuning, started))
        .await?;
    resp.took_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    Ok(resp)
}

/// Filters, as SQL text (alias `e`; all values are integers) and as values
/// for checking rows in Rust (a newest-first walk counts every row it reads,
/// so it can't leave the row filters to SQL).
struct Filters {
    /// Every filter.
    sql: String,
    /// Only the modified-time range, which the `mtime` index serves.
    mtime_sql: String,
    nkeys: Option<Vec<i64>>,
    categories: Option<Vec<i64>>,
    min_size: Option<i64>,
    max_size: Option<i64>,
}

impl Filters {
    fn new(q: &SearchQuery, nkeys: Option<&[i64]>) -> Filters {
        let clamp = |v: u64| v.min(i64::MAX as u64) as i64;
        let mut f = Filters {
            sql: String::new(),
            mtime_sql: String::new(),
            nkeys: nkeys.map(<[i64]>::to_vec),
            categories: None,
            min_size: q.min_size.map(clamp),
            max_size: q.max_size.map(clamp),
        };
        if !q.kind.is_empty() {
            let mut codes: Vec<i64> = q.kind.iter().map(|k| category_code(*k)).collect();
            codes.sort_unstable();
            codes.dedup();
            f.categories = Some(codes);
        }
        let list = |v: &[i64]| {
            v.iter()
                .map(|k| k.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        if let Some(keys) = &f.nkeys {
            f.sql.push_str(&format!(" AND e.nkey IN ({})", list(keys)));
        }
        if let Some(codes) = &f.categories {
            f.sql
                .push_str(&format!(" AND e.category IN ({})", list(codes)));
        }
        if let Some(v) = f.min_size {
            f.sql.push_str(&format!(" AND e.size >= {v}"));
        }
        if let Some(v) = f.max_size {
            f.sql.push_str(&format!(" AND e.size <= {v}"));
        }
        if let Some(v) = q.modified_after {
            f.mtime_sql.push_str(&format!(" AND e.mtime >= {v}"));
        }
        if let Some(v) = q.modified_before {
            f.mtime_sql.push_str(&format!(" AND e.mtime <= {v}"));
        }
        f.sql.push_str(&f.mtime_sql.clone());
        f
    }

    /// The row filters (everything but the time range).
    fn row_ok(&self, nkey: i64, category: i64, size: i64) -> bool {
        self.nkeys.as_ref().is_none_or(|k| k.contains(&nkey))
            && self
                .categories
                .as_ref()
                .is_none_or(|c| c.contains(&category))
            && self.min_size.is_none_or(|m| size >= m)
            && self.max_size.is_none_or(|m| size <= m)
    }
}

fn run(
    conn: &Connection,
    plan: &Plan,
    nodes: &[SearchNode],
    query: &SearchQuery,
    tuning: &Tuning,
    started: Instant,
) -> rusqlite::Result<SearchResponse> {
    // nkey -> node, for nodes that exist.
    let mut known: HashMap<i64, &SearchNode> = HashMap::new();
    let mut indexed = 0usize;
    {
        let by_id: HashMap<&str, &SearchNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut stmt = conn.prepare_cached("SELECT nkey, node_id FROM index_nodes")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            indexed += 1;
            let nkey: i64 = r.get(0)?;
            let id: String = r.get(1)?;
            if let Some(n) = by_id.get(id.as_str()) {
                known.insert(nkey, n);
            }
        }
    }
    let empty = |note: Option<String>| SearchResponse {
        q: plan.q.clone(),
        hits: Vec::new(),
        truncated: false,
        took_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        note,
    };
    // Restrict by node only when needed: a node filter, or index rows of
    // nodes that no longer exist.
    let mut keys: Vec<i64> = if query.node.is_empty() {
        known.keys().copied().collect()
    } else {
        known
            .iter()
            .filter(|(_, n)| query.node.contains(&n.name))
            .map(|(k, _)| *k)
            .collect()
    };
    keys.sort_unstable();
    let restrict = !query.node.is_empty() || known.len() < indexed;
    if keys.is_empty() && restrict {
        return Ok(empty(None));
    }
    let filters = Filters::new(query, restrict.then_some(keys.as_slice()));

    let n_rows: i64 =
        conn.query_row("SELECT COALESCE(MAX(id), 0) FROM entries", [], |r| r.get(0))?;
    let need = plan.limit + 1;
    // Balance point of the two plans (see the module docs).
    let threshold = tuning.threshold.unwrap_or_else(|| {
        (((n_rows.max(1) as f64) * need as f64).sqrt() as usize).clamp(1500, 25_000)
    });
    let mut ctx = Ctx {
        conn,
        plan,
        filters,
        need,
        threshold,
        tuning,
        deadline: started + tuning.scan_budget.unwrap_or(SCAN_BUDGET),
        seen: HashSet::new(),
        out: Vec::new(),
        out_of_time: false,
        sampled: false,
    };

    let mut notes: Vec<&str> = Vec::new();
    if plan.terms.is_empty() {
        ctx.run_filter_only()?;
    } else if plan.fts.is_empty() {
        // Every term is too short for the trigram index.
        notes.push(SHORT_NOTE);
        if !plan.slash {
            ctx.run_exact()?;
            ctx.run_prefix()?;
        }
    } else {
        if !plan.slash {
            ctx.run_exact()?;
            ctx.run_prefix()?;
        }
        ctx.run_text()?;
    }
    if ctx.out_of_time {
        notes.push(BUDGET_NOTE);
    } else if ctx.sampled {
        notes.push(SAMPLE_NOTE);
    }
    let note = (!notes.is_empty()).then(|| notes.join(" "));

    let mut hits = Vec::with_capacity(ctx.out.len());
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT nkey, {ENTRY_COLS} FROM entries WHERE id = ?1"
    ))?;
    for (id, kind) in &ctx.out {
        let found = stmt.query_row([id], |r| {
            let nkey: i64 = r.get(0)?;
            Ok((nkey, row_to_entry(r, 1)?))
        });
        let (nkey, entry) = match found {
            Ok(v) => v,
            // Deleted between the id lookup and now (can't happen in one
            // read transaction, but cheap to be safe about).
            Err(rusqlite::Error::QueryReturnedNoRows) => continue,
            Err(e) => return Err(e),
        };
        let Some(node) = known.get(&nkey) else {
            continue;
        };
        hits.push(SearchHit {
            node: node.name.clone(),
            online: node.online,
            entry,
            matched: *kind,
        });
    }
    let truncated = hits.len() > plan.limit;
    hits.truncate(plan.limit);
    Ok(SearchResponse {
        q: plan.q.clone(),
        hits,
        truncated,
        took_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        note,
    })
}

struct Ctx<'a> {
    conn: &'a Connection,
    plan: &'a Plan,
    filters: Filters,
    /// `limit + 1`: one extra hit tells whether more exist.
    need: usize,
    /// Candidate count above which a class walks newest-first instead.
    threshold: usize,
    tuning: &'a Tuning,
    deadline: Instant,
    seen: HashSet<i64>,
    out: Vec<(i64, MatchKind)>,
    out_of_time: bool,
    /// Some class ranked a sample of its candidates, not all of them.
    sampled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    /// Fetch every candidate and sort.
    Sorted,
    /// Walk newest-first, then fall back to a sample.
    Walk,
}

/// How a newest-first walk ended.
enum WalkEnd {
    /// The callback stopped it, or the rows ran out: nothing was missed.
    Done,
    /// The visit budget ran out first.
    GaveUp,
    /// The deadline passed.
    OutOfTime,
}

/// A candidate with its sort key.
type Cand = (i64, i64); // (mtime or MIN, id)

impl Ctx<'_> {
    fn full(&self) -> bool {
        self.out.len() >= self.need
    }

    /// Records a hit; false when it was already found by a better class.
    fn take(&mut self, id: i64, kind: MatchKind) -> bool {
        if self.seen.insert(id) {
            self.out.push((id, kind));
            true
        } else {
            false
        }
    }

    fn route(&self, candidates: usize) -> Route {
        if self.tuning.force_scan {
            Route::Walk
        } else if self.tuning.force_sorted || candidates <= self.threshold {
            Route::Sorted
        } else {
            Route::Walk
        }
    }

    /// How many visits a walk may spend before the sample plan takes over.
    fn walk_budget(&self) -> Option<usize> {
        if self.tuning.force_scan {
            None
        } else {
            Some(self.threshold)
        }
    }

    /// Filter-only query: newest first.
    fn run_filter_only(&mut self) -> rusqlite::Result<()> {
        let mut found = Vec::new();
        let need = self.need;
        let end = self.walk(None, |id, _, _, _| {
            found.push(id);
            found.len() >= need
        })?;
        self.note_end(&end);
        for id in found {
            self.take(id, MatchKind::Filter);
        }
        Ok(())
    }

    fn note_end(&mut self, end: &WalkEnd) {
        if matches!(end, WalkEnd::OutOfTime) {
            self.out_of_time = true;
        }
    }

    /// Name equals the query.
    fn run_exact(&mut self) -> rusqlite::Result<()> {
        let sql = format!(
            "SELECT e.id FROM entries e INDEXED BY entries_name \
             WHERE e.name COLLATE NOCASE = ?1{} \
             ORDER BY e.mtime DESC, e.id LIMIT {}",
            self.filters.sql, self.need
        );
        let ids = self.ids(&sql, params![self.plan.q])?;
        for id in ids {
            self.take(id, MatchKind::Exact);
            if self.full() {
                break;
            }
        }
        Ok(())
    }

    /// Name starts with the query.
    fn run_prefix(&mut self) -> rusqlite::Result<()> {
        if self.full() {
            return Ok(());
        }
        let lo = self.plan.q.clone();
        let hi = format!("{lo}\u{10FFFF}");
        let range = "e.name COLLATE NOCASE >= ?1 AND e.name COLLATE NOCASE < ?2";
        let probe = format!(
            "SELECT COUNT(*) FROM (SELECT 1 FROM entries e INDEXED BY entries_name \
             WHERE {range} LIMIT {})",
            self.threshold + 1
        );
        let count =
            self.conn
                .query_row(&probe, params![lo, hi], |r| r.get::<_, i64>(0))? as usize;
        let need_left = self.need - self.out.len();
        let mut found: Vec<i64> = Vec::new();
        if self.route(count) == Route::Sorted {
            let sql = sorted_sql(&format!(
                "entries e INDEXED BY entries_name WHERE {range}{}",
                self.filters.sql
            ));
            found = self.ids(&sql, params![lo, hi])?;
        } else {
            let q_fold = self.plan.q_fold.clone();
            let budget = self.walk_budget();
            let end = self.walk(budget, |id, _, name, _| {
                if fold(name).starts_with(&q_fold) {
                    found.push(id);
                }
                found.len() >= need_left
            })?;
            self.note_end(&end);
            if matches!(end, WalkEnd::GaveUp) {
                // Rank a sample of the name range.
                self.sampled = true;
                let sql = sampled_sql(
                    &format!(
                        "SELECT e.id AS rid FROM entries e INDEXED BY entries_name \
                         WHERE {range} LIMIT {}",
                        self.threshold
                    ),
                    &self.filters.sql,
                );
                let more = self.ids(&sql, params![lo, hi])?;
                // Walk hits are the newest of all; the sample may add older
                // ones only up to the limit.
                for id in more {
                    if !found.contains(&id) {
                        found.push(id);
                    }
                }
            }
        }
        for id in found {
            self.take(id, MatchKind::Prefix);
            if self.full() {
                break;
            }
        }
        Ok(())
    }

    /// Substring and path classes, through the trigram index. One query
    /// serves both: the candidates are every entry whose name or folders
    /// contain all long terms, and each is classed by whether its name alone
    /// has every term. (A name-only trigram query would be exact too, but it
    /// reads every occurrence in folder paths, which is slow for a word that
    /// is common in folders and rare in names.)
    fn run_text(&mut self) -> rusqlite::Result<()> {
        if self.full() {
            return Ok(());
        }
        let need_left = self.need - self.out.len();
        let expr = self
            .plan
            .fts
            .iter()
            .map(|p| format!("{{name parent}}: \"{}\"", p.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        let probe = format!(
            "SELECT COUNT(*) FROM (SELECT 1 FROM entries_fts WHERE entries_fts MATCH ?1 LIMIT {})",
            self.threshold + 1
        );
        let count = self
            .conn
            .query_row(&probe, params![expr], |r| r.get::<_, i64>(0))? as usize;

        let terms = self.plan.terms.clone();
        let classify = move |name: &str, parent: &str| -> Option<MatchKind> {
            let n = fold(name);
            if terms.iter().all(|t| n.contains(t.as_str())) {
                return Some(MatchKind::Substring);
            }
            let p = format!("{}/{n}", fold(parent));
            terms
                .iter()
                .all(|t| p.contains(t.as_str()))
                .then_some(MatchKind::Path)
        };
        // Candidates by class: (mtime, id).
        let mut sub: Vec<Cand> = Vec::new();
        let mut path: Vec<Cand> = Vec::new();
        let sorted_exact = |ctx: &Self,
                            sql: String,
                            sub: &mut Vec<Cand>,
                            path: &mut Vec<Cand>|
         -> rusqlite::Result<()> {
            let mut stmt = ctx.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params![expr])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                if ctx.seen.contains(&id) {
                    continue;
                }
                let mtime: Option<i64> = r.get(1)?;
                let name = r.get_ref(2)?.as_str().unwrap_or_default();
                let parent = r.get_ref(3)?.as_str().unwrap_or_default();
                match classify(name, parent) {
                    Some(MatchKind::Substring) => {
                        sub.push((mtime.unwrap_or(i64::MIN), id));
                        if sub.len() >= need_left {
                            break;
                        }
                    }
                    Some(_) if path.len() < need_left => {
                        path.push((mtime.unwrap_or(i64::MIN), id));
                    }
                    _ => {}
                }
            }
            Ok(())
        };

        if self.route(count) == Route::Sorted {
            let sql = text_sql(
                "entries_fts CROSS JOIN entries e ON e.id = entries_fts.rowid \
                 WHERE entries_fts MATCH ?1",
                &self.filters.sql,
            );
            sorted_exact(self, sql, &mut sub, &mut path)?;
        } else {
            let budget = self.walk_budget();
            let end = {
                let (sub, path) = (&mut sub, &mut path);
                self.walk(budget, |id, mtime, name, parent| {
                    match classify(name, parent) {
                        Some(MatchKind::Substring) => sub.push((mtime, id)),
                        Some(_) if path.len() < need_left => path.push((mtime, id)),
                        _ => {}
                    }
                    sub.len() >= need_left
                })?
            };
            self.note_end(&end);
            if matches!(end, WalkEnd::GaveUp) {
                // Some name matches may be older than the walk reached: add
                // the ones in a sample of the candidates.
                self.sampled = true;
                let sql = text_sql(
                    &format!(
                        "(SELECT rowid AS rid FROM entries_fts WHERE entries_fts MATCH ?1 LIMIT {}) \
                         CROSS JOIN entries e ON e.id = rid WHERE 1 = 1",
                        self.threshold
                    ),
                    &self.filters.sql,
                );
                let (mut s2, mut p2) = (Vec::new(), Vec::new());
                sorted_exact(self, sql, &mut s2, &mut p2)?;
                for c in s2 {
                    if !sub.iter().any(|x| x.1 == c.1) {
                        sub.push(c);
                    }
                }
                for c in p2 {
                    if !path.iter().any(|x| x.1 == c.1) {
                        path.push(c);
                    }
                }
            }
        }
        let by_newest = |a: &Cand, b: &Cand| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
        sub.sort_by(by_newest);
        path.sort_by(by_newest);
        for (_, id) in sub {
            self.take(id, MatchKind::Substring);
            if self.full() {
                return Ok(());
            }
        }
        for (_, id) in path {
            self.take(id, MatchKind::Path);
            if self.full() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Walks entries newest first, passing each row that survives the
    /// filters (and isn't already a hit) to `f` as `(id, mtime, name,
    /// parent)` until `f` returns true, `max_visits` rows were read or time
    /// runs out. Every row read counts as a visit.
    fn walk(
        &self,
        max_visits: Option<usize>,
        mut f: impl FnMut(i64, i64, &str, &str) -> bool,
    ) -> rusqlite::Result<WalkEnd> {
        let sql = format!(
            "SELECT e.id, e.mtime, e.name, e.parent, e.nkey, e.category, e.size \
             FROM entries e INDEXED BY entries_mtime \
             WHERE e.name <> ''{} ORDER BY e.mtime DESC, e.id",
            self.filters.mtime_sql
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query([])?;
        let mut visited = 0usize;
        while let Some(r) = rows.next()? {
            visited += 1;
            if max_visits.is_some_and(|m| visited > m) {
                return Ok(WalkEnd::GaveUp);
            }
            if visited.is_multiple_of(2048) && Instant::now() > self.deadline {
                return Ok(WalkEnd::OutOfTime);
            }
            let id: i64 = r.get(0)?;
            if self.seen.contains(&id) || !self.filters.row_ok(r.get(4)?, r.get(5)?, r.get(6)?) {
                continue;
            }
            let mtime: Option<i64> = r.get(1)?;
            let name = r.get_ref(2)?.as_str().unwrap_or_default();
            let parent = r.get_ref(3)?.as_str().unwrap_or_default();
            if f(id, mtime.unwrap_or(i64::MIN), name, parent) {
                return Ok(WalkEnd::Done);
            }
        }
        Ok(WalkEnd::Done)
    }

    fn ids(&self, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<i64>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        stmt.query_map(p, |r| r.get(0))?.collect()
    }
}

/// `SELECT id` over `from_where`, newest first.
fn sorted_sql(from_where: &str) -> String {
    format!(
        "SELECT id FROM (SELECT e.id AS id, e.mtime AS mtime FROM {from_where}) \
         ORDER BY mtime DESC, id"
    )
}

/// Candidates from `inner` (a `SELECT ... AS rid ... LIMIT n` in index
/// order), filtered, newest first.
fn sampled_sql(inner: &str, filters: &str) -> String {
    format!(
        "SELECT id FROM (SELECT e.id AS id, e.mtime AS mtime FROM ({inner}) \
         CROSS JOIN entries e ON e.id = rid WHERE 1 = 1{filters}) \
         ORDER BY mtime DESC, id"
    )
}

/// Candidate rows `(id, mtime, name, parent)` from `from_where`, filtered,
/// newest first.
fn text_sql(from_where: &str, filters: &str) -> String {
    format!(
        "SELECT id, mtime, name, parent FROM (SELECT e.id AS id, e.mtime AS mtime, \
         e.name AS name, e.parent AS parent FROM {from_where}{filters}) \
         ORDER BY mtime DESC, id"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(text: &str) -> SearchQuery {
        SearchQuery {
            q: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn folds_case_and_diacritics() {
        assert_eq!(fold("Crème Brûlée"), "creme brulee");
        assert_eq!(fold("ÅNGSTRÖM"), "angstrom");
        assert_eq!(fold("日本語"), "日本語");
    }

    #[test]
    fn plans_split_terms() {
        let p = Plan::new(&q("  Report   2023 ab docs/Rep ")).unwrap();
        assert_eq!(p.q, "Report 2023 ab docs/Rep");
        assert_eq!(p.terms, ["report", "2023", "ab", "docs/rep"]);
        assert_eq!(p.fts, ["report", "2023", "docs", "rep"]);
        assert!(p.slash);
        let p = Plan::new(&q("ab c")).unwrap();
        assert!(p.fts.is_empty());
        let p = Plan::new(&q("a a A")).unwrap();
        assert_eq!(p.terms, ["a"]);
        // Control characters separate terms.
        let p = Plan::new(&q("foo\u{0}bar")).unwrap();
        assert_eq!(p.terms, ["foo", "bar"]);
    }

    #[test]
    fn validation() {
        assert!(validate(&q("x")).is_ok());
        assert!(validate(&q("   ")).is_err());
        let mut f = q("");
        f.kind = vec![FileCategory::Image];
        assert!(validate(&f).is_ok());
        let mut l = q("x");
        l.limit = Some(0);
        assert!(validate(&l).is_err());
        l.limit = Some(SEARCH_MAX_LIMIT + 1);
        assert!(validate(&l).is_err());
        l.limit = Some(SEARCH_MAX_LIMIT);
        assert!(validate(&l).is_ok());
        assert!(validate(&q(&"x".repeat(SEARCH_MAX_QUERY_CHARS + 1))).is_err());
        let mut s = q("x");
        s.min_size = Some(5);
        s.max_size = Some(4);
        assert!(validate(&s).is_err());
    }
}
