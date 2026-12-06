//! Change watching with the `notify` crate.
//!
//! * Linux (inotify): one non-recursive watch per folder, added as the walk
//!   visits it, up to `max_watches` and under the kernel's
//!   `max_user_watches`. Folders past the limit are counted and covered by
//!   scheduled rescans instead.
//! * macOS and Windows (FSEvents, ReadDirectoryChangesW): one recursive watch
//!   per root; events are filtered by the scope and the ignore rules.
//!
//! The notify callback only records *which paths* changed (and a few hints)
//! into a bounded set. [`process_events`] turns that set into index changes
//! once a debounce period has passed: it looks at what is on disk now, which
//! makes duplicate, reordered and lost-detail events harmless.

use super::scope::{Scope, is_within};
use crate::ops::fs::index_entry;
use crate::paths::{self, Target};
use keepnet_proto::agent::index::IndexChange;
use keepnet_proto::path;
use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use tokio::sync::Notify;

/// Folders with a live inotify watch only exist on Linux.
const PER_DIR_WATCHES: bool = cfg!(target_os = "linux");
/// Most changed paths remembered between two debounce rounds; beyond it the
/// roots are rescanned instead.
const MAX_PENDING_PATHS: usize = 50_000;
/// Most separate unwatched subtrees tracked for the scheduled rescan; beyond
/// it the whole scope is rescanned.
const MAX_UNWATCHED_TOPS: usize = 4096;

const CREATED: u8 = 1;
const REMOVED: u8 = 2;
const MODIFIED: u8 = 4;
const MOVED_IN: u8 = 8;
const MOVED_OUT: u8 = 16;
const AMBIGUOUS: u8 = 32;
/// Hints that a folder may be new here and needs a listing of its own.
const NEWLY_SEEN: u8 = CREATED | MOVED_IN | AMBIGUOUS;

#[derive(Default)]
struct PendingInner {
    paths: HashMap<PathBuf, u8>,
    /// Events were lost and nobody knows where: rescan the roots.
    overflow: bool,
    /// The set was full: the deepest folder that holds every path dropped
    /// since. A rescan of it catches up, which is cheaper than all roots.
    overflow_within: Option<PathBuf>,
}

/// What the notify callback has collected since the last [`WatchHub::take_events`].
pub struct Pending {
    inner: Mutex<PendingInner>,
    wake: Notify,
    /// Drops events for paths the index doesn't cover (ignored folders and
    /// files, excluded mounts, outside the roots) before they take up room.
    scope: RwLock<Option<Arc<Scope>>>,
}

/// The deepest folder that contains both `a` and `b`; `None` when they share
/// nothing (different drives).
fn common_ancestor(a: &Path, b: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for (x, y) in a.components().zip(b.components()) {
        if x != y {
            break;
        }
        out.push(x);
    }
    (out.components().count() > 0).then_some(out)
}

impl Pending {
    fn new() -> Self {
        Self {
            inner: Mutex::new(PendingInner::default()),
            wake: Notify::new(),
            scope: RwLock::new(None),
        }
    }

    /// True when the index doesn't care about changes at `path`.
    fn skip(&self, path: &Path) -> bool {
        let guard = self.scope.read().unwrap_or_else(PoisonError::into_inner);
        let Some(scope) = guard.as_ref() else {
            return false;
        };
        let Some(wire) = path
            .to_str()
            .and_then(|s| paths::native_to_wire(paths::Flavor::CURRENT, s))
        else {
            return false;
        };
        !scope.relevant(&scope.unalias(wire))
    }

    fn add(&self, path: PathBuf, flags: u8) {
        if self.skip(&path) {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(f) = g.paths.get_mut(&path) {
            *f |= flags;
        } else if g.paths.len() >= MAX_PENDING_PATHS {
            if !g.overflow {
                let dir = path.parent().unwrap_or(&path).to_path_buf();
                let merged = match g.overflow_within.take() {
                    None => Some(dir),
                    Some(cur) => common_ancestor(&cur, &dir),
                };
                match merged {
                    Some(m) => g.overflow_within = Some(m),
                    None => g.overflow = true,
                }
            }
        } else {
            g.paths.insert(path, flags);
        }
    }

    fn overflow(&self) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.overflow = true;
        g.overflow_within = None;
    }
}

fn on_event(pending: &Pending, res: notify::Result<Event>) {
    match res {
        Ok(ev) => {
            if ev.need_rescan() {
                if ev.paths.is_empty() {
                    pending.overflow();
                }
                for p in &ev.paths {
                    pending.add(p.clone(), AMBIGUOUS);
                }
            }
            match ev.kind {
                EventKind::Access(_) => return,
                EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if ev.paths.len() == 2 => {
                    pending.add(ev.paths[0].clone(), MOVED_OUT);
                    pending.add(ev.paths[1].clone(), MOVED_IN);
                }
                kind => {
                    let flags = match kind {
                        EventKind::Create(_) => CREATED,
                        EventKind::Remove(_) => REMOVED,
                        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => MOVED_OUT,
                        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => MOVED_IN,
                        EventKind::Modify(ModifyKind::Name(_)) => AMBIGUOUS,
                        EventKind::Modify(_) => MODIFIED,
                        _ => AMBIGUOUS,
                    };
                    if ev.paths.is_empty() {
                        pending.overflow();
                    }
                    for p in ev.paths {
                        pending.add(p, flags);
                    }
                }
            }
        }
        Err(e) => {
            use notify::ErrorKind as K;
            match &e.kind {
                K::PathNotFound | K::WatchNotFound => return,
                K::Io(io) if io.kind() == std::io::ErrorKind::NotFound => return,
                _ => {}
            }
            tracing::debug!("watch error: {e}");
            if e.paths.is_empty() {
                pending.overflow();
            }
            for p in e.paths {
                pending.add(p, AMBIGUOUS);
            }
        }
    }
    pending.wake.notify_one();
}

#[derive(Debug, Clone, Copy)]
enum Limit {
    /// The configured `max_watches` (or the share of the kernel's limit this
    /// agent allows itself) is used up.
    Configured(usize),
    /// The kernel refused another watch.
    Kernel(u64),
}

struct Inner {
    watcher: Option<RecommendedWatcher>,
    /// Why there is no watcher.
    failed: Option<String>,
    /// Linux: folder -> generation of the walk that last saw it.
    watched: BTreeMap<String, u64>,
    /// macOS, Windows: roots with a recursive watch.
    roots: BTreeSet<String>,
    unwatched_tops: BTreeSet<String>,
    rescan_all: bool,
    limit: Option<Limit>,
    sweep: u64,
    /// Folders already counted as unwatched (hashed, so a folder that is
    /// visited again by a rescan isn't counted twice).
    unwatched_seen: Option<SeenSet>,
}

/// A fixed-size bit set of path hashes: remembers which unwatched folders
/// were counted without keeping their names. Two folders that hash alike count
/// once, which is fine for a status number.
struct SeenSet(Vec<u64>);

impl SeenSet {
    const BITS: usize = 1 << 24; // 2 MiB

    fn new() -> Self {
        Self(vec![0; Self::BITS / 64])
    }

    /// Marks `wire` and says whether it was new.
    fn insert(&mut self, wire: &str) -> bool {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        let h = BuildHasherDefault::<DefaultHasher>::default().hash_one(wire) as usize % Self::BITS;
        let (word, bit) = (h / 64, 1u64 << (h % 64));
        let fresh = self.0[word] & bit == 0;
        self.0[word] |= bit;
        fresh
    }
}

/// All watching state. Shared by the walker thread (adds watches as it
/// visits folders) and the indexer actor (consumes events).
pub struct WatchHub {
    inner: Mutex<Inner>,
    pending: Arc<Pending>,
    max_watches: usize,
    os_limit: Option<u64>,
    watched: AtomicU64,
    unwatched: AtomicU64,
}

fn kernel_watch_limit() -> Option<u64> {
    if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
            .ok()?
            .trim()
            .parse()
            .ok()
    } else {
        None
    }
}

impl WatchHub {
    pub fn new(max_watches: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                watcher: None,
                failed: None,
                watched: BTreeMap::new(),
                roots: BTreeSet::new(),
                unwatched_tops: BTreeSet::new(),
                rescan_all: false,
                limit: None,
                sweep: 0,
                unwatched_seen: None,
            }),
            pending: Arc::new(Pending::new()),
            max_watches,
            os_limit: kernel_watch_limit(),
            watched: AtomicU64::new(0),
            unwatched: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The watch count this agent allows itself: its own cap, and the kernel's
    /// limit minus room for other programs.
    fn capacity(&self) -> usize {
        match self.os_limit {
            Some(os) => {
                let room = (os / 4).min(4096);
                self.max_watches
                    .min(usize::try_from(os.saturating_sub(room)).unwrap_or(usize::MAX))
            }
            None => self.max_watches,
        }
    }

    fn ensure_watcher(&self, g: &mut Inner) {
        if g.watcher.is_some() || g.failed.is_some() {
            return;
        }
        let pending = self.pending.clone();
        match notify::recommended_watcher(move |res| on_event(&pending, res)) {
            Ok(w) => g.watcher = Some(w),
            Err(e) => {
                tracing::warn!("cannot watch for changes: {e}");
                g.failed = Some(e.to_string());
            }
        }
    }

    fn note_unwatched(&self, g: &mut Inner, wire: &str) {
        // Rescans visit the same folders again and again: count each once.
        if g.unwatched_seen
            .get_or_insert_with(SeenSet::new)
            .insert(wire)
        {
            self.unwatched.fetch_add(1, Ordering::Relaxed);
        }
        if g.rescan_all {
            return;
        }
        // Already inside an unwatched subtree: its rescan covers this one.
        let mut pos = 0;
        while let Some(i) = wire[pos + 1..].find('/') {
            pos += 1 + i;
            if g.unwatched_tops.contains(&wire[..pos]) {
                return;
            }
        }
        if g.unwatched_tops.contains(wire) {
            return;
        }
        if g.unwatched_tops.len() >= MAX_UNWATCHED_TOPS {
            g.rescan_all = true;
            g.unwatched_tops.clear();
        } else {
            g.unwatched_tops.insert(wire.to_string());
        }
    }

    /// Linux: watches folder `wire` (called by a walk before it reads the
    /// folder). Marks it as seen by walk generation `sweep`. Elsewhere a no-op:
    /// the recursive root watches cover everything.
    pub fn ensure(&self, wire: &str, sweep: u64) {
        if !PER_DIR_WATCHES {
            return;
        }
        let Some(native) = native_of(wire) else {
            return;
        };
        let mut g = self.lock();
        if let Some(generation) = g.watched.get_mut(wire) {
            *generation = sweep;
            return;
        }
        self.ensure_watcher(&mut g);
        if g.watcher.is_none() || g.limit.is_some() {
            self.note_unwatched(&mut g, wire);
            return;
        }
        if g.watched.len() >= self.capacity() {
            // Our own cap, or the share of the kernel's limit we leave
            // ourselves, whichever is lower.
            let kernel_bound = self.os_limit.is_some() && self.capacity() < self.max_watches;
            g.limit = Some(match self.os_limit {
                Some(os) if kernel_bound => Limit::Kernel(os),
                _ => Limit::Configured(self.max_watches),
            });
            self.note_unwatched(&mut g, wire);
            return;
        }
        let res = g
            .watcher
            .as_mut()
            .map(|w| w.watch(&native, RecursiveMode::NonRecursive));
        match res {
            Some(Ok(())) => {
                g.watched.insert(wire.to_string(), sweep);
                self.watched
                    .store(g.watched.len() as u64, Ordering::Relaxed);
            }
            Some(Err(e)) => match &e.kind {
                notify::ErrorKind::MaxFilesWatch => {
                    g.limit = Some(Limit::Kernel(self.os_limit.unwrap_or(0)));
                    self.note_unwatched(&mut g, wire);
                }
                notify::ErrorKind::PathNotFound | notify::ErrorKind::WatchNotFound => {}
                notify::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {}
                // A folder this user may not read (`/root`, another user's
                // home) has nothing to watch: the walk can't list it either,
                // so it isn't "unwatched", it's out of reach. Only when the
                // listing is refused too; a folder that can be read but not
                // watched is a real gap.
                notify::ErrorKind::Io(io)
                    if io.kind() == std::io::ErrorKind::PermissionDenied
                        && std::fs::read_dir(&native)
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) =>
                {
                    tracing::debug!("not watching {wire}: this user can't read it");
                }
                _ => {
                    tracing::debug!("cannot watch {wire}: {e}");
                    self.note_unwatched(&mut g, wire);
                }
            },
            None => {}
        }
    }

    /// macOS, Windows: one recursive watch per root; roots that left the
    /// scope are unwatched. Linux: nothing to do here.
    pub fn sync_roots(&self, roots: &[String]) {
        if PER_DIR_WATCHES {
            return;
        }
        let mut g = self.lock();
        self.ensure_watcher(&mut g);
        let Some(mut watcher) = g.watcher.take() else {
            return;
        };
        let old: Vec<String> = g.roots.iter().cloned().collect();
        for r in old {
            if !roots.contains(&r) {
                if let Some(n) = native_of(&r) {
                    let _ = watcher.unwatch(&n);
                }
                g.roots.remove(&r);
            }
        }
        for r in roots {
            if g.roots.contains(r) {
                continue;
            }
            let Some(n) = native_of(r) else { continue };
            match watcher.watch(&n, RecursiveMode::Recursive) {
                Ok(()) => {
                    g.roots.insert(r.clone());
                }
                Err(e) => tracing::warn!("cannot watch {r}: {e}"),
            }
        }
        self.watched.store(g.roots.len() as u64, Ordering::Relaxed);
        g.watcher = Some(watcher);
    }

    /// The generation of the latest full walk.
    pub fn current_sweep(&self) -> u64 {
        self.lock().sweep
    }

    /// A full walk starts: folders it doesn't see again lose their watches
    /// when it ends. Returns the walk's generation.
    pub fn begin_sweep(&self) -> u64 {
        let mut g = self.lock();
        g.sweep += 1;
        g.unwatched_tops.clear();
        g.rescan_all = false;
        g.limit = None;
        g.unwatched_seen = None;
        self.unwatched.store(0, Ordering::Relaxed);
        g.sweep
    }

    /// The walk of generation `generation` finished: drop watches on folders it never
    /// visited (deleted, newly ignored, or newly excluded).
    pub fn end_sweep(&self, generation: u64) {
        if !PER_DIR_WATCHES {
            return;
        }
        let mut g = self.lock();
        let stale: Vec<String> = g
            .watched
            .iter()
            .filter(|(_, v)| **v != generation)
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            self.drop_watch(&mut g, &k);
        }
        self.watched
            .store(g.watched.len() as u64, Ordering::Relaxed);
    }

    fn drop_watch(&self, g: &mut Inner, wire: &str) {
        if g.watched.remove(wire).is_some()
            && let (Some(w), Some(n)) = (g.watcher.as_mut(), native_of(wire))
        {
            let _ = w.unwatch(&n);
        }
    }

    /// `wire` and everything below it are gone or out of scope.
    pub fn forget_prefix(&self, wire: &str) {
        if !PER_DIR_WATCHES {
            return;
        }
        let mut g = self.lock();
        let mut victims: Vec<String> = g
            .watched
            .get(wire)
            .map(|_| wire.to_string())
            .into_iter()
            .collect();
        let low = format!("{wire}/");
        let high = format!("{wire}0"); // '0' is the character after '/'
        victims.extend(g.watched.range(low..high).map(|(k, _)| k.clone()));
        for k in victims {
            self.drop_watch(&mut g, &k);
        }
        self.watched
            .store(g.watched.len() as u64, Ordering::Relaxed);
    }

    /// Takes everything collected so far. See [`Taken`] for the overflow
    /// flags.
    pub fn take_events(&self) -> Taken {
        let mut g = self
            .pending
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Taken {
            paths: std::mem::take(&mut g.paths),
            lost: std::mem::take(&mut g.overflow),
            within: g.overflow_within.take(),
        }
    }

    pub fn has_pending(&self) -> bool {
        let g = self
            .pending
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !g.paths.is_empty() || g.overflow || g.overflow_within.is_some()
    }

    /// Events for paths outside this scope (or ignored by it) are dropped as
    /// they arrive, so churn in `node_modules` or `.git` never fills the
    /// pending set.
    pub fn set_scope(&self, scope: Arc<Scope>) {
        *self
            .pending
            .scope
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(scope);
    }

    /// Resolves when the watcher recorded something.
    pub async fn changed(&self) {
        self.pending.wake.notified().await;
    }

    /// `(watched, unwatched)` folder counts for the status report.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.watched.load(Ordering::Relaxed),
            self.unwatched.load(Ordering::Relaxed),
        )
    }

    /// True when there is no working watcher: everything needs rescans.
    pub fn unavailable(&self) -> bool {
        let g = self.lock();
        g.failed.is_some()
    }

    /// What a scheduled rescan must cover: `None` means everything (all
    /// roots); otherwise the unwatched subtrees.
    pub fn unwatched_targets(&self) -> Option<Vec<String>> {
        let g = self.lock();
        if g.rescan_all || g.failed.is_some() {
            None
        } else {
            Some(g.unwatched_tops.iter().cloned().collect())
        }
    }

    /// Problems for the status report.
    pub fn messages(&self) -> Vec<String> {
        let g = self.lock();
        let mut out = Vec::new();
        if let Some(why) = &g.failed {
            out.push(format!(
                "cannot watch for changes ({why}): folders use scheduled rescans"
            ));
        }
        let unwatched = self.unwatched.load(Ordering::Relaxed);
        match g.limit {
            Some(Limit::Kernel(n)) => out.push(format!(
                "inotify watch limit reached (max_user_watches = {n}): {unwatched} folders use scheduled rescans"
            )),
            Some(Limit::Configured(n)) => out.push(format!(
                "watch limit reached (max_watches = {n}): {unwatched} folders use scheduled rescans"
            )),
            None => {}
        }
        out
    }
}

fn native_of(wire: &str) -> Option<PathBuf> {
    match paths::resolve_current(wire) {
        Ok(Target::Path { native, .. }) => Some(native),
        _ => None,
    }
}

/// Everything the watcher collected between two debounce rounds.
#[derive(Debug, Default)]
pub struct Taken {
    pub paths: HashMap<PathBuf, u8>,
    /// Events were lost and nobody knows where: rescan every root.
    pub lost: bool,
    /// The set overflowed: every dropped path lies inside this folder.
    pub within: Option<PathBuf>,
}

/// What a debounce round found.
#[derive(Debug, Default)]
pub struct Processed {
    pub changes: Vec<IndexChange>,
    /// Folders to list (recursively): new, moved-in or re-created ones.
    pub rescan: Vec<String>,
    /// Events were lost: list every root again.
    pub rescan_roots: bool,
}

/// True when `wire` or one of its ancestors is in `set`.
fn covered(set: &HashSet<String>, wire: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    let mut cur = wire;
    loop {
        if set.contains(cur) {
            return true;
        }
        match path::parent(cur) {
            Some(p) if p.len() < cur.len() => cur = p,
            _ => return false,
        }
    }
}

/// Turns the collected events into index changes by looking at what is on disk
/// now. Blocking (it stats files). Linear in the number of events (plus the
/// depth of their paths), however many of them delete a whole tree.
pub fn process_events(
    scope: &Scope,
    watch: Option<&WatchHub>,
    events: HashMap<PathBuf, u8>,
    overflow: bool,
) -> Processed {
    let mut out = Processed {
        rescan_roots: overflow,
        ..Default::default()
    };
    let mut items: Vec<(String, u8)> = events
        .into_iter()
        .filter_map(|(p, f)| {
            let s = p.to_str()?;
            let wire = paths::native_to_wire(paths::Flavor::CURRENT, s)?;
            Some((scope.unalias(wire), f))
        })
        .collect();
    // Folders sort before everything inside them.
    items.sort();

    let mut removed: HashSet<String> = HashSet::new();
    let mut walked: HashSet<String> = HashSet::new();
    let mut upserted: HashSet<String> = HashSet::new();
    let mut parents: BTreeSet<String> = BTreeSet::new();

    for (wire, flags) in items {
        if covered(&removed, &wire) || covered(&walked, &wire) {
            continue;
        }
        // Events queued before Full Disk Access went away: nothing inside a
        // protected place is looked at.
        if scope.inside_protected(&wire) {
            continue;
        }
        let Some(native) = native_of(&wire) else {
            continue;
        };
        let parent = path::parent(&wire).map(str::to_string);
        match std::fs::symlink_metadata(&native) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                // Nothing was ever indexed for ignored paths and anything below
                // an excluded mount: no removal to report.
                if !scope.relevant(&wire) {
                    continue;
                }
                out.changes.push(IndexChange::Remove { path: wire.clone() });
                if let Some(w) = watch {
                    w.forget_prefix(&wire);
                }
                removed.insert(wire);
                parents.extend(parent);
            }
            Err(_) => {}
            Ok(meta) => {
                let name = path::file_name(&wire);
                let entry = index_entry(name, &native, &meta);
                let is_dir = entry.kind == keepnet_proto::EntryKind::Dir;
                if !scope.allows(&wire, is_dir) {
                    continue;
                }
                let Some(parent_wire) = parent else { continue };
                if !upserted.insert(wire.clone()) {
                    continue;
                }
                let real_dir = meta.is_dir() && !meta.file_type().is_symlink();
                out.changes.push(IndexChange::Upsert {
                    parent: parent_wire.clone(),
                    entry,
                });
                if real_dir && flags & (NEWLY_SEEN | REMOVED | MOVED_OUT) != 0 {
                    // A folder that was deleted (or moved away) and is here
                    // again is a different folder to the kernel: its old
                    // watch is dead, and the walk must make a new one.
                    if flags & (REMOVED | MOVED_OUT | AMBIGUOUS) != 0
                        && let Some(w) = watch
                    {
                        w.forget_prefix(&wire);
                    }
                    out.rescan.push(wire.clone());
                    walked.insert(wire.clone());
                }
                if flags & (CREATED | REMOVED | MOVED_IN | MOVED_OUT | AMBIGUOUS) != 0 {
                    parents.insert(parent_wire);
                }
            }
        }
    }

    // A folder whose children changed has a new mtime of its own.
    for dir in parents {
        if upserted.contains(&dir) || covered(&walked, &dir) {
            continue;
        }
        let Some(grand) = path::parent(&dir).map(str::to_string) else {
            continue;
        };
        if scope.root_of(&dir).is_none() || !scope.allows(&dir, true) {
            continue;
        }
        let Some(native) = native_of(&dir) else {
            continue;
        };
        if let Ok(meta) = std::fs::symlink_metadata(&native)
            && meta.is_dir()
        {
            let entry = index_entry(path::file_name(&dir), &native, &meta);
            out.changes.push(IndexChange::Upsert {
                parent: grand,
                entry,
            });
        }
    }
    out
}

/// The folders whose fresh listings carry what `changes` say, in terms the
/// walker can read: the parent of every upserted or removed path (a removed
/// root is its own target, since nothing above it is in scope).
pub fn folders_to_relist(scope: &Scope, changes: &[IndexChange]) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for c in changes {
        let dir = match c {
            IndexChange::Upsert { parent, .. } => Some(parent.as_str()),
            IndexChange::Remove { path } if scope.roots.contains(path) => Some(path.as_str()),
            IndexChange::Remove { path } => path::parent(path),
            IndexChange::Listing { dir, .. } | IndexChange::Clear { dir } => Some(dir.as_str()),
        };
        if let Some(d) = dir
            && scope.allows(d, true)
        {
            dirs.insert(d.to_string());
        }
    }
    dirs
}

/// Keeps a set of folders to relist within `max` entries by replacing them
/// with their common ancestors, as deep as the bound allows. The flag says
/// the result must be listed recursively (it stands for whole subtrees).
pub fn bound_folders(scope: &Scope, dirs: BTreeSet<String>, max: usize) -> (Vec<String>, bool) {
    if dirs.len() <= max {
        return (dirs.into_iter().collect(), false);
    }
    let mut depth = dirs.iter().map(|d| path::segments(d).count()).max();
    let mut cur = dirs;
    while cur.len() > max
        && let Some(d) = depth.filter(|d| *d > 0)
    {
        let d = d - 1;
        depth = Some(d);
        cur = cur
            .into_iter()
            .map(|dir| {
                if path::segments(&dir).count() <= d {
                    return dir;
                }
                let mut up = String::new();
                for seg in path::segments(&dir).take(d) {
                    up.push('/');
                    up.push_str(seg);
                }
                if up.is_empty() {
                    up.push('/');
                }
                // Never go above the root the folder belongs to.
                if scope.root_of(&up).is_some() {
                    up
                } else {
                    scope.root_of(&dir).map_or(dir.clone(), str::to_string)
                }
            })
            .collect();
    }
    (cur.into_iter().collect(), true)
}

/// The folders to relist for an overflow that lost paths only inside `within`
/// (a native path): that folder when it is in scope, else the roots below it.
pub fn overflow_targets(scope: &Scope, within: &Path) -> Vec<String> {
    let Some(wire) = within
        .to_str()
        .and_then(|s| paths::native_to_wire(paths::Flavor::CURRENT, s))
        .map(|w| scope.unalias(w))
    else {
        return scope.roots.clone();
    };
    if scope.root_of(&wire).is_some() {
        vec![wire]
    } else {
        scope
            .roots
            .iter()
            .filter(|r| is_within(&wire, r))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::scope::ScopeSpec;
    use crate::paths::Flavor;
    use keepnet_proto::EntryKind;
    use keepnet_proto::agent::index::IndexSettings;
    use std::path::Path;
    use std::time::Duration;

    /// How long a wait for the watcher may last before it is a hang.
    #[cfg(target_os = "linux")]
    const HANG: Duration = Duration::from_secs(60);

    /// Collects watcher events, merging the flags of repeated ones, until
    /// `ready` says that what the test waits for is among them.
    #[cfg(target_os = "linux")]
    async fn events_until(hub: &WatchHub, ready: impl Fn(&HashMap<PathBuf, u8>) -> bool) -> Taken {
        let mut all = Taken::default();
        tokio::time::timeout(HANG, async {
            loop {
                let t = hub.take_events();
                for (p, flags) in t.paths {
                    *all.paths.entry(p).or_insert(0) |= flags;
                }
                all.lost |= t.lost;
                if ready(&all.paths) {
                    return;
                }
                hub.changed().await;
            }
        })
        .await
        .expect("the watcher never reported what the test waits for");
        all
    }

    fn scope_for(root: &Path) -> Scope {
        let roots = vec![w(root)];
        let st = IndexSettings {
            ignore: vec!["node_modules/".into(), "*.tmp".into()],
            network_mounts: vec![],
        };
        Scope::build(ScopeSpec {
            flavor: Flavor::CURRENT,
            configured_roots: &roots,
            mounts: vec![],
            settings: &st,
            home: None,
        })
    }

    fn ev(items: &[(&Path, u8)]) -> HashMap<PathBuf, u8> {
        items.iter().map(|(p, f)| (p.to_path_buf(), *f)).collect()
    }

    fn w(p: &Path) -> String {
        crate::paths::wire(p)
    }

    fn upserts(p: &Processed) -> Vec<(String, String, EntryKind)> {
        p.changes
            .iter()
            .filter_map(|c| match c {
                IndexChange::Upsert { parent, entry } => {
                    Some((parent.clone(), entry.name.clone(), entry.kind))
                }
                _ => None,
            })
            .collect()
    }

    fn removes(p: &Processed) -> Vec<String> {
        p.changes
            .iter()
            .filter_map(|c| match c {
                IndexChange::Remove { path } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn created_and_modified_files_become_upserts() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir(r.join("docs")).unwrap();
        std::fs::write(r.join("docs/a.txt"), b"hello").unwrap();
        let sc = scope_for(r);
        let p = process_events(&sc, None, ev(&[(&r.join("docs/a.txt"), CREATED)]), false);
        let ups = upserts(&p);
        assert!(ups.contains(&(w(&r.join("docs")), "a.txt".into(), EntryKind::File)));
        // The folder that gained a child gets a fresh entry (new mtime) too.
        assert!(ups.contains(&(w(r), "docs".into(), EntryKind::Dir)));
        assert!(p.rescan.is_empty() && !p.rescan_roots);

        // A plain modification doesn't touch the parent.
        let p = process_events(&sc, None, ev(&[(&r.join("docs/a.txt"), MODIFIED)]), false);
        assert_eq!(upserts(&p).len(), 1);
    }

    #[test]
    fn deleted_paths_become_removes_and_cover_their_children() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir(r.join("keep")).unwrap();
        let sc = scope_for(r);
        let p = process_events(
            &sc,
            None,
            ev(&[
                (&r.join("keep/gone.txt"), REMOVED),
                (&r.join("old"), REMOVED),
                (&r.join("old/inner/deep.txt"), REMOVED),
            ]),
            false,
        );
        let mut rm = removes(&p);
        rm.sort();
        assert_eq!(rm, [w(&r.join("keep/gone.txt")), w(&r.join("old"))]);
    }

    #[test]
    fn new_and_moved_in_folders_are_listed_recursively() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("fresh/sub")).unwrap();
        std::fs::write(r.join("fresh/sub/x.txt"), b"x").unwrap();
        std::fs::create_dir(r.join("moved")).unwrap();
        std::fs::create_dir(r.join("touched")).unwrap();
        let sc = scope_for(r);
        let p = process_events(
            &sc,
            None,
            ev(&[
                (&r.join("fresh"), CREATED),
                (&r.join("fresh/sub"), CREATED),
                (&r.join("fresh/sub/x.txt"), CREATED),
                (&r.join("moved"), MOVED_IN),
                (&r.join("touched"), MODIFIED),
            ]),
            false,
        );
        let mut rescan = p.rescan.clone();
        rescan.sort();
        // `fresh` covers its own descendants; `touched` is just an upsert.
        assert_eq!(rescan, [w(&r.join("fresh")), w(&r.join("moved"))]);
        let ups = upserts(&p);
        assert!(ups.contains(&(w(r), "fresh".into(), EntryKind::Dir)));
        assert!(ups.contains(&(w(r), "touched".into(), EntryKind::Dir)));
        assert!(
            !ups.iter().any(|u| u.1 == "x.txt"),
            "the listing will carry it"
        );
    }

    #[test]
    fn a_rename_is_a_remove_plus_a_new_entry() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::write(r.join("new-name.txt"), b"x").unwrap();
        let sc = scope_for(r);
        let p = process_events(
            &sc,
            None,
            ev(&[
                (&r.join("old-name.txt"), MOVED_OUT),
                (&r.join("new-name.txt"), MOVED_IN),
            ]),
            false,
        );
        assert_eq!(removes(&p), [w(&r.join("old-name.txt"))]);
        assert!(upserts(&p).contains(&(w(r), "new-name.txt".into(), EntryKind::File)));
    }

    #[test]
    fn ignored_and_out_of_scope_paths_are_skipped() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("node_modules/pkg")).unwrap();
        std::fs::write(r.join("node_modules/pkg/i.js"), b"x").unwrap();
        std::fs::write(r.join("scratch.tmp"), b"x").unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("elsewhere"), b"x").unwrap();
        let sc = scope_for(r);
        let p = process_events(
            &sc,
            None,
            ev(&[
                (&r.join("node_modules/pkg/i.js"), CREATED),
                (&r.join("scratch.tmp"), CREATED),
                (&other.path().join("elsewhere"), CREATED),
                (&other.path().join("missing"), REMOVED),
            ]),
            false,
        );
        assert!(p.changes.is_empty(), "{:?}", p.changes);
    }

    #[test]
    fn symlinks_are_upserted_but_never_listed() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir(r.join("real")).unwrap();
        crate::paths::symlink(r.join("real"), r.join("link")).unwrap();
        let sc = scope_for(r);
        let p = process_events(&sc, None, ev(&[(&r.join("link"), CREATED)]), false);
        assert!(p.rescan.is_empty());
        let e = p
            .changes
            .iter()
            .find_map(|c| match c {
                IndexChange::Upsert { entry, .. } if entry.name == "link" => Some(entry.clone()),
                _ => None,
            })
            .unwrap();
        assert!(e.symlink);
    }

    #[test]
    fn overflow_asks_for_a_root_rescan() {
        let t = tempfile::tempdir().unwrap();
        let sc = scope_for(t.path());
        let p = process_events(&sc, None, HashMap::new(), true);
        assert!(p.rescan_roots && p.changes.is_empty());
    }

    #[test]
    fn the_pending_set_is_bounded() {
        let pending = Pending::new();
        for i in 0..(MAX_PENDING_PATHS + 10) {
            pending.add(PathBuf::from(format!("/x/{i}")), CREATED);
        }
        let g = pending.inner.lock().unwrap();
        assert_eq!(g.paths.len(), MAX_PENDING_PATHS);
        // The paths that didn't fit all lie in `/x`: that is what to rescan.
        assert!(!g.overflow);
        assert_eq!(g.overflow_within.as_deref(), Some(Path::new("/x")));
    }

    #[test]
    fn removals_of_ignored_paths_are_not_reported() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir(r.join("docs")).unwrap();
        let sc = scope_for(r);
        let p = process_events(
            &sc,
            None,
            ev(&[
                (&r.join("node_modules/pkg/i.js"), REMOVED),
                (&r.join("node_modules/deep/er/x.js"), REMOVED),
                (&r.join("docs/scratch.tmp"), REMOVED),
                (&r.join("docs/real.txt"), REMOVED),
            ]),
            false,
        );
        assert_eq!(removes(&p), [w(&r.join("docs/real.txt"))]);
    }

    #[test]
    fn a_folder_that_was_deleted_and_recreated_is_listed_again() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("again/sub")).unwrap();
        let sc = scope_for(r);
        // Deleted and re-created within one debounce window: the kernel sent
        // both a delete and a create for it.
        let p = process_events(
            &sc,
            None,
            ev(&[(&r.join("again"), CREATED | REMOVED)]),
            false,
        );
        assert_eq!(p.rescan, [w(&r.join("again"))]);
        // A folder that only has a delete hint but exists is the same case.
        let p = process_events(&sc, None, ev(&[(&r.join("again"), MOVED_OUT)]), false);
        assert_eq!(p.rescan, [w(&r.join("again"))]);
        // A plain modification isn't.
        let p = process_events(&sc, None, ev(&[(&r.join("again"), MODIFIED)]), false);
        assert!(p.rescan.is_empty());
    }

    /// The fastest of three runs of `process_events` on what `make` builds,
    /// with its result. Taking the fastest keeps a busy machine's pauses out.
    fn fastest(sc: &Scope, make: impl Fn() -> HashMap<PathBuf, u8>) -> (Duration, Processed) {
        let mut best: Option<(Duration, Processed)> = None;
        for _ in 0..3 {
            let events = make();
            let started = std::time::Instant::now();
            let p = process_events(sc, None, events, false);
            let took = started.elapsed();
            if best.as_ref().is_none_or(|(b, _)| took < *b) {
                best = Some((took, p));
            }
        }
        best.expect("three runs")
    }

    /// How much longer ten times the events may take. Linear work takes
    /// about 10 times as long, quadratic work about 100 times.
    const MAX_GROWTH: f64 = 35.0;

    fn growth(small: Duration, big: Duration) -> f64 {
        big.as_secs_f64() / small.as_secs_f64().max(1e-6)
    }

    #[test]
    fn fifty_thousand_deletes_are_processed_in_linear_time() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let sc = scope_for(r);
        // The guard is against quadratic work, not a speed test: it compares
        // 5,000 events with 50,000, so a slow machine is slow at both.
        let under_gone = |folders: usize| {
            let mut events = HashMap::new();
            events.insert(r.join("gone"), REMOVED);
            for d in 0..folders {
                for f in 0..1000 {
                    events.insert(r.join(format!("gone/d{d}/f{f}")), REMOVED);
                }
            }
            events.insert(r.join("gone-not"), REMOVED);
            events
        };
        let (small, _) = fastest(&sc, || under_gone(5));
        let (big, p) = fastest(&sc, || under_gone(50));
        // Everything below `gone` is covered by its removal.
        assert_eq!(removes(&p), [w(&r.join("gone")), w(&r.join("gone-not"))]);
        assert!(growth(small, big) < MAX_GROWTH, "{small:?} -> {big:?}");

        // Spread over many folders: still one removal each, still linear.
        let spread = |folders: usize| {
            let mut events = HashMap::new();
            for d in 0..folders {
                for f in 0..100 {
                    events.insert(r.join(format!("d{d}/f{f}")), REMOVED);
                }
            }
            events
        };
        let (small, _) = fastest(&sc, || spread(50));
        let (big, p) = fastest(&sc, || spread(500));
        assert_eq!(removes(&p).len(), 50_000);
        assert!(growth(small, big) < MAX_GROWTH, "{small:?} -> {big:?}");
    }

    #[test]
    fn events_for_ignored_paths_never_fill_the_pending_set() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let pending = Pending::new();
        pending
            .scope
            .write()
            .unwrap()
            .replace(Arc::new(scope_for(r)));
        for i in 0..(MAX_PENDING_PATHS + 100) {
            pending.add(r.join(format!("node_modules/pkg/f{i}.js")), CREATED);
            pending.add(r.join(format!("scratch{i}.tmp")), MODIFIED);
        }
        pending.add(r.join("kept.txt"), CREATED);
        let other = tempfile::tempdir().unwrap();
        pending.add(other.path().join("x"), CREATED);
        let g = pending.inner.lock().unwrap();
        assert!(!g.overflow && g.overflow_within.is_none());
        assert_eq!(g.paths.keys().collect::<Vec<_>>(), [&r.join("kept.txt")]);
    }

    #[test]
    fn events_inside_protected_places_are_dropped_once_the_grant_is_gone() {
        let t = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(t.path()).unwrap().join("home");
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::fs::write(home.join("Documents/a.txt"), b"a").unwrap();
        std::fs::write(home.join("projects/b.txt"), b"b").unwrap();
        // The scope was built while nothing was protected.
        let sc = scope_for(&home);
        let guard = crate::tcc::force_policy_for_tests(&home, true);
        let both = || {
            ev(&[
                (&home.join("Documents/a.txt"), MODIFIED),
                (&home.join("projects/b.txt"), MODIFIED),
            ])
        };
        let p = process_events(&sc, None, both(), false);
        assert_eq!(upserts(&p).len(), 2);
        // Events queued before the grant went away are dropped unlooked-at.
        guard.set_granted(false);
        let p = process_events(&sc, None, both(), false);
        assert_eq!(
            upserts(&p),
            [(w(&home.join("projects")), "b.txt".into(), EntryKind::File)]
        );
        // And new ones never queue.
        let pending = Pending::new();
        pending
            .scope
            .write()
            .unwrap()
            .replace(Arc::new(scope_for(&home)));
        pending.add(home.join("Documents/a.txt"), MODIFIED);
        pending.add(home.join("projects/b.txt"), MODIFIED);
        let g = pending.inner.lock().unwrap();
        assert_eq!(
            g.paths.keys().collect::<Vec<_>>(),
            [&home.join("projects/b.txt")]
        );
    }

    #[test]
    fn overflow_remembers_where_the_lost_paths_were() {
        let pending = Pending::new();
        for i in 0..MAX_PENDING_PATHS {
            pending.add(PathBuf::from(format!("/srv/a/f{i}")), CREATED);
        }
        pending.add(PathBuf::from("/srv/a/b/late"), CREATED);
        pending.add(PathBuf::from("/srv/c/late"), CREATED);
        {
            let g = pending.inner.lock().unwrap();
            assert_eq!(g.overflow_within.as_deref(), Some(Path::new("/srv")));
            assert!(!g.overflow);
        }
        // Nothing in common: roots must be rescanned.
        let p2 = Pending::new();
        for i in 0..MAX_PENDING_PATHS {
            p2.add(PathBuf::from(format!("/x/f{i}")), CREATED);
        }
        p2.add(PathBuf::from("rel/late"), CREATED);
        p2.add(PathBuf::from("/x/late"), CREATED);
        assert!(p2.inner.lock().unwrap().overflow);
        // A lost-event error with no path is "unknown", whatever came before.
        pending.overflow();
        let g = pending.inner.lock().unwrap();
        assert!(g.overflow && g.overflow_within.is_none());
    }

    #[test]
    fn relist_targets_are_parents_and_bounded_by_common_ancestors() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let sc = scope_for(r);
        let up = |parent: PathBuf| IndexChange::Upsert {
            parent: w(&parent),
            entry: keepnet_proto::agent::index::IndexEntry {
                name: "x".into(),
                kind: EntryKind::File,
                size: 1,
                mtime_ms: None,
                symlink: false,
                hidden: false,
            },
        };
        let changes = vec![
            up(r.join("a")),
            up(r.join("a")),
            IndexChange::Remove {
                path: w(&r.join("b/gone.txt")),
            },
            // A removed root has no parent in scope: it is its own target.
            IndexChange::Remove { path: w(r) },
            // Ignored folders are not worth a listing.
            up(r.join("node_modules")),
        ];
        let dirs = folders_to_relist(&sc, &changes);
        assert_eq!(
            dirs.iter().cloned().collect::<Vec<_>>(),
            [w(r), w(&r.join("a")), w(&r.join("b"))]
        );
        // Within the bound: as they are.
        let (v, recursive) = bound_folders(&sc, dirs.clone(), 10);
        assert_eq!((v.len(), recursive), (3, false));

        // Over the bound: common ancestors, as deep as the bound allows.
        let many: BTreeSet<String> = (0..20)
            .flat_map(|i| (0..5).map(move |j| (i, j)))
            .map(|(i, j)| w(&r.join(format!("g{i}/h{j}"))))
            .collect();
        let (v, recursive) = bound_folders(&sc, many.clone(), 30);
        assert!(recursive);
        assert_eq!(v.len(), 20, "{v:?}");
        assert!(v.contains(&w(&r.join("g3"))));
        let (v, _) = bound_folders(&sc, many, 5);
        assert_eq!(v, [w(r)], "never above the root");
    }

    #[test]
    fn overflow_targets_stay_inside_the_scope() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let sc = scope_for(r);
        assert_eq!(overflow_targets(&sc, &r.join("a/b")), [w(&r.join("a/b"))]);
        // Above the root: just the roots below it.
        assert_eq!(overflow_targets(&sc, r.parent().unwrap()), [w(r)]);
        // Elsewhere: nothing.
        let other = tempfile::tempdir().unwrap();
        assert!(overflow_targets(&sc, &other.path().join("elsewhere")).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn inotify_reports_changes_in_watched_folders_only() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir(r.join("watched")).unwrap();
        std::fs::create_dir(r.join("unwatched")).unwrap();
        let hub = WatchHub::new(100);
        let generation = hub.begin_sweep();
        hub.ensure(&w(&r.join("watched")), generation);
        assert_eq!(hub.counts(), (1, 0));
        // The unwatched file first: the kernel queues events in order, so
        // once the watched file's event is here, an event for the unwatched
        // one (had there been any) would be too.
        std::fs::write(r.join("unwatched/b.txt"), b"x").unwrap();
        std::fs::write(r.join("watched/a.txt"), b"x").unwrap();
        let Taken {
            paths: events,
            lost: overflow,
            ..
        } = events_until(&hub, |e| e.contains_key(&r.join("watched/a.txt"))).await;
        assert!(!overflow);
        assert!(
            !events.contains_key(&r.join("unwatched/b.txt")),
            "{events:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_recreated_folder_gets_a_working_watch_again() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let dir = r.join("docs");
        std::fs::create_dir(&dir).unwrap();
        let sc = scope_for(r);
        let hub = WatchHub::new(100);
        hub.set_scope(Arc::new(scope_for(r)));
        let generation = hub.begin_sweep();
        hub.ensure(&w(&dir), generation);
        // Deleted and created again before the debounce round runs.
        std::fs::remove_dir(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        let taken = events_until(&hub, |e| e.contains_key(&dir)).await;
        let p = process_events(&sc, Some(&hub), taken.paths, taken.lost);
        assert_eq!(p.rescan, [w(&dir)], "the new folder is listed again");
        // The walk that does it asks for a watch; the old one died with the
        // old folder, so this must make a new one.
        hub.ensure(&w(&dir), generation);
        std::fs::write(dir.join("late.txt"), b"x").unwrap();
        tokio::time::timeout(HANG, async {
            loop {
                hub.changed().await;
                if hub.take_events().paths.contains_key(&dir.join("late.txt")) {
                    break;
                }
            }
        })
        .await
        .expect("a file created in the new folder produced no event");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unwatched_folders_are_counted_once_however_often_they_are_visited() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(r.join(d)).unwrap();
        }
        let hub = WatchHub::new(1);
        let generation = hub.begin_sweep();
        for d in ["a", "b", "c"] {
            hub.ensure(&w(&r.join(d)), generation);
        }
        assert_eq!(hub.counts(), (1, 2));
        // Scheduled rescans and stamp walks visit them again and again.
        for _ in 0..10 {
            for d in ["a", "b", "c"] {
                hub.ensure(&w(&r.join(d)), generation);
            }
        }
        assert_eq!(hub.counts(), (1, 2));
        // A new walk starts the count afresh.
        let gen2 = hub.begin_sweep();
        assert_eq!(hub.counts().1, 0);
        for d in ["a", "b", "c"] {
            hub.ensure(&w(&r.join(d)), gen2);
        }
        assert_eq!(hub.counts(), (1, 2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn folders_this_user_cannot_read_are_not_counted_as_unwatched() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        for d in ["open", "locked"] {
            std::fs::create_dir_all(r.join(d)).unwrap();
        }
        let locked = r.join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&locked).is_err();
        let hub = WatchHub::new(100);
        let generation = hub.begin_sweep();
        hub.ensure(&w(&r.join("open")), generation);
        hub.ensure(&w(&locked), generation);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root can read everything, so there is nothing to see in that case.
        if !unreadable {
            return;
        }
        // The walker can't list the folder either: there is nothing to watch,
        // so it is neither watched nor "unwatched", and nothing is reported
        // or queued for the scheduled rescans.
        assert_eq!(hub.counts(), (1, 0));
        assert!(hub.messages().is_empty(), "{:?}", hub.messages());
        assert_eq!(hub.unwatched_targets().unwrap(), Vec::<String>::new());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_watch_cap_is_enforced_and_reported() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        for d in ["a", "a/x", "b", "b/y", "c"] {
            std::fs::create_dir_all(r.join(d)).unwrap();
        }
        let hub = WatchHub::new(2);
        let generation = hub.begin_sweep();
        for d in ["a", "b", "a/x", "b/y", "c"] {
            hub.ensure(&w(&r.join(d)), generation);
        }
        let (watched, unwatched) = hub.counts();
        assert_eq!((watched, unwatched), (2, 3));
        let msgs = hub.messages();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].contains("watch limit reached"), "{msgs:?}");
        assert!(
            msgs[0].contains("3 folders use scheduled rescans"),
            "{msgs:?}"
        );
        // `a/x` and `b/y` are inside unwatched... no: `a`/`b` are watched, so
        // the unwatched tops are exactly the three that failed.
        let mut tops = hub.unwatched_targets().unwrap();
        tops.sort();
        assert_eq!(
            tops,
            [w(&r.join("a/x")), w(&r.join("b/y")), w(&r.join("c"))]
        );
        // A new walk starts clean.
        let gen2 = hub.begin_sweep();
        assert_eq!(hub.counts().1, 0);
        hub.ensure(&w(&r.join("a")), gen2);
        hub.end_sweep(gen2);
        // `b` wasn't seen by walk 2: its watch is dropped.
        assert_eq!(hub.counts().0, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unwatched_subtrees_collapse_into_their_topmost_folder() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("full/deep/er")).unwrap();
        let hub = WatchHub::new(1);
        let generation = hub.begin_sweep();
        hub.ensure(&w(r), generation);
        hub.ensure(&w(&r.join("full")), generation);
        hub.ensure(&w(&r.join("full/deep")), generation);
        hub.ensure(&w(&r.join("full/deep/er")), generation);
        assert_eq!(hub.unwatched_targets().unwrap(), [w(&r.join("full"))]);
        assert_eq!(hub.counts(), (1, 3));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn forgetting_a_folder_drops_its_watches() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("x/y")).unwrap();
        std::fs::create_dir_all(r.join("xy")).unwrap();
        let hub = WatchHub::new(10);
        let generation = hub.begin_sweep();
        for d in ["x", "x/y", "xy"] {
            hub.ensure(&w(&r.join(d)), generation);
        }
        assert_eq!(hub.counts().0, 3);
        hub.forget_prefix(&w(&r.join("x")));
        assert_eq!(hub.counts().0, 1, "the sibling `xy` stays");
    }
}
