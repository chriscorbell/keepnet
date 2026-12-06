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
//! so it stays small. A torn line (a crash while appending, even in the middle
//! of a multi-byte character) is ignored on its own; a journal that can't be
//! read at all is left exactly as it is, never rewritten from memory.
//! Because only what the agent journaled is ever swept, **partials left by
//! older agents (before this journal existed) stay where they are**: they
//! can't be told from a user's own files with certainty, so they are never
//! touched; a user can delete them by hand.
//!
//! **Local partials go at startup.** A `Local` partial belongs to one request
//! of one process (a quick edit, a copy within the node, a restore across
//! drives). When the process that owned it is gone it can't be resumed, so
//! [`PartialJournal::sweep_inherited_local`] removes those entries' partials
//! as soon as the next process starts.
//!
//! **Held items are the user's data, and are never swept.** A move with
//! `replace` on one filesystem (see `copy::move_replacing`) first renames the
//! *source* to a partial name next to the destination, so that everything that
//! can fail happens before the old destination item is trashed. That staged
//! item is the user's file or folder, not a scratch copy. It is journaled as
//! [`Owner::Held`] (with where it came from and where it is going), fsynced
//! before the rename, and forgotten once it is renamed into place or put
//! back. If the process dies in between, [`PartialJournal::recover_held`]
//! gives the item back at the next start (see there for the rule). No sweep
//! ever removes a held entry's item.
//!
//! **A journal from a newer agent is kept, not interpreted.** A line this
//! agent can't read (an owner kind or an operation added later) is not
//! discarded: it is carried through every rewrite untouched, so it never
//! turns into a deletion and an agent upgraded again later still sees it. An
//! unreadable line never removes a readable `held` entry for the same path
//! (both are kept). A torn last line (not JSON) is dropped, and a torn line
//! never swallows the line after it: when the file doesn't end in a newline
//! (or a write failed), the next append starts on a new line. An *older* agent
//! that reads a `held` line it doesn't know drops it at its first compaction,
//! so it forgets the entry (the item itself is never removed, but it is no
//! longer recovered if it was staged then). Don't run an older agent on a
//! state folder with a staged item.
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

use super::fsutil;
use super::guard::WriteGuard;
use super::receive::remove_stage;
use super::{Work, WriteCtx, blocking};
use crate::dispatch::{Ctx, Out, respond};
use crate::private::{create_private_dir, open_private};
use keepnet_proto::ErrorBody;
use keepnet_proto::agent::AgentResponse;
use keepnet_proto::agent::partials::PartialsRequest;
use keepnet_proto::agent::partials::PartialsResponse;
use keepnet_proto::names::{self, PARTIAL_PREFIX};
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
    /// The user's own item, staged under this partial name by a move that
    /// replaces `dest` and meant to end up at `dest` (or back at `origin`).
    /// Never removed by a sweep; given back by [`PartialJournal::recover_held`].
    Held { origin: PathBuf, dest: PathBuf },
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
    Held,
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
    /// For a held item: where it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    /// For a held item: where the move was taking it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dest: Option<String>,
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
    /// Add lines this version can't read (a newer format), by path or, with
    /// no path, by the line itself. Rewritten as they are, never acted on.
    opaque: HashMap<String, String>,
    /// Whether the file may be rewritten from what is in memory (not after a
    /// read that failed: the file holds entries this process never saw).
    rewrite: bool,
    /// Whether the file may end in a partial line (a write failed, or the
    /// file didn't end in a newline when it was opened): the next append
    /// starts on a fresh line so it can't be glued onto the fragment.
    torn: bool,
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
    /// `Held` entries found in the file at startup: items an earlier process
    /// had staged and may not have finished moving.
    inherited_held: Mutex<Vec<Record>>,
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
        let mut opaque: HashMap<String, String> = HashMap::new();
        // Lines are read as bytes: one that isn't valid UTF-8 (a torn write
        // inside a multi-byte character) is skipped alone instead of making
        // the whole file unreadable.
        let mut readable = true;
        match std::fs::read(path) {
            Ok(bytes) => {
                for line in bytes.split(|b| *b == b'\n') {
                    let Ok(line) = std::str::from_utf8(line) else {
                        continue;
                    };
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Line>(line) {
                        Ok(Line::Add(record)) => {
                            opaque.remove(&record.path);
                            let touched = record.at;
                            entries.insert(record.path.clone(), Entry { record, touched });
                        }
                        Ok(Line::Del { path }) => {
                            entries.remove(&path);
                            opaque.remove(&path);
                        }
                        Err(_) => {
                            // From a newer format: keep it as it is. A torn
                            // last line (not JSON) is dropped.
                            if let Some(key) = unreadable_line_key(line) {
                                // Never drop a held item's entry for it: the
                                // item is the user's data, so both are kept.
                                if !entries
                                    .get(&key)
                                    .is_some_and(|e| e.record.kind == Kind::Held)
                                {
                                    entries.remove(&key);
                                }
                                opaque.insert(key, line.to_string());
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                // Not knowing what is in the file is not the same as it being
                // empty: it is left exactly as it is (never rewritten from
                // what this process knows), and new entries are appended.
                tracing::warn!(
                    "cannot read the partial journal {}: {e}; leaving the file as it is",
                    path.display()
                );
                readable = false;
            }
        }
        let inherited: Vec<Record> = entries
            .values()
            .filter(|e| e.record.kind == Kind::Local)
            .map(|e| e.record.clone())
            .collect();
        let held: Vec<Record> = entries
            .values()
            .filter(|e| e.record.kind == Kind::Held)
            .map(|e| e.record.clone())
            .collect();
        let journal = Self::build(Some(path.to_path_buf()), grace, entries, inherited);
        *journal
            .inherited_held
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = held;
        {
            let mut inner = journal.lock();
            inner.opaque = opaque;
            inner.rewrite = readable;
        }
        if readable {
            journal.compact();
        }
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
                opaque: HashMap::new(),
                rewrite: true,
                torn: false,
            }),
            inherited: Mutex::new(inherited),
            inherited_held: Mutex::new(Vec::new()),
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
        self.record_entry(path, owner, shape, at);
    }

    /// Journals the user's item that is about to be staged at `staged` (see
    /// [`Owner::Held`]). The line is fsynced when this returns `true`, and
    /// the caller must not rename anything before that. `false`: the journal
    /// is meant to be saved but couldn't be written, so the item would not be
    /// found again after a crash; stage nothing and use a method that never
    /// hides the user's item (copy first). A journal that isn't saved
    /// anywhere by design (memory only) answers `true`. Never refused for
    /// being full.
    pub fn record_held(&self, staged: &Path, origin: &Path, dest: &Path, shape: Shape) -> bool {
        let owner = Owner::Held {
            origin: origin.to_path_buf(),
            dest: dest.to_path_buf(),
        };
        self.record_entry(staged, &owner, shape, now_ms())
    }

    /// Journals `path`; `true` when that is durable (or can't be, by design).
    fn record_entry(&self, path: &Path, owner: &Owner, shape: Shape, at: i64) -> bool {
        let (Some(path), Some(extra)) = (path.to_str(), owner_extra(owner)) else {
            // Wire paths are UTF-8; anything else isn't ours.
            return matches!(owner, Owner::Local | Owner::Upload(_) | Owner::Receive(_));
        };
        let (kind, id) = match owner {
            Owner::Upload(id) => (Kind::Upload, Some(id.clone())),
            Owner::Receive(id) => (Kind::Receive, Some(id.clone())),
            Owner::Local => (Kind::Local, None),
            Owner::Held { .. } => (Kind::Held, None),
        };
        let record = Record {
            path: path.to_string(),
            kind,
            id,
            shape,
            at,
            origin: extra.0,
            dest: extra.1,
        };
        let mut inner = self.lock();
        if let Some(existing) = inner.entries.get_mut(path) {
            // Resumed: the same partial again.
            if existing.record.kind == record.kind
                && existing.record.id == record.id
                && existing.record.shape == record.shape
                && existing.record.origin == record.origin
                && existing.record.dest == record.dest
            {
                existing.touched = existing.touched.max(at);
                return true;
            }
        } else if inner.entries.len() >= MAX_ENTRIES && kind != Kind::Held {
            tracing::warn!(
                "the partial journal is full ({MAX_ENTRIES} entries); {path} won't be swept"
            );
            return true;
        }
        let durable = self.append(&mut inner, &Line::Add(record.clone()), true);
        if !durable && kind == Kind::Held {
            // The caller won't stage anything: no entry for an item that never
            // moved (a leftover line on disk finds nothing at the staged name
            // and is dropped at the next start). Best effort to cancel it.
            self.append(
                &mut inner,
                &Line::Del {
                    path: path.to_string(),
                },
                false,
            );
            return false;
        }
        inner.entries.insert(
            path.to_string(),
            Entry {
                touched: at,
                record,
            },
        );
        durable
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

    /// Drops the append handle so the next write has to open the file again
    /// (tests of a journal that can't be written).
    #[cfg(test)]
    pub fn break_writer_for_tests(&self) {
        self.lock().writer = None;
    }

    /// Whether `path` is journaled (tests).
    pub fn contains(&self, path: &Path) -> bool {
        path.to_str()
            .is_some_and(|p| self.lock().entries.contains_key(p))
    }

    /// Appends a line. `true` when it is written (and synced, if `durable`),
    /// or when there is no file by design.
    fn append(&self, inner: &mut Inner, line: &Line, durable: bool) -> bool {
        let Some(path) = &self.file else { return true };
        if inner.writer.is_none() {
            let created = !path.exists();
            inner.writer = open_append(path).ok();
            if inner.writer.is_some() {
                // The file may end in a fragment (a crash, or a failed write
                // in an earlier process).
                inner.torn |= !ends_with_newline(path);
                if created && let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    let _ = fsutil::sync_dir(dir);
                }
            }
        }
        let Some(writer) = inner.writer.as_mut() else {
            self.complain(format_args!("cannot open the journal {}", path.display()));
            return false;
        };
        let mut text = String::new();
        if inner.torn {
            // Blank lines are skipped when reading.
            text.push('\n');
        }
        text.push_str(&serde_json::to_string(line).unwrap_or_default());
        text.push('\n');
        let written = writer
            .write_all(text.as_bytes())
            .and_then(|()| if durable { writer.sync_data() } else { Ok(()) });
        match written {
            Ok(()) => {
                inner.lines += 1;
                inner.torn = false;
                self.complained.store(false, Ordering::Relaxed);
                true
            }
            Err(e) => {
                inner.writer = None;
                inner.torn = true;
                self.complain(format_args!(
                    "cannot write the journal {}: {e}",
                    path.display()
                ));
                false
            }
        }
    }

    fn complain(&self, what: std::fmt::Arguments<'_>) {
        if !self.complained.swap(true, Ordering::Relaxed) {
            tracing::warn!("partial journal: {what}; partials made now won't survive a restart");
        }
    }

    fn compact_if_needed(&self, inner: &mut Inner) {
        if self.file.is_some()
            && inner.rewrite
            && inner.lines > 2 * (inner.entries.len() + inner.opaque.len()) + 256
        {
            self.compact_locked(inner);
        }
    }

    /// Rewrites the file with the live entries only.
    fn compact(&self) {
        let mut inner = self.lock();
        if inner.rewrite {
            self.compact_locked(&mut inner);
        }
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
                for line in inner.opaque.values() {
                    text.push_str(line);
                    text.push('\n');
                }
                f.write_all(text.as_bytes())?;
                f.sync_all()?;
                drop(f);
                std::fs::rename(&tmp, path)?;
                // Make the rename itself durable.
                let _ = fsutil::sync_dir(&dir);
                Ok(())
            })();
            if written.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            Ok(written?)
        })();
        match result {
            Ok(()) => {
                inner.lines = inner.entries.len() + inner.opaque.len();
                inner.writer = open_append(path).ok();
                // The new file ends in a newline (or is empty).
                inner.torn = false;
            }
            Err(e) => {
                // Back off: without this the next removal would try the whole
                // rewrite (and its fsync) again, and so would every one after.
                inner.lines = inner.entries.len() + inner.opaque.len();
                self.complain(format_args!("cannot rewrite {}: {e:#}", path.display()));
            }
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
        let mut blocked = Vec::new();
        for record in records {
            let path = PathBuf::from(&record.path);
            match remove_journaled(&path, &record, guard, None) {
                Removal::Removed => {
                    self.forget(&path);
                    removed += 1;
                }
                Removal::Gone | Removal::Changed => self.forget(&path),
                Removal::Kept => {
                    kept += 1;
                    if protected(&path) {
                        blocked.push(record);
                    }
                }
            }
        }
        // Held back by macOS privacy protection: a later connect (after the
        // grant is picked up) tries again.
        self.inherited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(blocked);
        (removed, kept)
    }

    /// Gives back the user's items that a move with `replace` had staged
    /// under a partial name (see [`Owner::Held`]) when an earlier process
    /// died. Call once at startup. Returns what was done.
    ///
    /// For each staged item that is still there (whatever its shape now: the
    /// name is random, so it is the item, and a rename moves a link itself,
    /// never what it points at), the first of these that is free and not under
    /// a read-only path wins, with a no-replace rename and an fsync of the
    /// folders involved:
    ///
    /// 1. **Back to where it came from** (`origin`). This undoes the staging
    ///    rename, which is the one step known to be safe whatever else
    ///    happened: the item is where the user last saw it, nothing visible
    ///    changes, and nothing is guessed. If the old destination item was
    ///    already in the trash, it is still there to restore.
    /// 2. **To where the move was going** (`dest`). If `origin` is taken (or
    ///    unusable) the item can't be given back there, and `dest` being free
    ///    means the old item there is already gone (trashed by this very
    ///    move), so finishing the move is what the user asked for. When `dest`
    ///    is still taken the old item wasn't trashed yet, and it is never
    ///    replaced here.
    /// 3. **Under a visible name** (`name (recovered)`, then
    ///    `name (recovered 2)` and so on) next to `origin`, or next to `dest`
    ///    when the folder of `origin` can't be used. Never a hidden name: the
    ///    indexer and the UI would not show it, which is the bug this fixes.
    ///
    /// The staged item sits in the destination's folder, so that folder must
    /// be writable now; if it is under a read-only path (the config may have
    /// changed since) or nothing worked, the item stays where it is and the
    /// entry stays journaled for the next start. Every target goes through
    /// the write guard too: a read-only `origin` is skipped, not written to.
    pub fn recover_held(&self, guard: &WriteGuard) -> HeldCounts {
        let records = std::mem::take(
            &mut *self
                .inherited_held
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let mut counts = HeldCounts::default();
        let mut blocked = Vec::new();
        for record in records {
            let staged = PathBuf::from(&record.path);
            match recover_one(&staged, &record, guard) {
                Recovery::To(Place::Origin) => counts.to_origin += 1,
                Recovery::To(Place::Dest) => counts.to_dest += 1,
                Recovery::To(Place::Renamed) => counts.renamed += 1,
                Recovery::Gone | Recovery::Changed => counts.dropped += 1,
                Recovery::Kept => {
                    counts.kept += 1;
                    // Held back by macOS privacy protection: a later connect
                    // (after the grant is picked up) tries again.
                    if protected(&staged) {
                        blocked.push(record);
                    }
                    continue;
                }
            }
            self.forget(&staged);
        }
        self.inherited_held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(blocked);
        counts
    }

    /// The entry for `path` as it is now, if it is still journaled.
    fn current(&self, path: &str) -> Option<(Record, i64)> {
        self.lock()
            .entries
            .get(path)
            .map(|e| (e.record.clone(), e.touched))
    }

    fn candidates(&self) -> Vec<(Record, i64)> {
        self.lock()
            .entries
            .values()
            .filter(|e| matches!(e.record.kind, Kind::Upload | Kind::Receive))
            .map(|e| (e.record.clone(), e.touched))
            .collect()
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Whether the file is empty or ends with a newline. A file that can't be
/// read answers `false`: the caller then starts its next line afresh, which
/// costs one blank line at most.
fn ends_with_newline(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let Ok(len) = f.seek(SeekFrom::End(0)) else {
        return false;
    };
    if len == 0 {
        return true;
    }
    let mut last = [0u8; 1];
    f.seek(SeekFrom::End(-1)).is_ok() && f.read_exact(&mut last).is_ok() && last[0] == b'\n'
}

/// The `origin` and `dest` columns of a record for `owner`. `None`: a held
/// item with a path that isn't UTF-8 (it can't be journaled).
fn owner_extra(owner: &Owner) -> Option<(Option<String>, Option<String>)> {
    match owner {
        Owner::Held { origin, dest } => Some((
            Some(origin.to_str()?.to_string()),
            Some(dest.to_str()?.to_string()),
        )),
        _ => Some((None, None)),
    }
}

/// For a journal line this version can't read: what to key it by so a later
/// removal line can drop it (its path, or the whole line). `None`: it isn't a
/// JSON object at all (a torn line), which is dropped.
fn unreadable_line_key(line: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    Some(
        object
            .get("path")
            .and_then(|p| p.as_str())
            .map_or_else(|| line.to_string(), str::to_string),
    )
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

/// What [`PartialJournal::recover_held`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HeldCounts {
    /// Given back at the place they came from.
    pub to_origin: u32,
    /// Moved on to where the move was going.
    pub to_dest: u32,
    /// Given a visible `(recovered)` name.
    pub renamed: u32,
    /// Entries dropped: the item was already gone, or the entry is for a path
    /// that isn't a partial name (never touched).
    pub dropped: u32,
    /// Still staged: no usable place, or the folder is read-only. Kept
    /// journaled for the next start.
    pub kept: u32,
}

impl HeldCounts {
    pub fn recovered(&self) -> u32 {
        self.to_origin + self.to_dest + self.renamed
    }
}

enum Place {
    Origin,
    Dest,
    Renamed,
}

enum Recovery {
    To(Place),
    /// The staged item is gone (the move had finished).
    Gone,
    /// The entry doesn't name a partial (left alone, never touched).
    Changed,
    Kept,
}

/// The longest file name, in bytes, that filesystems accept.
const MAX_NAME_BYTES: usize = 255;

/// How many `(recovered N)` names to try.
const MAX_RECOVERED: u32 = 1000;

/// `name (recovered)` / `name (recovered 2)`, keeping the extension in the
/// right place the way the keep-both names do.
fn recovered_name(name: &str, n: u32, is_dir: bool) -> String {
    const MARK: u32 = u32::MAX;
    let numbered = names::numbered_name(name, MARK, is_dir);
    let tag = format!(" ({MARK})");
    let label = if n <= 1 {
        " (recovered)".to_string()
    } else {
        format!(" (recovered {n})")
    };
    let (head, tail) = match numbered.rfind(&tag) {
        Some(i) => (&numbered[..i], &numbered[i + tag.len()..]),
        None => (name, ""),
    };
    // The stem gives way so the whole name fits (on a char boundary, keeping
    // the extension); an extension too long to keep goes before the stem does.
    let tail = if label.len() + tail.len() >= MAX_NAME_BYTES {
        ""
    } else {
        tail
    };
    let room = MAX_NAME_BYTES - label.len() - tail.len();
    let mut end = head.len().min(room);
    while !head.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{label}{tail}", &head[..end])
}

/// Renames the staged item to `target` unless that is taken or unusable.
enum Attempt {
    Done,
    Taken,
    Unusable,
}

fn attempt(staged: &Path, target: &Path, guard: &WriteGuard) -> Attempt {
    // Never rename into a macOS-protected folder while Full Disk Access isn't
    // detected (macOS would ask on screen); the entry stays journaled.
    if guard.is_read_only_native(target) || protected(target) {
        return Attempt::Unusable;
    }
    match fsutil::rename_noreplace(staged, target) {
        Ok(()) => {
            for dir in [target.parent(), staged.parent()].into_iter().flatten() {
                let _ = fsutil::sync_dir(dir);
            }
            Attempt::Done
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Attempt::Taken,
        Err(_) => Attempt::Unusable,
    }
}

fn recover_one(staged: &Path, record: &Record, guard: &WriteGuard) -> Recovery {
    let named_partial = staged
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(PARTIAL_PREFIX));
    let (Some(origin), Some(dest)) = (
        record.origin.as_deref().map(PathBuf::from),
        record.dest.as_deref().map(PathBuf::from),
    ) else {
        // The item may be right there, and the entry is all that says so:
        // keep it, never forget it.
        tracing::warn!(
            "the held entry for {} has no origin or destination; leaving it",
            staged.display()
        );
        return Recovery::Kept;
    };
    if !named_partial {
        tracing::warn!(
            "the held entry {} doesn't have a partial name; leaving it",
            staged.display()
        );
        return Recovery::Changed;
    }
    // Protected places aren't looked at at all while Full Disk Access isn't
    // detected: the entry stays journaled until the grant is there.
    if protected(staged) {
        tracing::info!(
            "{} is in a macOS-protected folder and Full Disk Access isn't granted; leaving it",
            staged.display()
        );
        return Recovery::Kept;
    }
    let meta = match std::fs::symlink_metadata(staged) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Recovery::Gone,
        Err(e) => {
            tracing::warn!("cannot look at the held item {}: {e}", staged.display());
            return Recovery::Kept;
        }
    };
    // Whatever is at the (random) staged name is the user's item: the entry
    // names it, and a rename moves the entry itself, never what a link points
    // at. So the journaled shape isn't compared: the item may have been
    // swapped for another of a different kind, and it is still given back.
    let shape = Shape::of(&meta);
    if guard.is_read_only_native(staged) {
        tracing::warn!(
            "{} holds one of your items but sits under a read-only path; leaving it",
            staged.display()
        );
        return Recovery::Kept;
    }
    match attempt(staged, &origin, guard) {
        Attempt::Done => {
            tracing::info!(
                "put {} back after an interrupted move (it was staged at {})",
                origin.display(),
                staged.display()
            );
            return Recovery::To(Place::Origin);
        }
        Attempt::Taken | Attempt::Unusable => {}
    }
    if matches!(attempt(staged, &dest, guard), Attempt::Done) {
        tracing::info!(
            "finished an interrupted move to {} (the item was staged at {})",
            dest.display(),
            staged.display()
        );
        return Recovery::To(Place::Dest);
    }
    let is_dir = shape == Shape::Dir;
    let name = origin
        .file_name()
        .or_else(|| dest.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("item");
    for folder in [origin.parent(), dest.parent()].into_iter().flatten() {
        for n in 1..=MAX_RECOVERED {
            let target = folder.join(recovered_name(name, n, is_dir));
            match attempt(staged, &target, guard) {
                Attempt::Done => {
                    tracing::warn!(
                        "both {} and {} were taken after an interrupted move; \
                         your item is now at {}",
                        origin.display(),
                        dest.display(),
                        target.display()
                    );
                    return Recovery::To(Place::Renamed);
                }
                Attempt::Taken => {}
                Attempt::Unusable => break,
            }
        }
    }
    tracing::warn!(
        "couldn't find a place for {} (it came from {}); it stays where it is",
        staged.display(),
        origin.display()
    );
    Recovery::Kept
}

/// True when `path` is in a macOS-protected location and Full Disk Access
/// isn't detected: nothing in or behind it may be opened, listed, statted,
/// renamed or removed. Judged without touching anything inside the place.
fn protected(path: &Path) -> bool {
    crate::tcc::blocked_native(path).is_some()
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
    // Never look inside a macOS-protected folder without Full Disk Access;
    // the entry stays journaled until the grant is there.
    if protected(path) {
        return Removal::Kept;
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
    // The same removal for every shape: it never follows a link and, where a
    // file carries the read-only attribute (a receive stage keeps its
    // source's), clears it first.
    let removed = remove_stage(path, &Work::new()).map_err(|e| io::Error::other(e.message));
    match removed {
        Ok(()) => Removal::Removed,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Removal::Gone,
        Err(e) => {
            tracing::warn!("couldn't remove the stale partial {}: {e}", path.display());
            Removal::Kept
        }
    }
}

/// What [`recheck`] found.
#[derive(Debug, PartialEq, Eq)]
enum Recheck {
    /// No longer journaled: finished or removed meanwhile.
    Gone,
    /// Journaled again as something else (another owner or shape).
    Changed,
    /// Touched since the candidates were listed.
    Fresh,
    /// Still the same entry and still past the grace period.
    Due,
}

fn recheck(journal: &PartialJournal, listed: &Record, grace_ms: i64, now_ms: i64) -> Recheck {
    let Some((now, touched)) = journal.current(&listed.path) else {
        return Recheck::Gone;
    };
    if now.kind != listed.kind || now.id != listed.id || now.shape != listed.shape {
        return Recheck::Changed;
    }
    if now_ms.saturating_sub(touched) < grace_ms {
        return Recheck::Fresh;
    }
    Recheck::Due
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
        // In a protected place without Full Disk Access: not touched, and
        // it stays journaled until the grant is there.
        if protected(&path) {
            counts.kept += 1;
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
        // What was true when the candidates were listed may not be now: a
        // request may have touched the partial, finished it or started it
        // over while this sweep was waiting for its turn. Look again under
        // the lock, and act only on what is still due.
        match recheck(journal, &record, grace_ms, now_ms) {
            Recheck::Gone => continue,
            Recheck::Changed | Recheck::Fresh => {
                counts.kept += 1;
                continue;
            }
            Recheck::Due => {}
        }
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
    // The sweep visits the partial files of every mount the agent has written
    // to: its own key, in the long pool (see [`crate::ops::gate`]).
    let scope =
        crate::ops::gate::Scope::named(crate::ops::gate::Class::Long, "the partial-file sweep");
    let run = scope.run(sweep(&ctx.write, live_uploads, live_receives, now_ms()));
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

#[cfg(test)]
mod held_tests;
#[cfg(test)]
mod journal_tests;
#[cfg(test)]
mod tests;
