//! The partial journal and the sweep of stale partials.
//!
//! Uploads, copies between nodes, quick edits and copies within the node
//! build their data in a hidden `.keepnet-partial-*` file or folder next to
//! the target. Uploads and receives keep theirs across an agent restart so
//! the work can resume. Nothing used to remove one whose job is gone for
//! good: the hub's rows lost (a restored database, a node enrolled again
//! under a new id), a crash halfway through an abort, a quick edit or a copy
//! that the process never finished.
//!
//! # Design
//!
//! **A journal of what the agent made.** Every partial the agent creates is
//! written to a small journal in its state folder (`partials.journal`, next
//! to the config file) *before* it is created on disk, and dropped from it
//! once the partial is renamed into place or removed. An entry holds the
//! absolute path, who owns the partial ([`Owner`]: an upload id, a receive
//! id, or `Local` for a partial a single request builds and finishes itself),
//! what it was ([`Shape`]: file, folder or link) and when it was created.
//! The journal is JSON lines, appended and fsynced for an addition, appended
//! for a removal, and rewritten (temp file and rename) when the process
//! starts and whenever the file has grown to more than twice its live size,
//! so it stays small. A torn last line (a crash while appending) is ignored.
//! Because only what the agent journaled is ever swept, **partials left by
//! older agents (before this journal existed) stay where they are**: they
//! can't be told from a user's own files with certainty, so they are never
//! touched; a user can delete them by hand.
//!
//! **Local partials go at startup.** A `Local` partial belongs to one request
//! of one process (a quick edit, a copy within the node, a restore across
//! drives). When the process that owned it is gone it can't be resumed, so
//! [`PartialJournal::sweep_inherited_local`] removes those entries' partials
//! as soon as the next process starts. A move that stages the *source* under
//! a partial name (see `copy::move_replacing`) is deliberately **not**
//! journaled: that item is the user's data, not a scratch copy, and must
//! never be removed by a sweep.
//!
//! **Upload and receive partials go when no job owns them.** The hub sends
//! the ids it still considers live on this node ([`sweep`], request
//! `partials` / `sweep`). The agent removes a journaled upload or receive
//! partial only when *all* of this holds:
//!
//! - its id is not in the hub's list;
//! - it was last touched at least the grace period ago ([`GRACE`]): this
//!   covers a job the hub created after it built its list (the agent
//!   journals a partial before the hub even has a row for it), a request
//!   still running on an older connection, and a clock-skewed hub; the
//!   timestamp moves forward whenever the upload or receive is opened or
//!   fed another chunk;
//! - no request is working on that id right now (the upload lock is free,
//!   and the sweep holds it while it removes);
//! - the path still exists, has the journaled name `.keepnet-partial-<id>`
//!   and is still the journaled shape (a file where a file was recorded: a
//!   symlink, or a folder someone put there since, is left alone and the
//!   entry dropped);
//! - the path isn't under a read-only path (re-checked now with the write
//!   guard: the config may have changed since the partial was made).
//!
//! The grace period is the agent's own constant, not something the hub
//! sends, so a hub can never shorten it. It is six hours because that is
//! far longer than any request, retry or reconnect storm (so a live job is
//! never hit by a race) and short enough that a dead job's partial doesn't
//! sit around for days. Removal never follows a symlink and refuses to
//! recurse through one.
//!
//! An agent only sweeps by id when a hub sent it the lists: an older hub
//! never sends the request, so the agent never guesses which ids are dead.

use super::guard::WriteGuard;
use super::receive::remove_stage;
use super::{Work, WriteCtx, blocking};
use crate::dispatch::{Ctx, Out, respond};
use crate::private::{create_private_dir, open_private};
use keepnet_proto::ErrorBody;
use keepnet_proto::agent::AgentResponse;
use keepnet_proto::agent::partials::PartialsRequest;
use keepnet_proto::agent::partials::PartialsResponse;
use keepnet_proto::names::PARTIAL_PREFIX;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long an upload or receive partial must have been untouched before a
/// sweep may remove it. See the module docs for why.
pub const GRACE: Duration = Duration::from_secs(6 * 60 * 60);

/// How often a long sweep tells the hub it is still working.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

/// The journal's file name, in the agent's state folder.
pub const JOURNAL_FILE: &str = "partials.journal";

/// The most live entries the journal keeps. Entries only exist for partials
/// that are in flight or abandoned, so this is far beyond normal use; past
/// it, new partials are made unjournaled (and so never swept).
const MAX_ENTRIES: usize = 50_000;

/// Where the journal lives for a given config path.
pub fn journal_path(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(JOURNAL_FILE),
        _ => PathBuf::from(JOURNAL_FILE),
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Who a journaled partial belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// `<folder>/.keepnet-partial-<upload id>`, a file.
    Upload(String),
    /// `<folder>/.keepnet-partial-<receive id>`, a file or a folder.
    Receive(String),
    /// A scratch copy one request builds and finishes by itself.
    Local,
}

/// What a partial is on disk (never followed through links).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    File,
    Dir,
    Link,
}

impl Shape {
    /// The shape of an entry from its `symlink_metadata`.
    pub fn of(meta: &Metadata) -> Shape {
        if meta.file_type().is_symlink() {
            Shape::Link
        } else if meta.is_dir() {
            Shape::Dir
        } else {
            Shape::File
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Upload,
    Receive,
    Local,
}

/// One journal line.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Line {
    Add(Record),
    Del { path: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    path: String,
    kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    shape: Shape,
    /// When it was created (ms since the epoch).
    at: i64,
}

struct Entry {
    record: Record,
    /// Last activity, in memory only (starts at the creation time).
    touched: i64,
}

struct Inner {
    entries: HashMap<String, Entry>,
    /// Append handle (`None`: memory only, or the file couldn't be opened).
    writer: Option<File>,
    /// Lines in the file (to know when to compact).
    lines: usize,
}

/// What a sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepCounts {
    pub removed_uploads: u32,
    pub removed_receives: u32,
    pub forgotten: u32,
    pub kept: u32,
}

impl SweepCounts {
    pub fn response(self) -> PartialsResponse {
        PartialsResponse::Swept {
            removed_uploads: self.removed_uploads,
            removed_receives: self.removed_receives,
            forgotten: self.forgotten,
            kept: self.kept,
        }
    }
}

/// The agent's record of the partials it made. One per agent process,
/// shared by every connection.
pub struct PartialJournal {
    file: Option<PathBuf>,
    grace: Duration,
    inner: Mutex<Inner>,
    /// `Local` entries found in the file at startup: made by a process that
    /// is gone.
    inherited: Mutex<Vec<Record>>,
    /// Whether a write failure was already logged (once per streak).
    complained: AtomicBool,
}

impl Default for PartialJournal {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PartialJournal {
    /// A journal that isn't saved anywhere: partials are tracked for the life
    /// of the process only (tests, and a state folder that can't be used).
    pub fn in_memory() -> Self {
        Self::build(None, GRACE, HashMap::new(), Vec::new())
    }

    /// Like [`Self::in_memory`] with another grace period (tests).
    pub fn in_memory_with_grace(grace: Duration) -> Self {
        Self::build(None, grace, HashMap::new(), Vec::new())
    }

    /// Opens (creating it if needed) the journal at `path`, rewriting it
    /// compactly. A file that can't be read or written is logged and the
    /// journal then works in memory.
    pub fn open(path: &Path, grace: Duration) -> Self {
        let mut entries: HashMap<String, Entry> = HashMap::new();
        match std::fs::read_to_string(path) {
            Ok(text) => {
                for line in text.lines() {
                    // A torn last line, or one from a newer format: skip it.
                    match serde_json::from_str::<Line>(line) {
                        Ok(Line::Add(record)) => {
                            let touched = record.at;
                            entries.insert(record.path.clone(), Entry { record, touched });
                        }
                        Ok(Line::Del { path }) => {
                            entries.remove(&path);
                        }
                        Err(_) => {}
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("cannot read the partial journal {}: {e}", path.display()),
        }
        let inherited: Vec<Record> = entries
            .values()
            .filter(|e| e.record.kind == Kind::Local)
            .map(|e| e.record.clone())
            .collect();
        let journal = Self::build(Some(path.to_path_buf()), grace, entries, inherited);
        journal.compact();
        journal
    }

    fn build(
        file: Option<PathBuf>,
        grace: Duration,
        entries: HashMap<String, Entry>,
        inherited: Vec<Record>,
    ) -> Self {
        Self {
            file,
            grace,
            inner: Mutex::new(Inner {
                entries,
                writer: None,
                lines: 0,
            }),
            inherited: Mutex::new(inherited),
            complained: AtomicBool::new(false),
        }
    }

    /// The grace period a sweep applies.
    pub fn grace(&self) -> Duration {
        self.grace
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Journals a partial that is about to be created at `path`. Durable
    /// when it returns. A journal that can't be written doesn't stop the
    /// work: the partial just won't be swept after a restart.
    pub fn record(&self, path: &Path, owner: &Owner, shape: Shape) {
        self.record_at(path, owner, shape, now_ms());
    }

    /// [`Self::record`] with an explicit creation time (tests).
    pub fn record_at(&self, path: &Path, owner: &Owner, shape: Shape, at: i64) {
        let Some(path) = path.to_str() else {
            // Wire paths are UTF-8; anything else isn't ours.
            return;
        };
        let (kind, id) = match owner {
            Owner::Upload(id) => (Kind::Upload, Some(id.clone())),
            Owner::Receive(id) => (Kind::Receive, Some(id.clone())),
            Owner::Local => (Kind::Local, None),
        };
        let record = Record {
            path: path.to_string(),
            kind,
            id,
            shape,
            at,
        };
        let mut inner = self.lock();
        if let Some(existing) = inner.entries.get_mut(path) {
            // Resumed: the same partial again.
            if existing.record.kind == record.kind
                && existing.record.id == record.id
                && existing.record.shape == record.shape
            {
                existing.touched = existing.touched.max(at);
                return;
            }
        } else if inner.entries.len() >= MAX_ENTRIES {
            tracing::warn!(
                "the partial journal is full ({MAX_ENTRIES} entries); {path} won't be swept"
            );
            return;
        }
        self.append(&mut inner, &Line::Add(record.clone()), true);
        inner.entries.insert(
            path.to_string(),
            Entry {
                touched: at,
                record,
            },
        );
    }

    /// Drops the entry for `path`: it was renamed into place or removed.
    pub fn forget(&self, path: &Path) {
        let Some(path) = path.to_str() else { return };
        let mut inner = self.lock();
        if inner.entries.remove(path).is_some() {
            self.append(
                &mut inner,
                &Line::Del {
                    path: path.to_string(),
                },
                false,
            );
            self.compact_if_needed(&mut inner);
        }
    }

    /// Notes activity on a partial (memory only): a sweep leaves it alone for
    /// another grace period.
    pub fn touch(&self, path: &Path) {
        let Some(path) = path.to_str() else { return };
        if let Some(e) = self.lock().entries.get_mut(path) {
            e.touched = e.touched.max(now_ms());
        }
    }

    /// Journals a scratch partial and forgets it again when the returned
    /// guard drops (after the caller renamed or removed the partial).
    pub fn local(self: &Arc<Self>, path: &Path, shape: Shape) -> LocalPartial {
        self.record(path, &Owner::Local, shape);
        LocalPartial {
            journal: self.clone(),
            path: path.to_path_buf(),
        }
    }

    /// How many partials are journaled.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `path` is journaled (tests).
    pub fn contains(&self, path: &Path) -> bool {
        path.to_str()
            .is_some_and(|p| self.lock().entries.contains_key(p))
    }

    fn append(&self, inner: &mut Inner, line: &Line, durable: bool) {
        let Some(path) = &self.file else { return };
        if inner.writer.is_none() {
            inner.writer = open_append(path).ok();
        }
        let Some(writer) = inner.writer.as_mut() else {
            self.complain(format_args!("cannot open the journal {}", path.display()));
            return;
        };
        let mut text = serde_json::to_string(line).unwrap_or_default();
        text.push('\n');
        let written = writer
            .write_all(text.as_bytes())
            .and_then(|()| if durable { writer.sync_data() } else { Ok(()) });
        match written {
            Ok(()) => {
                inner.lines += 1;
                self.complained.store(false, Ordering::Relaxed);
            }
            Err(e) => {
                inner.writer = None;
                self.complain(format_args!(
                    "cannot write the journal {}: {e}",
                    path.display()
                ));
            }
        }
    }

    fn complain(&self, what: std::fmt::Arguments<'_>) {
        if !self.complained.swap(true, Ordering::Relaxed) {
            tracing::warn!("partial journal: {what}; partials made now won't survive a restart");
        }
    }

    fn compact_if_needed(&self, inner: &mut Inner) {
        if self.file.is_some() && inner.lines > 2 * inner.entries.len() + 256 {
            self.compact_locked(inner);
        }
    }

    /// Rewrites the file with the live entries only.
    fn compact(&self) {
        let mut inner = self.lock();
        self.compact_locked(&mut inner);
    }

    fn compact_locked(&self, inner: &mut Inner) {
        let Some(path) = &self.file else { return };
        // Windows can't replace a file that is still open.
        inner.writer = None;
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let result = (|| -> anyhow::Result<()> {
            create_private_dir(&dir)?;
            let tmp = dir.join(format!(".{JOURNAL_FILE}.tmp-{:08x}", rand::random::<u32>()));
            let written = (|| -> io::Result<()> {
                let mut f = open_private(&tmp)?;
                let mut text = String::new();
                for e in inner.entries.values() {
                    text.push_str(&serde_json::to_string(&Line::Add(e.record.clone()))?);
                    text.push('\n');
                }
                f.write_all(text.as_bytes())?;
                f.sync_all()?;
                drop(f);
                std::fs::rename(&tmp, path)
            })();
            if written.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            Ok(written?)
        })();
        match result {
            Ok(()) => {
                inner.lines = inner.entries.len();
                inner.writer = open_append(path).ok();
            }
            Err(e) => self.complain(format_args!("cannot rewrite {}: {e:#}", path.display())),
        }
    }

    /// Removes the partials of the `Local` entries an earlier process left
    /// (see the module docs). Call once at startup. Entries that couldn't be
    /// removed stay journaled for the next start. Returns `(removed, kept)`.
    pub fn sweep_inherited_local(&self, guard: &WriteGuard) -> (u32, u32) {
        let records = std::mem::take(
            &mut *self
                .inherited
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let (mut removed, mut kept) = (0, 0);
        for record in records {
            let path = PathBuf::from(&record.path);
            match remove_journaled(&path, &record, guard, None) {
                Removal::Removed => {
                    self.forget(&path);
                    removed += 1;
                }
                Removal::Gone | Removal::Changed => self.forget(&path),
                Removal::Kept => kept += 1,
            }
        }
        (removed, kept)
    }

    fn candidates(&self) -> Vec<(Record, i64)> {
        self.lock()
            .entries
            .values()
            .filter(|e| e.record.kind != Kind::Local)
            .map(|e| (e.record.clone(), e.touched))
            .collect()
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Forgets its partial when dropped. See [`PartialJournal::local`].
pub struct LocalPartial {
    journal: Arc<PartialJournal>,
    path: PathBuf,
}

impl Drop for LocalPartial {
    fn drop(&mut self) {
        self.journal.forget(&self.path);
    }
}

/// What happened to one journaled partial.
#[derive(Debug, PartialEq, Eq)]
enum Removal {
    /// Removed now.
    Removed,
    /// Already gone.
    Gone,
    /// Something else is at that path now (left alone).
    Changed,
    /// Still there: read-only, or the removal failed.
    Kept,
}

/// Removes the partial `record` describes if it is still exactly that.
/// `id` is the owner id to match the name against, if the entry has one.
fn remove_journaled(path: &Path, record: &Record, guard: &WriteGuard, id: Option<&str>) -> Removal {
    let name_ok = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| match id {
            Some(id) => n == format!("{PARTIAL_PREFIX}-{id}"),
            None => n.starts_with(PARTIAL_PREFIX),
        });
    if !name_ok {
        tracing::warn!(
            "the journaled partial {} doesn't have a partial name; leaving it",
            path.display()
        );
        return Removal::Changed;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Removal::Gone,
        Err(e) => {
            tracing::warn!("cannot look at the partial {}: {e}", path.display());
            return Removal::Kept;
        }
    };
    if Shape::of(&meta) != record.shape {
        return Removal::Changed;
    }
    if guard.is_read_only_native(path) {
        return Removal::Kept;
    }
    let removed = match record.shape {
        Shape::Dir => remove_stage(path, &Work::new()).map_err(|e| io::Error::other(e.message)),
        Shape::File | Shape::Link => std::fs::remove_file(path),
    };
    match removed {
        Ok(()) => Removal::Removed,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Removal::Gone,
        Err(e) => {
            tracing::warn!("couldn't remove the stale partial {}: {e}", path.display());
            Removal::Kept
        }
    }
}

/// Removes the journaled upload and receive partials no job owns (see the
/// module docs). `now_ms` is the clock; `live_*` are the hub's lists.
pub fn sweep_blocking(
    ctx: &WriteCtx,
    live_uploads: &HashSet<String>,
    live_receives: &HashSet<String>,
    now_ms: i64,
) -> SweepCounts {
    let journal = &ctx.partials;
    let grace_ms = i64::try_from(journal.grace.as_millis()).unwrap_or(i64::MAX);
    let mut counts = SweepCounts::default();
    for (record, touched) in journal.candidates() {
        let path = PathBuf::from(&record.path);
        let Some(id) = record.id.as_deref() else {
            // An upload or receive entry without an id can't be matched.
            journal.forget(&path);
            counts.forgotten += 1;
            continue;
        };
        let live = if record.kind == Kind::Upload {
            live_uploads
        } else {
            live_receives
        };
        if live.contains(id) {
            continue;
        }
        if now_ms.saturating_sub(touched) < grace_ms {
            counts.kept += 1;
            continue;
        }
        // Hold the id's lock while looking and removing: a request for this
        // id that starts now waits, then finds the partial gone and starts
        // it again (journaling it afresh).
        let Some(_held) = ctx.uploads.try_acquire(id) else {
            counts.kept += 1;
            continue;
        };
        match remove_journaled(&path, &record, &ctx.guard, Some(id)) {
            Removal::Removed => {
                journal.forget(&path);
                if record.kind == Kind::Upload {
                    counts.removed_uploads += 1;
                } else {
                    counts.removed_receives += 1;
                }
            }
            Removal::Gone | Removal::Changed => {
                journal.forget(&path);
                counts.forgotten += 1;
            }
            Removal::Kept => counts.kept += 1,
        }
    }
    counts
}

/// [`sweep_blocking`] on the blocking pool.
pub async fn sweep(
    ctx: &Arc<WriteCtx>,
    live_uploads: Vec<String>,
    live_receives: Vec<String>,
    now_ms: i64,
) -> Result<SweepCounts, ErrorBody> {
    let ctx = ctx.clone();
    blocking(move || {
        let uploads: HashSet<String> = live_uploads.into_iter().collect();
        let receives: HashSet<String> = live_receives.into_iter().collect();
        Ok(sweep_blocking(&ctx, &uploads, &receives, now_ms))
    })
    .await
}

/// Serves a `partials` request: sweeps with the hub's lists and the system
/// clock, sending a progress frame every few seconds meanwhile.
pub async fn handle(ctx: &Ctx, out: &Out, id: u64, req: PartialsRequest) {
    let PartialsRequest::Sweep {
        live_uploads,
        live_receives,
    } = req;
    let run = sweep(&ctx.write, live_uploads, live_receives, now_ms());
    tokio::pin!(run);
    let every = PROGRESS_EVERY;
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let result = loop {
        tokio::select! {
            r = &mut run => break r,
            _ = ticker.tick() => {
                let progress = AgentResponse::Partials(PartialsResponse::Progress);
                if !respond(out, id, true, Ok(progress)).await {
                    return;
                }
            }
        }
    };
    if let Ok(counts) = &result
        && counts != &SweepCounts::default()
    {
        tracing::info!(
            "swept stale partial files: {} uploads and {} receives removed, {} journal entries dropped, {} kept",
            counts.removed_uploads,
            counts.removed_receives,
            counts.forgotten,
            counts.kept
        );
    }
    respond(
        out,
        id,
        false,
        result.map(|c| AgentResponse::Partials(c.response())),
    )
    .await;
}

#[cfg(all(test, unix))]
mod tests;
