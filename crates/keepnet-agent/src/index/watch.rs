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
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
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
    /// Too much changed, or an event said "events were lost": rescan roots.
    overflow: bool,
}

/// What the notify callback has collected since the last [`WatchHub::take_events`].
pub struct Pending {
    inner: Mutex<PendingInner>,
    wake: Notify,
}

impl Pending {
    fn add(&self, path: PathBuf, flags: u8) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(f) = g.paths.get_mut(&path) {
            *f |= flags;
        } else if g.paths.len() >= MAX_PENDING_PATHS {
            g.overflow = true;
        } else {
            g.paths.insert(path, flags);
        }
    }

    fn overflow(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .overflow = true;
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
            }),
            pending: Arc::new(Pending {
                inner: Mutex::new(PendingInner::default()),
                wake: Notify::new(),
            }),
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
        self.unwatched.fetch_add(1, Ordering::Relaxed);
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

    /// Takes everything collected so far. The flag says events were lost or
    /// too numerous: rescan the roots.
    pub fn take_events(&self) -> (HashMap<PathBuf, u8>, bool) {
        let mut g = self
            .pending
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (
            std::mem::take(&mut g.paths),
            std::mem::take(&mut g.overflow),
        )
    }

    pub fn has_pending(&self) -> bool {
        let g = self
            .pending
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !g.paths.is_empty() || g.overflow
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

/// What a debounce round found.
#[derive(Debug, Default)]
pub struct Processed {
    pub changes: Vec<IndexChange>,
    /// Folders to list (recursively): new or moved-in ones.
    pub rescan: Vec<String>,
    /// Events were lost: list every root again.
    pub rescan_roots: bool,
}

/// Turns the collected events into index changes by looking at what is on disk
/// now. Blocking (it stats files).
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
    items.sort();

    let mut removed: Vec<String> = Vec::new();
    let mut walked: Vec<String> = Vec::new();
    let mut upserted: HashSet<String> = HashSet::new();
    let mut parents: BTreeSet<String> = BTreeSet::new();

    for (wire, flags) in items {
        if removed.iter().any(|r| is_within(r, &wire)) || walked.iter().any(|w| is_within(w, &wire))
        {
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
                if scope.root_of(&wire).is_none() {
                    continue;
                }
                out.changes.push(IndexChange::Remove { path: wire.clone() });
                if let Some(w) = watch {
                    w.forget_prefix(&wire);
                }
                removed.push(wire);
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
                if real_dir && flags & NEWLY_SEEN != 0 {
                    out.rescan.push(wire.clone());
                    walked.push(wire.clone());
                }
                if flags & (CREATED | REMOVED | MOVED_IN | MOVED_OUT | AMBIGUOUS) != 0 {
                    parents.insert(parent_wire);
                }
            }
        }
    }

    // A folder whose children changed has a new mtime of its own.
    for dir in parents {
        if upserted.contains(&dir) || walked.iter().any(|w| is_within(w, &dir)) {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::index::scope::ScopeSpec;
    use crate::paths::Flavor;
    use keepnet_proto::EntryKind;
    use keepnet_proto::agent::index::IndexSettings;
    use std::path::Path;
    use std::time::Duration;

    fn scope_for(root: &Path) -> Scope {
        let roots = vec![root.to_str().unwrap().to_string()];
        let st = IndexSettings {
            ignore: vec!["node_modules/".into(), "*.tmp".into()],
            network_mounts: vec![],
        };
        Scope::build(ScopeSpec {
            flavor: Flavor::Unix,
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
        p.to_str().unwrap().to_string()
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
        std::os::unix::fs::symlink(r.join("real"), r.join("link")).unwrap();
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
        let pending = Pending {
            inner: Mutex::new(PendingInner::default()),
            wake: Notify::new(),
        };
        for i in 0..(MAX_PENDING_PATHS + 10) {
            pending.add(PathBuf::from(format!("/x/{i}")), CREATED);
        }
        let g = pending.inner.lock().unwrap();
        assert_eq!(g.paths.len(), MAX_PENDING_PATHS);
        assert!(g.overflow);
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
        std::fs::write(r.join("watched/a.txt"), b"x").unwrap();
        std::fs::write(r.join("unwatched/b.txt"), b"x").unwrap();
        tokio::time::timeout(Duration::from_secs(5), hub.changed())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (events, overflow) = hub.take_events();
        assert!(!overflow);
        assert!(events.contains_key(&r.join("watched/a.txt")), "{events:?}");
        assert!(!events.contains_key(&r.join("unwatched/b.txt")));
        assert!(!hub.has_pending());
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
