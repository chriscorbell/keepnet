//! Search over the index (`GET /api/v1/search`).
//!
//! # Semantics
//!
//! The query is split on whitespace into terms, each [`fold`]ed: lower-cased,
//! Latin accents removed and combining marks dropped, exactly as the trigram
//! index folds text. Every term must occur in an entry's path
//! (`parent || '/' || name`). Results are ranked by class, then newest first
//! (`mtime` descending, entries without one last, ties by row id):
//!
//! 1. **exact**: the folded name equals the folded query
//! 2. **prefix**: the folded name starts with the folded query
//! 3. **substring**: the folded name contains every term
//! 4. **path**: some terms occur only in folders above the entry
//!
//! One rule decides the class in every plan, so `creme` finds `Crème brûlée`
//! as a prefix hit and `e\u{301}clair` (a decomposed accent, as macOS names
//! files) finds `ÉCLAIR.txt` however the search runs.
//!
//! Terms of one or two characters (after folding) can't use the trigram
//! index. When every term is that short only classes 1 and 2 are searched
//! (and the response carries a note). Mixed queries search with the long
//! terms and check the short ones on the candidates. A term with a `/` only
//! matches paths, so it needs a part of 3 or more characters.
//!
//! # How it stays fast
//!
//! Classes are fetched in rank order and the search stops as soon as
//! `limit + 1` hits are found. Exact matches come from the name index, which
//! compares ASCII case-insensitively; the folded rule above is applied to
//! whatever it returns. Prefix matches (a range of that index; for a query of
//! only 1-2 characters a range per spelling of the first letter, so `e` also
//! finds `Élan`) and the text classes (substring and path, one trigram query
//! for both: every entry whose name or folders contain all long terms, which
//! also finds exact and prefix matches that only agree after folding) have
//! the same problem: the newest hits are wanted, but an index can't be read
//! "newest first" and "contains this word" at once. Each first asks its index
//! how many candidates there are (a capped count) and picks a plan:
//!
//! 1. **sorted**: up to `T` candidates (`sqrt(rows * limit)`, a few thousand
//!    to 25,000): read them all with the filters applied in SQL and keep the
//!    newest. Exact.
//! 2. **walk**: more candidates means the term is common, so walking entries
//!    newest-first and testing each one finds `limit` hits after few rows
//!    (about `limit * rows / candidates`). The walk gives up after `T` rows.
//!    Exact when it finishes.
//! 3. **scan**: when a walk gives up (the matches are mostly old, or the
//!    filters leave few), read the candidates through their index with the
//!    filters applied in SQL, keeping the newest. Exact when it finishes.
//!
//! A scan is the only plan whose cost isn't bounded by `T`, so it is bounded
//! by time instead: [`SCAN_SLICE`] for all scans of a search together (about
//! what a few `T` rows cost at 5M entries). A selective filter over a common
//! term, whose candidates number in the tens of thousands, finishes inside it
//! and is exact; one with hundreds of thousands of candidates doesn't, and
//! returns the hits found in the time with `truncated` set and a note,
//! never silently incomplete. The whole search has a deadline too
//! ([`SEARCH_BUDGET`], counted from when it gets a database connection) that
//! interrupts a statement that is slow in itself, and a filter-only query
//! that walks the index looking for a rare filter stops at [`FILTER_BUDGET`].
//!
//! Plans 1-3 return identical results: the tests run each query every way
//! against a brute-force model.
//!
//! # Not starving the rest of the hub
//!
//! Searches share the index's small reader pool with agent handshakes,
//! reconciles and offline browsing, so at most [`MAX_CONCURRENT_SEARCHES`] of
//! one index run at once (the others wait before taking a reader). The
//! deadline also interrupts a running SQL statement (a probe or a scan can
//! spend long in one step), and so does the caller going away: dropping the
//! search future (the HTTP client disconnected, or the palette aborted the
//! request) stops the work instead of letting it run to its deadline.
//!
//! Every limit is wall-clock time, so on a machine short of CPU a search can
//! run out of time on a small index too. It then says so (`truncated` and a
//! note), like any other search that ran out of time.
//!
//! Exact and prefix lookups that start from the name index only find names
//! that agree with the query up to ASCII case. A name that matches only after
//! folding accents (`Crème` for `creme`) is found by the trigram query (any
//! query with a term of 3+ characters) or by the first-letter ranges (shorter
//! ones), and ranks as exact or prefix. The one case this can't fix is a page
//! already full of exact/prefix hits found through the name index: the
//! accent-only match is then left out, and `truncated` says so.

use super::store::{ENTRY_COLS, FLAG_HIDDEN, IndexStore, category_code, row_to_entry};
use crate::db::DbError;
use keepnet_proto::FileCategory;
use keepnet_proto::api::{
    MatchKind, SEARCH_DEFAULT_LIMIT, SEARCH_MAX_LIMIT, SEARCH_MAX_QUERY_CHARS, SearchHit,
    SearchQuery, SearchResponse,
};
use rusqlite::{Connection, InterruptHandle, ToSql};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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

/// How long a search with terms may spend reading, counted from when it has a
/// database connection. Reading rows is bounded much tighter ([`SCAN_SLICE`]);
/// this stops a single statement that is slow in itself.
pub const SEARCH_BUDGET: Duration = Duration::from_millis(300);
/// How long a search may spend scanning candidates after its newest-first
/// walk gave up (all stages together).
pub const SCAN_SLICE: Duration = Duration::from_millis(40);
/// The same for a filter-only query, which can walk the whole index.
pub const FILTER_BUDGET: Duration = Duration::from_millis(200);
/// Searches that may read the index at the same time. The index has 4 readers
/// that agent handshakes, reconciles and offline browsing also need.
pub const MAX_CONCURRENT_SEARCHES: usize = 2;
/// How long past its time a statement may run before it is interrupted (the
/// loops that read rows stop themselves first).
const INTERRUPT_SLACK: Duration = Duration::from_millis(5);
/// Rows read between checks of the clock.
const CHECK_EVERY: usize = 256;
/// How often the watcher looks at the clock.
const WATCH_EVERY: Duration = Duration::from_millis(2);

/// Shown when every term is too short for the substring index.
pub const SHORT_NOTE: &str = "Short searches only match the start of a name. Type at least 3 characters to search inside names and folders.";
/// Shown when every part of a term with a `/` is too short.
pub const SLASH_NOTE: &str =
    "Searching folder paths needs at least 3 characters in one part, like docs/rep.";
/// Shown when the search ran out of time and found less than a page.
pub const BUDGET_NOTE: &str = "That matches a lot of files and the search ran out of time, so some results may be missing. Type more or add a filter to narrow it.";
/// Shown when the search ran out of time but filled a page: the hits are real
/// matches, the newest may not be among them.
pub const SAMPLE_NOTE: &str = "That matches a lot of files, so the newest may be missing. Type more or add a filter to narrow it.";

/// A node the search may return results from (from the main database).
#[derive(Debug, Clone)]
pub struct SearchNode {
    pub id: String,
    pub name: String,
    pub online: bool,
    /// The folders its index starts from (wire paths, from the agent's
    /// last index status); empty when unknown or the whole machine. Hiding
    /// entries "inside a dot folder" only looks at folders below these, so an
    /// index rooted inside a dot folder (`/srv/.data`) still finds its files.
    pub roots: Vec<String>,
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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tuning {
    /// Always walk newest-first (no visit budget) instead of sorting.
    pub force_scan: bool,
    /// Always use the sorted plan (never walk or scan).
    pub force_sorted: bool,
    /// Overrides the candidate count `T` that separates the plans.
    pub threshold: Option<usize>,
    /// Overrides [`SEARCH_BUDGET`] and [`FILTER_BUDGET`].
    pub scan_budget: Option<Duration>,
    /// Overrides [`SCAN_SLICE`].
    pub scan_slice: Option<Duration>,
    /// Stops reading after this many rows in one walk or scan, as if time had
    /// run out (for tests).
    pub row_limit: Option<usize>,
    /// Lets a test hold searches at the start of their reading and see how
    /// they ended (for tests).
    pub probe: Option<SearchProbe>,
}

/// A test hook: counts the searches that start and end reading, and can hold
/// new ones at their start (inside their slot, with their connection) until
/// released, so a test can drop them at a moment that doesn't depend on how
/// fast the machine is.
#[derive(Debug, Clone, Default)]
pub struct SearchProbe {
    inner: Arc<ProbeInner>,
}

#[derive(Debug, Default)]
struct ProbeInner {
    state: Mutex<ProbeState>,
    changed: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct ProbeState {
    held: bool,
    entered: usize,
    ended: usize,
    /// Of the ended searches, those whose caller had gone away by then.
    stopped: usize,
}

/// A held search that is never released gives up after this long, so a
/// failed test doesn't leave blocked threads behind.
const PROBE_HOLD_LIMIT: Duration = Duration::from_secs(60);

impl PartialEq for SearchProbe {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl SearchProbe {
    fn state(&self) -> std::sync::MutexGuard<'_, ProbeState> {
        self.inner.state.lock().expect("probe poisoned")
    }

    /// Searches that start reading from now on wait for [`release`](Self::release).
    pub fn hold(&self) {
        self.state().held = true;
    }

    pub fn release(&self) {
        self.state().held = false;
        self.inner.changed.notify_all();
    }

    /// Searches that have got a place and a connection (and are held, or
    /// reading, or over).
    pub fn entered(&self) -> usize {
        self.state().entered
    }

    /// Searches whose reading is over.
    pub fn ended(&self) -> usize {
        self.state().ended
    }

    /// Searches that ended because their caller had gone away.
    pub fn stopped(&self) -> usize {
        self.state().stopped
    }

    /// On the reading thread, before the search reads.
    fn enter(&self) {
        let mut s = self.state();
        s.entered += 1;
        let deadline = Instant::now() + PROBE_HOLD_LIMIT;
        while s.held {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self
                .inner
                .changed
                .wait_timeout(s, left)
                .expect("probe poisoned")
                .0;
        }
    }

    /// On the reading thread, after the search read.
    fn end(&self, caller_gone: bool) {
        let mut s = self.state();
        s.ended += 1;
        s.stopped += usize::from(caller_gone);
    }
}

// --- Folding -------------------------------------------------------------------

/// Lower-case letters with accents, by the ASCII letter FTS5's trigram
/// tokenizer (`remove_diacritics 1`) folds them to. Upper-case forms reach
/// this table through [`char::to_lowercase`]. Generated from the bundled
/// SQLite, which the tests compare against, so the two can't drift apart.
const ACCENTED: &[(char, &str)] = &[
    ('a', "àáâãäåāăąǎǟǻȁȃȧḁạảấầẩẫậắằẳẵặ"),
    ('b', "ḃḅḇ"),
    ('c', "çćĉċčḉ"),
    ('d', "ďḋḍḏḑḓ"),
    ('e', "èéêëēĕėęěȅȇȩḕḗḙḛḝẹẻẽếềểễệ"),
    ('f', "ḟ"),
    ('g', "ĝğġģǧǵḡ"),
    ('h', "ĥȟḣḥḧḩḫẖ"),
    ('i', "ìíîïĩīĭįǐȉȋḭḯỉị"),
    ('j', "ĵǰ"),
    ('k', "ķǩḱḳḵ"),
    ('l', "ĺļľḷḹḻḽ"),
    ('m', "ḿṁṃ"),
    ('n', "ñńņňǹṅṇṉṋ"),
    ('o', "òóôõöōŏőơǒǫǭȍȏȫȭȯȱṍṏṑṓọỏốồổỗộớờởỡợ"),
    ('p', "ṕṗ"),
    ('r', "ŕŗřȑȓṙṛṝṟ"),
    ('s', "śŝşšſșṡṣṥṧṩẛ"),
    ('t', "ţťțṫṭṯṱẗ"),
    ('u', "ùúûüũūŭůűųưǔǖǘǚǜȕȗṳṵṷṹṻụủứừửữự"),
    ('v', "ṽṿ"),
    ('w', "ŵẁẃẅẇẉẘ"),
    ('x', "ẋẍ"),
    ('y', "ýÿŷȳẏẙỳỵỷỹ"),
    ('z', "źżžẑẓẕ"),
];

/// `(accented letter, base letter)`, sorted by the first.
fn accent_table() -> &'static [(char, char)] {
    static TABLE: OnceLock<Vec<(char, char)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t: Vec<(char, char)> = ACCENTED
            .iter()
            .flat_map(|(base, chars)| chars.chars().map(move |c| (c, *base)))
            .collect();
        t.sort_unstable();
        t
    })
}

/// The combining marks the trigram tokenizer drops (the rest, such as
/// U+0305, it keeps as ordinary characters).
fn is_dropped_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x300..=0x304 | 0x306..=0x30C | 0x30F | 0x311 | 0x31B | 0x323..=0x328 | 0x32D | 0x32E
            | 0x330 | 0x331
    )
}

/// Upper-case letters the trigram tokenizer doesn't case-fold (mostly scripts
/// added to Unicode after its tables were written). Folding them anyway would
/// match text the trigram index can't find.
fn keeps_case(c: char) -> bool {
    let u = c as u32;
    u > 0xFFFF
        || matches!(
            u,
            0x37F | 0x528 | 0x52A | 0x52C | 0x52E | 0x13A0..=0x13F5 | 0x1C89
                | 0x1C90..=0x1CBA | 0x1CBD..=0x1CBF | 0x2C2F | 0xA698 | 0xA69A | 0xA796
                | 0xA798 | 0xA79A | 0xA79C | 0xA79E | 0xA7AB..=0xA7AE | 0xA7B0..=0xA7B4
                | 0xA7B6 | 0xA7B8 | 0xA7BA | 0xA7BC | 0xA7BE | 0xA7C0 | 0xA7C2
                | 0xA7C4..=0xA7C7 | 0xA7C9 | 0xA7CB | 0xA7CC | 0xA7CE | 0xA7D0 | 0xA7D2
                | 0xA7D4 | 0xA7D6 | 0xA7D8 | 0xA7DA | 0xA7DC | 0xA7DD | 0xA7E2 | 0xA7F5
                | 0xAB6C | 0xAB6D
        )
}

fn base_letter(c: char) -> char {
    let t = accent_table();
    match t.binary_search_by_key(&c, |e| e.0) {
        Ok(i) => t[i].1,
        Err(_) => c,
    }
}

/// Lower-cases, strips Latin accents and drops combining marks, the way the
/// trigram index (`remove_diacritics 1`) does, so Rust-side checks agree with
/// it: whatever the Rust side matches, the index finds as a candidate. Text
/// that isn't Latin is only lower-cased.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if is_dropped_mark(c) {
            continue;
        } else if keeps_case(c) {
            out.push(base_letter(c));
        } else {
            for l in c.to_lowercase() {
                if !is_dropped_mark(l) {
                    out.push(base_letter(l));
                }
            }
        }
    }
    out
}

/// Every spelling (either case) of the letter a folded `c` comes from, for
/// range lookups in the name index.
fn spellings(c: char) -> Vec<char> {
    let mut out = vec![c];
    for (acc, base) in accent_table() {
        if *base == c {
            out.push(*acc);
        }
    }
    let mut upper = Vec::new();
    for &v in &out {
        let mut u = v.to_uppercase();
        if let (Some(x), None) = (u.next(), u.next())
            && x != v
            && !keeps_case(x)
        {
            upper.push(x);
        }
    }
    out.extend(upper);
    out
}

/// A folded term is too short for the trigram index (3 characters).
fn is_short(folded_term: &str) -> bool {
    folded_term.chars().count() < 3
}

// --- The query ---------------------------------------------------------------------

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
            // A word made only of dropped marks folds to nothing.
            if !t.is_empty() && !terms.contains(&t) {
                terms.push(t);
            }
        }
        if terms.is_empty() && !has_filter(q) {
            return Err("enter something to search for, or set a filter".into());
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

    /// Exact or prefix, by the folded name.
    fn class_name(&self, name: &str) -> Option<MatchKind> {
        if self.slash || self.q_fold.is_empty() {
            return None;
        }
        let n = fold(name);
        if n == self.q_fold {
            Some(MatchKind::Exact)
        } else if n.starts_with(&self.q_fold) {
            Some(MatchKind::Prefix)
        } else {
            None
        }
    }

    /// Any class, for a candidate that has every long term somewhere in its
    /// path.
    fn class_text(&self, name: &str, parent: &str) -> Option<MatchKind> {
        let n = fold(name);
        if !self.slash {
            if n == self.q_fold {
                return Some(MatchKind::Exact);
            }
            if n.starts_with(&self.q_fold) {
                return Some(MatchKind::Prefix);
            }
        }
        if self.terms.iter().all(|t| n.contains(t.as_str())) {
            return Some(MatchKind::Substring);
        }
        let p = format!("{}/{n}", fold(parent));
        self.terms
            .iter()
            .all(|t| p.contains(t.as_str()))
            .then_some(MatchKind::Path)
    }

    /// Ranges `[lo, hi)` of the name index that hold every name starting with
    /// the query (a superset, checked with [`Plan::class_name`]). Most queries
    /// have one. A query of only short terms also finds accented spellings of
    /// its first letter.
    fn prefix_ranges(&self) -> Vec<(String, String)> {
        let range = |s: String| {
            let hi = format!("{s}\u{10FFFF}");
            (s, hi)
        };
        match self.q_fold.chars().next() {
            Some(first) if self.fts.is_empty() && !self.slash => spellings(first)
                .into_iter()
                .map(|c| range(c.to_string()))
                .collect(),
            _ => vec![range(self.q.clone())],
        }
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
    if !has_terms && !has_filter(q) {
        return Err("enter something to search for, or set a filter".into());
    }
    Ok(())
}

fn has_filter(q: &SearchQuery) -> bool {
    !q.node.is_empty()
        || !q.kind.is_empty()
        || q.min_size.is_some()
        || q.max_size.is_some()
        || q.modified_after.is_some()
        || q.modified_before.is_some()
}

// --- Running a search ------------------------------------------------------------------

/// Shared between a running search and the future that waits for it.
struct Signal {
    cancelled: AtomicBool,
    armed: Mutex<Armed>,
}

/// What the watcher may interrupt, and when. Set only while the search reads,
/// so that an interrupt never reaches another user of the pooled connection.
struct Armed {
    handle: Option<InterruptHandle>,
    /// A statement still running past this is interrupted.
    until: Option<Instant>,
    /// Already interrupted for this `until`.
    fired: bool,
}

impl Signal {
    fn new() -> Signal {
        Signal {
            cancelled: AtomicBool::new(false),
            armed: Mutex::new(Armed {
                handle: None,
                until: None,
                fired: false,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Armed> {
        self.armed.lock().expect("signal poisoned")
    }

    /// Called on the reading thread when the search has a connection.
    fn arm(&self, conn: &Connection, until: Instant) {
        *self.lock() = Armed {
            handle: Some(conn.get_interrupt_handle()),
            until: Some(until),
            fired: false,
        };
        if self.cancelled.load(Ordering::Acquire) {
            self.interrupt();
        }
    }

    /// Moves the time after which a running statement is interrupted.
    fn set_until(&self, until: Instant) {
        let mut a = self.lock();
        a.until = Some(until);
        a.fired = false;
    }

    fn disarm(&self) {
        *self.lock() = Armed {
            handle: None,
            until: None,
            fired: false,
        };
    }

    fn interrupt(&self) {
        if let Some(h) = self.lock().handle.as_ref() {
            h.interrupt();
        }
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Interrupts the running statement whenever it is past its time (a probe
    /// or a scan can spend long in one step, where the row loops can't stop
    /// it). Never completes; poll it next to the search.
    async fn watch(&self) {
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            let mut a = self.lock();
            if let (Some(h), Some(until), false) = (&a.handle, a.until, a.fired)
                && Instant::now() >= until + INTERRUPT_SLACK
            {
                h.interrupt();
                a.fired = true;
            }
        }
    }
}

/// Stops the search when the future is dropped (the client went away).
struct CancelOnDrop(Arc<Signal>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Release);
        self.0.interrupt();
    }
}

struct Disarm<'a>(&'a Signal);

impl Drop for Disarm<'_> {
    fn drop(&mut self) {
        self.0.disarm();
    }
}

fn is_interrupt(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::OperationInterrupted
    )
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
    let signal = Arc::new(Signal::new());
    // Dropping this future (a disconnected client) stops the reading thread.
    let _cancel = CancelOnDrop(signal.clone());
    let slot = index
        .search_slots()
        .acquire_owned()
        .await
        .map_err(|e| DbError::Task(e.to_string()))?;
    let nodes = nodes.to_vec();
    let query = query.clone();
    let job = {
        let signal = signal.clone();
        index.read(move |conn| {
            // Held until the reading is over, even if the caller is gone.
            let _slot = slot;
            if let Some(p) = &tuning.probe {
                p.enter();
            }
            let out = run(conn, &plan, &nodes, &query, &tuning, &signal);
            if let Some(p) = &tuning.probe {
                p.end(signal.cancelled());
            }
            out
        })
    };
    tokio::pin!(job);
    let mut resp = tokio::select! {
        r = &mut job => r?,
        _ = signal.watch() => unreachable!("the watcher never completes"),
    };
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
    /// Leave out hidden entries and anything inside a dot folder.
    exclude_hidden: bool,
    /// Index roots other than `/` by nkey, longest first: a dot folder only
    /// counts below the root an entry is in.
    roots: HashMap<i64, Vec<String>>,
}

/// The part of `parent` below the deepest of `roots` that holds it (all of
/// it when none does).
fn below_root<'a>(roots: Option<&Vec<String>>, parent: &'a str) -> &'a str {
    for root in roots.into_iter().flatten() {
        if parent == root {
            return "";
        }
        if let Some(rest) = parent.strip_prefix(root.as_str())
            && rest.starts_with('/')
        {
            return rest;
        }
    }
    parent
}

/// The index roots of `node` that "hidden" is judged below: every root but
/// `/`, longest first (empty when the whole machine is indexed or the roots
/// are unknown). Feed these to [`not_hidden_sql`] by nkey.
pub(crate) fn hidden_roots(node: &SearchNode) -> Vec<String> {
    let mut rs: Vec<String> = node
        .roots
        .iter()
        .filter(|r| r.as_str() != "/")
        .cloned()
        .collect();
    rs.sort_by_key(|r| std::cmp::Reverse(r.len()));
    rs
}

/// An SQL string literal.
fn sql_text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The SQL form of "hidden" (alias `e`): the hidden flag, a name starting
/// with `.`, or a folder on the way below the entry's index root (`parent`
/// holds the whole folder path, which always starts with `/`) whose name
/// starts with `.`.
pub(crate) fn not_hidden_sql(roots: &HashMap<i64, Vec<String>>) -> String {
    // Deepest roots first, so an entry is judged below the root it is in.
    let mut all: Vec<(i64, &String)> = roots
        .iter()
        .flat_map(|(k, rs)| rs.iter().map(move |r| (*k, r)))
        .collect();
    all.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let mut dotted = String::from("CASE");
    for (nkey, root) in all {
        let len = root.len();
        dotted.push_str(&format!(
            " WHEN e.nkey = {nkey} AND (e.parent = {r} OR substr(e.parent, 1, {l1}) = {rs}) \
             THEN substr(e.parent, {l1}) LIKE '%/.%'",
            r = sql_text(root),
            rs = sql_text(&format!("{root}/")),
            l1 = len + 1,
        ));
    }
    let dotted = if dotted == "CASE" {
        // No roots to look below: the whole path counts (a CASE needs a WHEN).
        "e.parent LIKE '%/.%'".to_string()
    } else {
        dotted + " ELSE e.parent LIKE '%/.%' END"
    };
    format!(" AND (e.flags & 2) = 0 AND e.name NOT LIKE '.%' AND NOT ({dotted})")
}

/// [`not_hidden_sql`] for a row read in Rust.
pub(crate) fn is_hidden(
    roots: &HashMap<i64, Vec<String>>,
    nkey: i64,
    flags: i64,
    name: &str,
    parent: &str,
) -> bool {
    flags & FLAG_HIDDEN != 0
        || name.starts_with('.')
        || below_root(roots.get(&nkey), parent)
            .split('/')
            .any(|seg| seg.starts_with('.'))
}

impl Filters {
    fn new(q: &SearchQuery, nkeys: Option<&[i64]>, known: &HashMap<i64, &SearchNode>) -> Filters {
        let clamp = |v: u64| v.min(i64::MAX as u64) as i64;
        let mut f = Filters {
            sql: String::new(),
            mtime_sql: String::new(),
            nkeys: nkeys.map(<[i64]>::to_vec),
            categories: None,
            min_size: q.min_size.map(clamp),
            max_size: q.max_size.map(clamp),
            exclude_hidden: q.exclude_hidden == Some(true),
            roots: HashMap::new(),
        };
        if f.exclude_hidden {
            for (nkey, node) in known {
                let rs = hidden_roots(node);
                if !rs.is_empty() {
                    f.roots.insert(*nkey, rs);
                }
            }
        }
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
        if f.exclude_hidden {
            f.sql.push_str(&not_hidden_sql(&f.roots));
        }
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
    signal: &Signal,
) -> rusqlite::Result<SearchResponse> {
    // The clock starts now, not when the search was queued for a connection.
    let started = Instant::now();
    let budget = tuning.scan_budget.unwrap_or(if plan.terms.is_empty() {
        FILTER_BUDGET
    } else {
        SEARCH_BUDGET
    });
    let deadline = started + budget;
    signal.arm(conn, deadline);
    let _disarm = Disarm(signal);
    let out_of_time = || SearchResponse {
        q: plan.q.clone(),
        hits: Vec::new(),
        truncated: true,
        took_ms: 0,
        note: Some(BUDGET_NOTE.into()),
    };
    if signal.cancelled() {
        return Ok(out_of_time());
    }
    match search_index(conn, plan, nodes, query, tuning, signal, deadline) {
        Err(e) if is_interrupt(&e) => Ok(out_of_time()),
        r => r,
    }
}

fn search_index(
    conn: &Connection,
    plan: &Plan,
    nodes: &[SearchNode],
    query: &SearchQuery,
    tuning: &Tuning,
    signal: &Signal,
    deadline: Instant,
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
    let empty = || SearchResponse {
        q: plan.q.clone(),
        hits: Vec::new(),
        truncated: false,
        took_ms: 0,
        note: None,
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
        return Ok(empty());
    }
    let filters = Filters::new(query, restrict.then_some(keys.as_slice()), &known);

    let n_rows: i64 =
        conn.query_row("SELECT COALESCE(MAX(id), 0) FROM entries", [], |r| r.get(0))?;
    let need = plan.limit + 1;
    // Balance point of the plans (see the module docs).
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
        signal,
        deadline,
        scan_left: tuning.scan_slice.unwrap_or(SCAN_SLICE),
        seen: HashSet::new(),
        out: Vec::new(),
        out_of_time: false,
        incomplete: false,
    };

    let mut notes: Vec<&str> = Vec::new();
    if plan.terms.is_empty() {
        ctx.run_filter_only()?;
    } else if plan.fts.is_empty() {
        // Every term is too short for the trigram index.
        notes.push(if plan.slash { SLASH_NOTE } else { SHORT_NOTE });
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
    let incomplete = ctx.out_of_time || ctx.incomplete;

    // Rank: class, newest first, row order.
    let mut ranked = std::mem::take(&mut ctx.out);
    ranked.sort_by_key(|h| (h.kind, Reverse(h.mtime), h.id));
    drop(ctx);
    // What's left is a handful of lookups by id: nothing to interrupt.
    signal.disarm();

    let mut hits = Vec::with_capacity(ranked.len().min(need));
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT nkey, {ENTRY_COLS} FROM entries WHERE id = ?1"
    ))?;
    for h in ranked.iter().take(need) {
        let found = stmt.query_row([h.id], |r| {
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
            matched: h.kind,
        });
    }
    // More than a page, or the search stopped early and may have missed some.
    let truncated = hits.len() > plan.limit || incomplete;
    if incomplete {
        notes.push(if hits.len() > plan.limit {
            SAMPLE_NOTE
        } else {
            BUDGET_NOTE
        });
    }
    let note = (!notes.is_empty()).then(|| notes.join(" "));
    hits.truncate(plan.limit);
    Ok(SearchResponse {
        q: plan.q.clone(),
        hits,
        truncated,
        took_ms: 0,
        note,
    })
}

/// A hit found by a stage.
struct Found {
    id: i64,
    kind: MatchKind,
    /// `mtime`, or `i64::MIN` when unknown.
    mtime: i64,
}

/// A candidate with its sort key.
type Cand = (i64, i64); // (mtime or MIN, id)

fn newest_first(a: &Cand, b: &Cand) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then(a.1.cmp(&b.1))
}

/// The `cap` newest candidates of a stream, without duplicates.
struct Top {
    cap: usize,
    items: Vec<Cand>,
    ids: HashSet<i64>,
}

impl Top {
    fn new(cap: usize) -> Top {
        Top {
            cap,
            items: Vec::new(),
            ids: HashSet::new(),
        }
    }

    fn push(&mut self, c: Cand) {
        if !self.ids.insert(c.1) {
            return;
        }
        self.items.push(c);
        if self.items.len() >= self.cap * 2 + 16 {
            self.trim();
        }
    }

    fn trim(&mut self) {
        self.items.sort_by(newest_first);
        self.items.truncate(self.cap);
        self.ids = self.items.iter().map(|c| c.1).collect();
    }

    fn len(&self) -> usize {
        self.items.len().min(self.cap)
    }

    fn into_sorted(mut self) -> Vec<Cand> {
        self.trim();
        self.items
    }
}

/// One `Top` per class.
struct Tops {
    exact: Top,
    prefix: Top,
    sub: Top,
    path: Top,
}

impl Tops {
    fn new(cap: usize) -> Tops {
        Tops {
            exact: Top::new(cap),
            prefix: Top::new(cap),
            sub: Top::new(cap),
            path: Top::new(cap),
        }
    }

    fn push(&mut self, kind: MatchKind, c: Cand) {
        match kind {
            MatchKind::Exact => self.exact.push(c),
            MatchKind::Prefix => self.prefix.push(c),
            MatchKind::Substring => self.sub.push(c),
            _ => self.path.push(c),
        }
    }

    /// Candidates of the classes at least as good as substring.
    fn good(&self) -> usize {
        self.exact.len() + self.prefix.len() + self.sub.len()
    }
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
    signal: &'a Signal,
    deadline: Instant,
    /// What is left of the scan time ([`SCAN_SLICE`]) for this search.
    scan_left: Duration,
    seen: HashSet<i64>,
    out: Vec<Found>,
    /// Time ran out (deadline, row allowance, interrupt, the caller left):
    /// nothing else is read.
    out_of_time: bool,
    /// Some stage didn't read everything it should have, so hits may be
    /// missing.
    incomplete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    /// Read every candidate through the index.
    Sorted,
    /// Walk newest-first, then scan.
    Walk,
}

/// How a newest-first walk ended.
enum WalkEnd {
    /// The callback stopped it, or the rows ran out: nothing was missed.
    Done,
    /// The visit budget ran out first.
    GaveUp,
    /// Time ran out.
    OutOfTime,
}

impl Ctx<'_> {
    fn full(&self) -> bool {
        self.out.len() >= self.need
    }

    fn expired(&self) -> bool {
        self.signal.cancelled() || Instant::now() >= self.deadline
    }

    /// True (and remembered) when a stage shouldn't start.
    fn over(&mut self) -> bool {
        if !self.out_of_time && self.expired() {
            self.out_of_time = true;
        }
        self.out_of_time
    }

    /// Time is checked every [`CHECK_EVERY`] rows.
    fn tick(&self, rows: usize, until: Instant) -> bool {
        self.tuning.row_limit.is_some_and(|l| rows > l)
            || (rows.is_multiple_of(CHECK_EVERY)
                && (self.signal.cancelled() || Instant::now() >= until))
    }

    /// Records a hit; false when it was already found by an earlier stage.
    fn take(&mut self, c: Cand, kind: MatchKind) -> bool {
        if self.seen.insert(c.1) {
            self.out.push(Found {
                id: c.1,
                kind,
                mtime: c.0,
            });
            true
        } else {
            false
        }
    }

    fn take_all(&mut self, cands: Vec<Cand>, kind: MatchKind) {
        for c in cands {
            if self.full() {
                break;
            }
            self.take(c, kind);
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

    /// How many visits a walk may spend before the scan takes over.
    fn walk_budget(&self) -> Option<usize> {
        if self.tuning.force_scan {
            None
        } else {
            Some(self.threshold)
        }
    }

    /// Filter-only query: newest first.
    fn run_filter_only(&mut self) -> rusqlite::Result<()> {
        let mut found: Vec<Cand> = Vec::new();
        let need = self.need;
        let end = self.walk(None, |id, mtime, _, _| {
            found.push((mtime, id));
            found.len() >= need
        })?;
        if matches!(end, WalkEnd::OutOfTime) {
            self.out_of_time = true;
        }
        self.take_all(found, MatchKind::Filter);
        Ok(())
    }

    /// Name equals the query (up to ASCII case; see the module docs).
    fn run_exact(&mut self) -> rusqlite::Result<()> {
        if self.over() {
            return Ok(());
        }
        let sql = format!(
            "SELECT e.id, e.mtime, e.name, e.parent FROM entries e INDEXED BY entries_name \
             WHERE e.name COLLATE NOCASE = ?1{} \
             ORDER BY e.mtime DESC, e.id LIMIT {}",
            self.filters.sql, self.need
        );
        let mut found: Vec<Cand> = Vec::new();
        let q = self.plan.q.clone();
        self.scan(&sql, &[&q], false, |id, mtime, _, _| {
            found.push((mtime, id));
        })?;
        found.sort_by(newest_first);
        self.take_all(found, MatchKind::Exact);
        Ok(())
    }

    /// Name starts with the query.
    fn run_prefix(&mut self) -> rusqlite::Result<()> {
        if self.full() || self.over() {
            return Ok(());
        }
        let plan = self.plan;
        let need_left = self.need - self.out.len();
        let ranges = plan.prefix_ranges();
        // How many candidates the ranges hold (capped).
        let mut count = 0usize;
        for (lo, hi) in &ranges {
            let probe = format!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM entries e INDEXED BY entries_name \
                 WHERE e.name COLLATE NOCASE >= ?1 AND e.name COLLATE NOCASE < ?2 LIMIT {})",
                self.threshold + 1 - count.min(self.threshold)
            );
            let Some(n) = self.count(&probe, &[lo, hi])? else {
                return Ok(());
            };
            count += n;
            if count > self.threshold {
                break;
            }
        }
        let mut tops = Tops::new(need_left);
        let mut route = self.route(count);
        let mut gave_up = false;
        if route == Route::Walk {
            let budget = self.walk_budget();
            let end = self.walk(budget, |id, mtime, name, _| {
                if let Some(k) = plan.class_name(name) {
                    tops.push(k, (mtime, id));
                }
                tops.good() >= need_left
            })?;
            match end {
                WalkEnd::Done => {}
                WalkEnd::OutOfTime => self.out_of_time = true,
                WalkEnd::GaveUp => {
                    route = Route::Sorted;
                    gave_up = true;
                }
            }
        }
        if route == Route::Sorted && !self.out_of_time {
            // Every candidate, newest kept. (After a walk gave up this is the
            // scan: the filters are applied in SQL.)
            for (lo, hi) in &ranges {
                let sql = format!(
                    "SELECT e.id, e.mtime, e.name, e.parent FROM entries e INDEXED BY entries_name \
                     WHERE e.name COLLATE NOCASE >= ?1 AND e.name COLLATE NOCASE < ?2{}",
                    self.filters.sql
                );
                self.scan(&sql, &[lo, hi], gave_up, |id, mtime, name, _| {
                    if let Some(k) = plan.class_name(name) {
                        tops.push(k, (mtime, id));
                    }
                })?;
                if self.out_of_time {
                    break;
                }
            }
        }
        self.take_all(tops.exact.into_sorted(), MatchKind::Exact);
        self.take_all(tops.prefix.into_sorted(), MatchKind::Prefix);
        Ok(())
    }

    /// Every class, through the trigram index. One query serves them all:
    /// the candidates are every entry whose name or folders contain all long
    /// terms, and each is classed in Rust. (A name-only trigram query would
    /// be exact too, but it reads every occurrence in folder paths, which is
    /// slow for a word that is common in folders and rare in names.)
    fn run_text(&mut self) -> rusqlite::Result<()> {
        if self.full() || self.over() {
            return Ok(());
        }
        let plan = self.plan;
        let need_left = self.need - self.out.len();
        let expr = plan
            .fts
            .iter()
            .map(|p| format!("{{name parent}}: \"{}\"", p.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        let probe = format!(
            "SELECT COUNT(*) FROM (SELECT 1 FROM entries_fts WHERE entries_fts MATCH ?1 LIMIT {})",
            self.threshold + 1
        );
        let Some(count) = self.count(&probe, &[&expr])? else {
            return Ok(());
        };
        let mut tops = Tops::new(need_left);
        let mut route = self.route(count);
        let mut gave_up = false;
        if route == Route::Walk {
            let budget = self.walk_budget();
            let end = self.walk(budget, |id, mtime, name, parent| {
                if let Some(k) = plan.class_text(name, parent) {
                    tops.push(k, (mtime, id));
                }
                tops.good() >= need_left
            })?;
            match end {
                WalkEnd::Done => {}
                WalkEnd::OutOfTime => self.out_of_time = true,
                WalkEnd::GaveUp => {
                    route = Route::Sorted;
                    gave_up = true;
                }
            }
        }
        if route == Route::Sorted && !self.out_of_time {
            let sql = format!(
                "SELECT e.id, e.mtime, e.name, e.parent FROM entries_fts \
                 CROSS JOIN entries e ON e.id = entries_fts.rowid \
                 WHERE entries_fts MATCH ?1{} ORDER BY entries_fts.rowid DESC",
                self.filters.sql
            );
            self.scan(&sql, &[&expr], gave_up, |id, mtime, name, parent| {
                if let Some(k) = plan.class_text(name, parent) {
                    tops.push(k, (mtime, id));
                }
            })?;
        }
        self.take_all(tops.exact.into_sorted(), MatchKind::Exact);
        self.take_all(tops.prefix.into_sorted(), MatchKind::Prefix);
        self.take_all(tops.sub.into_sorted(), MatchKind::Substring);
        self.take_all(tops.path.into_sorted(), MatchKind::Path);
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
            "SELECT e.id, e.mtime, e.name, e.parent, e.nkey, e.category, e.size, e.flags \
             FROM entries e INDEXED BY entries_mtime \
             WHERE e.name <> ''{} ORDER BY e.mtime DESC, e.id",
            self.filters.mtime_sql
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query([])?;
        let mut visited = 0usize;
        loop {
            let r = match rows.next() {
                Ok(Some(r)) => r,
                Ok(None) => return Ok(WalkEnd::Done),
                Err(e) if is_interrupt(&e) => return Ok(WalkEnd::OutOfTime),
                Err(e) => return Err(e),
            };
            visited += 1;
            if max_visits.is_some_and(|m| visited > m) {
                return Ok(WalkEnd::GaveUp);
            }
            if self.tick(visited, self.deadline) {
                return Ok(WalkEnd::OutOfTime);
            }
            let id: i64 = r.get(0)?;
            if self.seen.contains(&id) || !self.filters.row_ok(r.get(4)?, r.get(5)?, r.get(6)?) {
                continue;
            }
            let mtime: Option<i64> = r.get(1)?;
            let name = r.get_ref(2)?.as_str().unwrap_or_default();
            let parent = r.get_ref(3)?.as_str().unwrap_or_default();
            if self.filters.exclude_hidden
                && is_hidden(&self.filters.roots, r.get(4)?, r.get(7)?, name, parent)
            {
                continue;
            }
            if f(id, mtime.unwrap_or(i64::MIN), name, parent) {
                return Ok(WalkEnd::Done);
            }
        }
    }

    /// Streams the rows of `sql` (selecting `id, mtime, name, parent`) that
    /// aren't already hits to `f`. A `timed` scan (one that follows a walk
    /// giving up, so it may have a huge number of rows) only runs for as long
    /// as the search's scan time lasts; when it doesn't last, the rest is
    /// skipped and the search is marked incomplete. What `f` has seen is
    /// kept.
    fn scan(
        &mut self,
        sql: &str,
        params: &[&dyn ToSql],
        timed: bool,
        mut f: impl FnMut(i64, i64, &str, &str),
    ) -> rusqlite::Result<()> {
        if !timed {
            // At most `T` candidates: only the search's deadline applies.
            let deadline = self.deadline;
            return self.scan_rows(sql, params, deadline, &mut f);
        }
        if self.scan_left.is_zero() {
            self.incomplete = true;
            return Ok(());
        }
        let started = Instant::now();
        let until = (started + self.scan_left).min(self.deadline);
        self.signal.set_until(until);
        let r = self.scan_rows(sql, params, until, &mut f);
        self.signal.set_until(self.deadline);
        // An interrupt that arrived as the scan ended would otherwise cut the
        // next statement short: the first statement after it clears it.
        let _ = self.conn.query_row("SELECT 1", [], |_| Ok(()));
        self.scan_left = self.scan_left.saturating_sub(started.elapsed());
        r
    }

    fn scan_rows(
        &mut self,
        sql: &str,
        params: &[&dyn ToSql],
        until: Instant,
        f: &mut impl FnMut(i64, i64, &str, &str),
    ) -> rusqlite::Result<()> {
        let mut stmt = match self.conn.prepare_cached(sql) {
            Ok(s) => s,
            Err(e) if is_interrupt(&e) => {
                self.stopped(0);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let mut rows = match stmt.query(params) {
            Ok(r) => r,
            Err(e) if is_interrupt(&e) => {
                self.stopped(0);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let mut n = 0usize;
        loop {
            let r = match rows.next() {
                Ok(Some(r)) => r,
                Ok(None) => return Ok(()),
                Err(e) if is_interrupt(&e) => {
                    self.stopped(n);
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            n += 1;
            if self.tick(n, until) {
                self.stopped(n);
                return Ok(());
            }
            let id: i64 = r.get(0)?;
            if self.seen.contains(&id) {
                continue;
            }
            let mtime: Option<i64> = r.get(1)?;
            let name = r.get_ref(2)?.as_str().unwrap_or_default();
            let parent = r.get_ref(3)?.as_str().unwrap_or_default();
            f(id, mtime.unwrap_or(i64::MIN), name, parent);
        }
    }

    /// A scan stopped after `rows` rows. The row allowance, the deadline and
    /// a departed caller stop the whole search; running out of scan time only
    /// that scan.
    fn stopped(&mut self, rows: usize) {
        if self.tuning.row_limit.is_some_and(|l| rows > l) || self.expired() {
            self.out_of_time = true;
        } else {
            self.incomplete = true;
        }
    }

    /// A count; `None` when time ran out (noted).
    fn count(&mut self, sql: &str, params: &[&dyn ToSql]) -> rusqlite::Result<Option<usize>> {
        match self
            .conn
            .prepare_cached(sql)
            .and_then(|mut s| s.query_row(params, |r| r.get::<_, i64>(0)))
        {
            Ok(n) => Ok(Some(n as usize)),
            Err(e) if is_interrupt(&e) => {
                self.out_of_time = true;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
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
    fn folds_case_accents_and_marks() {
        assert_eq!(fold("Crème Brûlée"), "creme brulee");
        assert_eq!(fold("ÅNGSTRÖM"), "angstrom");
        assert_eq!(fold("日本語"), "日本語");
        // Decomposed accents (macOS file names) fold like precomposed ones.
        assert_eq!(fold("re\u{301}sume\u{301}.pdf"), "resume.pdf");
        assert_eq!(fold("e\u{301}clair"), fold("ÉCLAIR"));
        assert_eq!(fold("n\u{303}"), "n");
        // Letters without a decomposition stay as they are (lower-cased).
        assert_eq!(fold("Øre ŁÓDŹ Ǆ"), "øre łodz ǆ");
        // Not Latin: only the case changes.
        assert_eq!(fold("ПРИВЕТ"), "привет");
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
    fn terms_are_short_by_their_folded_length() {
        // Three characters, but one is a mark the trigram index drops.
        let p = Plan::new(&q("ab\u{301}")).unwrap();
        assert_eq!(p.terms, ["ab"]);
        assert!(p.fts.is_empty());
        let p = Plan::new(&q("e\u{301}cl")).unwrap();
        assert_eq!(p.fts, ["ecl"]);
        // A word of nothing but marks is no term, and no query.
        let p = Plan::new(&q("\u{301} abc")).unwrap();
        assert_eq!(p.terms, ["abc"]);
        assert!(Plan::new(&q("\u{301}")).is_err());
        let mut f = q("\u{301}");
        f.min_size = Some(1);
        assert!(Plan::new(&f).unwrap().terms.is_empty());
    }

    #[test]
    fn short_queries_look_up_every_spelling_of_the_first_letter() {
        let ranges = Plan::new(&q("E")).unwrap().prefix_ranges();
        let lows: Vec<&str> = ranges.iter().map(|r| r.0.as_str()).collect();
        for want in ["e", "é", "É", "ê", "ẽ"] {
            assert!(lows.contains(&want), "{want} in {lows:?}");
        }
        // Long queries use the query as typed.
        let ranges = Plan::new(&q("Creme")).unwrap().prefix_ranges();
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].0, "Creme");
        let ranges = Plan::new(&q("я")).unwrap().prefix_ranges();
        let lows: Vec<&str> = ranges.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(lows, ["я", "Я"]);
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

    /// The deadline and a dropped future reach a statement that is running.
    #[test]
    fn signals_interrupt_a_running_statement() {
        let spin = |conn: &Connection| {
            conn.query_row(
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000000000) \
                 SELECT COUNT(*) FROM c",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        let started = Instant::now();
        // The interrupt.
        let signal = Arc::new(Signal::new());
        let conn = Connection::open_in_memory().unwrap();
        signal.arm(&conn, Instant::now());
        let s2 = signal.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            s2.interrupt();
        });
        let err = spin(&conn).unwrap_err();
        assert!(is_interrupt(&err), "{err:?}");
        t.join().unwrap();
        // Dropping the guard interrupts too, and disarming ends it.
        let guard = CancelOnDrop(signal.clone());
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(guard);
        });
        let err = spin(&conn).unwrap_err();
        assert!(is_interrupt(&err), "{err:?}");
        t.join().unwrap();
        assert!(signal.cancelled());
        signal.disarm();
        signal.interrupt(); // nothing to interrupt: no effect
        assert_eq!(
            conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// The watcher interrupts a statement that runs past its time, and only
    /// then; moving the time moves the interrupt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_watcher_interrupts_a_statement_past_its_time() {
        let signal = Arc::new(Signal::new());
        let s2 = signal.clone();
        let started = Instant::now();
        let job = tokio::task::spawn_blocking(move || {
            let conn = Connection::open_in_memory().unwrap();
            s2.arm(&conn, Instant::now() + Duration::from_millis(30));
            let spin = conn.query_row(
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000000000) \
                 SELECT COUNT(*) FROM c",
                [],
                |r| r.get::<_, i64>(0),
            );
            // Nothing runs past its time now: no interrupt for this one.
            s2.disarm();
            let after = conn.query_row("SELECT 7", [], |r| r.get::<_, i64>(0));
            (spin, after)
        });
        let (spin, after) = tokio::select! {
            r = job => r.unwrap(),
            _ = signal.watch() => unreachable!(),
        };
        assert!(is_interrupt(&spin.unwrap_err()));
        assert_eq!(after.unwrap(), 7);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
