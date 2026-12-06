//! The streaming walker: depth-first over the index scope with an explicit
//! stack, never holding more than one folder's listing part in memory, never
//! following symlinks. It produces [`IndexChange`]s through a [`Packer`] (full
//! walks and rescans) or [`DirStamp`] chunks (the reconcile walk).
//!
//! The walker runs on its own low-priority thread (see `priority.rs`) and
//! sleeps briefly every few hundred entries, so a walk of a huge disk never
//! hogs the CPU or the disk.

use super::scope::Scope;
use super::watch::WatchHub;
use crate::ops::fs::{index_entry, mtime_ms};
use crate::paths::{self, Target};
use keepnet_proto::EntryKind;
use keepnet_proto::agent::index::{
    DIR_STAMPS_CHUNK, DirStamp, INDEX_BATCH_MAX_CHANGES, IndexChange, IndexEntry,
    LISTING_PART_ENTRIES,
};
use keepnet_proto::path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The walk was cancelled (or the receiver of its output went away).
#[derive(Debug, PartialEq, Eq)]
pub struct Stop;

/// Where a walk's finished batches go.
pub trait Sink {
    /// Takes one batch worth of changes. `false` means stop walking.
    fn submit(&mut self, changes: Vec<IndexChange>) -> bool;
}

/// Packs changes into batches of at most [`INDEX_BATCH_MAX_CHANGES`] weight.
pub struct Packer<S: Sink> {
    sink: S,
    cur: Vec<IndexChange>,
    weight: usize,
}

impl<S: Sink> Packer<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            cur: Vec::new(),
            weight: 0,
        }
    }

    pub fn emit(&mut self, change: IndexChange) -> Result<(), Stop> {
        let w = change.weight();
        if !self.cur.is_empty() && self.weight + w > INDEX_BATCH_MAX_CHANGES {
            self.flush()?;
        }
        self.weight += w;
        self.cur.push(change);
        if self.weight >= INDEX_BATCH_MAX_CHANGES {
            self.flush()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<(), Stop> {
        if self.cur.is_empty() {
            return Ok(());
        }
        self.weight = 0;
        let batch = std::mem::take(&mut self.cur);
        if self.sink.submit(batch) {
            Ok(())
        } else {
            Err(Stop)
        }
    }

    pub fn into_sink(self) -> S {
        self.sink
    }
}

/// Counters the status report reads while a walk runs.
#[derive(Debug, Default)]
pub struct Progress {
    pub dirs: AtomicU64,
    pub entries: AtomicU64,
    /// Folders that couldn't be read (permissions, I/O errors).
    pub unreadable: AtomicU64,
    pub started_ms: std::sync::atomic::AtomicI64,
}

impl Progress {
    pub fn reset(&self) {
        self.dirs.store(0, Ordering::Relaxed);
        self.entries.store(0, Ordering::Relaxed);
        self.started_ms.store(super::now_ms(), Ordering::Relaxed);
    }
}

/// Sleeps a little every so many entries.
pub struct Throttle {
    every: u32,
    pause: Duration,
    n: u32,
}

impl Throttle {
    /// Light enough to keep a 100k-entry walk fast, enough to leave the disk
    /// and CPU breathing room on a slow machine.
    pub fn gentle() -> Self {
        Self {
            every: 256,
            pause: Duration::from_millis(1),
            n: 0,
        }
    }

    pub fn none() -> Self {
        Self {
            every: 0,
            pause: Duration::ZERO,
            n: 0,
        }
    }

    fn tick(&mut self) {
        if self.every == 0 {
            return;
        }
        self.n += 1;
        if self.n >= self.every {
            self.n = 0;
            std::thread::sleep(self.pause);
        }
    }
}

/// What reading one folder came to.
enum Folder {
    /// Listed; these are the sub-folders to visit.
    Listed(Vec<String>),
    /// The folder doesn't exist (any more).
    Gone,
    /// It exists but couldn't be read; its old rows are left alone.
    Unreadable,
    /// A symbolic link where a folder was expected: an entry like any other,
    /// never descended.
    Link,
}

pub struct Walk<'a> {
    pub scope: &'a Scope,
    pub watch: Option<&'a WatchHub>,
    /// Generation stamped on the watches this walk (re)establishes.
    pub sweep: u64,
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
    pub progress: &'a Progress,
    /// Called every few thousand entries so the status report can refresh.
    pub touch: &'a (dyn Fn() + Sync),
    pub throttle: Throttle,
}

fn native_of(wire: &str) -> Option<std::path::PathBuf> {
    match paths::resolve_current(wire) {
        Ok(Target::Path { native, .. }) => Some(native),
        _ => None,
    }
}

fn is_gone(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

impl Walk<'_> {
    fn check(&self) -> Result<(), Stop> {
        if (self.cancelled)() {
            Err(Stop)
        } else {
            Ok(())
        }
    }

    fn count_entry(&mut self) {
        let n = self.progress.entries.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(4096) {
            (self.touch)();
        }
        self.throttle.tick();
    }

    fn watch_dir(&self, wire: &str) {
        if let Some(w) = self.watch {
            if self.scope.under_network_mount(wire) {
                return;
            }
            w.ensure(wire, self.sweep);
        }
    }

    /// The metadata of a folder the walk is about to read. Only a configured
    /// root may be reached through a link; anything else that turns out to be
    /// one (a rescan was asked for it, or it was swapped in meanwhile) is
    /// reported as [`Folder::Link`], not followed.
    fn folder_meta(
        &self,
        wire: &str,
        native: &std::path::Path,
    ) -> std::io::Result<std::fs::Metadata> {
        if self.scope.roots.iter().any(|r| r == wire) {
            std::fs::metadata(native)
        } else {
            std::fs::symlink_metadata(native)
        }
    }

    /// True when nothing may be opened at `wire`: a mount the index leaves
    /// out, or a protected macOS location while Full Disk Access isn't
    /// there, judged under the rules as they are now. A root is followed
    /// through links when opened, so it is also judged by where it leads.
    fn off_limits(&self, wire: &str) -> bool {
        self.scope.left_out(wire)
            || (self.scope.is_root(wire) && crate::tcc::blocked_wire(wire).is_some())
    }

    /// Lists one folder as `Listing` parts and returns its sub-folders.
    fn list_folder<S: Sink>(&mut self, wire: &str, out: &mut Packer<S>) -> Result<Folder, Stop> {
        self.check()?;
        // Defense in depth: the callers already leave these out, and nothing
        // here may open a protected macOS location without Full Disk Access
        // (it can be taken away while a walk runs).
        if self.off_limits(wire) {
            return Ok(Folder::Unreadable);
        }
        let Some(native) = native_of(wire) else {
            return Ok(Folder::Gone);
        };
        // The folder's own mtime is read BEFORE the listing, so a change
        // during the listing makes the stamp look stale (and re-lists it).
        let dir_mtime = match self.folder_meta(wire, &native) {
            Ok(m) if m.is_dir() => mtime_ms(&m),
            Ok(m) if m.file_type().is_symlink() => return Ok(Folder::Link),
            Ok(_) => return Ok(Folder::Gone),
            Err(e) if is_gone(&e) => return Ok(Folder::Gone),
            Err(e) => {
                tracing::debug!("cannot read {wire}: {e}");
                self.progress.unreadable.fetch_add(1, Ordering::Relaxed);
                return Ok(Folder::Unreadable);
            }
        };
        // Watch first, then read: a change after this point fires an event.
        self.watch_dir(wire);
        let reader = match std::fs::read_dir(&native) {
            Ok(r) => r,
            Err(e) if is_gone(&e) => return Ok(Folder::Gone),
            Err(e) => {
                tracing::debug!("cannot list {wire}: {e}");
                self.progress.unreadable.fetch_add(1, Ordering::Relaxed);
                return Ok(Folder::Unreadable);
            }
        };

        let mut subdirs = Vec::new();
        let mut clears = Vec::new();
        let mut part: u32 = 0;
        let mut cur: Vec<IndexEntry> = Vec::new();
        for item in reader {
            self.check_every_so_often()?;
            let Ok(item) = item else {
                self.progress.unreadable.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            let os_name = item.file_name();
            let Some(name) = os_name.to_str() else {
                continue; // a name that can't round-trip to the file
            };
            let child = path::join(wire, name);
            let ft = item.file_type().ok();
            let is_symlink = ft.is_some_and(|t| t.is_symlink());
            if !is_symlink
                && self
                    .scope
                    .is_ignored(&child, ft.is_some_and(|t| t.is_dir()))
            {
                continue;
            }
            let meta = match item.metadata() {
                Ok(m) => m,
                Err(e) if is_gone(&e) => continue,
                Err(_) => {
                    // Listed but unreadable: keep it, flat and without details.
                    let kind = match ft {
                        Some(t) if t.is_dir() => EntryKind::Dir,
                        Some(t) if t.is_file() => EntryKind::File,
                        _ => EntryKind::Other,
                    };
                    if self.scope.is_ignored(&child, kind == EntryKind::Dir) {
                        continue;
                    }
                    cur_push(
                        &mut cur,
                        &mut part,
                        wire,
                        dir_mtime,
                        out,
                        IndexEntry {
                            name: name.to_string(),
                            kind,
                            size: 0,
                            mtime_ms: None,
                            symlink: false,
                            hidden: !cfg!(windows) && name.starts_with('.'),
                        },
                    )?;
                    self.count_entry();
                    continue;
                }
            };
            let link_path = if is_symlink {
                item.path()
            } else {
                std::path::PathBuf::new()
            };
            let entry = index_entry(name, &link_path, &meta);
            if is_symlink && self.scope.is_ignored(&child, entry.kind == EntryKind::Dir) {
                continue;
            }
            // Never descend into a link; a real folder is visited unless it
            // is a mount point the index leaves out.
            if !is_symlink && entry.kind == EntryKind::Dir {
                if self.scope.left_out(&child) {
                    clears.push(child);
                } else {
                    subdirs.push(child);
                }
            }
            cur_push(&mut cur, &mut part, wire, dir_mtime, out, entry)?;
            self.count_entry();
        }
        out.emit(IndexChange::Listing {
            dir: wire.to_string(),
            dir_mtime_ms: dir_mtime,
            part,
            last: true,
            entries: cur,
        })?;
        for dir in clears {
            out.emit(IndexChange::Clear { dir })?;
        }
        self.progress.dirs.fetch_add(1, Ordering::Relaxed);
        Ok(Folder::Listed(subdirs))
    }

    fn check_every_so_often(&self) -> Result<(), Stop> {
        // `readdir` of a million-entry folder shouldn't ignore a cancel.
        if self
            .progress
            .entries
            .load(Ordering::Relaxed)
            .is_multiple_of(1024)
        {
            self.check()?;
        }
        Ok(())
    }

    /// `start` and (with `recursive`) everything below it.
    fn tree<S: Sink>(
        &mut self,
        start: &str,
        recursive: bool,
        remove_if_gone: bool,
        out: &mut Packer<S>,
    ) -> Result<(), Stop> {
        let mut stack = vec![start.to_string()];
        while let Some(dir) = stack.pop() {
            match self.list_folder(&dir, out)? {
                Folder::Listed(subdirs) => {
                    if recursive {
                        stack.extend(subdirs.into_iter().rev());
                    }
                }
                Folder::Gone => {
                    if dir != start || remove_if_gone {
                        out.emit(IndexChange::Remove { path: dir })?;
                    }
                }
                Folder::Unreadable => {}
                Folder::Link => {
                    // Not a folder to the index: keep (or make) its entry,
                    // and drop whatever was recorded below it.
                    if dir != start || remove_if_gone {
                        self.link_entry(&dir, out)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Upserts the entry of the link at `wire` and clears what the index held
    /// below it from the time it was a folder.
    fn link_entry<S: Sink>(&mut self, wire: &str, out: &mut Packer<S>) -> Result<(), Stop> {
        let (Some(native), Some(parent)) = (native_of(wire), path::parent(wire)) else {
            return Ok(());
        };
        if let Ok(meta) = std::fs::symlink_metadata(&native) {
            out.emit(IndexChange::Upsert {
                parent: parent.to_string(),
                entry: index_entry(path::file_name(wire), &native, &meta),
            })?;
            out.emit(IndexChange::Clear {
                dir: wire.to_string(),
            })?;
        }
        Ok(())
    }

    fn virtual_root<S: Sink>(&mut self, out: &mut Packer<S>) -> Result<(), Stop> {
        let entries = self
            .scope
            .roots
            .iter()
            .filter(|r| path::parent(r) == Some("/"))
            .map(|r| IndexEntry {
                name: path::file_name(r).to_string(),
                kind: EntryKind::Dir,
                size: 0,
                mtime_ms: None,
                symlink: false,
                hidden: false,
            })
            .collect();
        out.emit(IndexChange::Listing {
            dir: "/".into(),
            dir_mtime_ms: None,
            part: 0,
            last: true,
            entries,
        })
    }

    /// The entry the hub needs for `wire` so offline browsing can reach a
    /// configured root: real metadata when readable, a bare folder otherwise.
    fn ancestor_entry(wire: &str) -> IndexEntry {
        let name = path::file_name(wire).to_string();
        // Not through a link into a place macOS would ask about.
        if let Some(native) = native_of(wire)
            && crate::tcc::blocked_wire(wire).is_none()
            && let Ok(meta) = std::fs::metadata(&native)
        {
            let mut e = index_entry(&name, &native, &meta);
            e.kind = EntryKind::Dir;
            e.size = 0;
            return e;
        }
        IndexEntry {
            name,
            kind: EntryKind::Dir,
            size: 0,
            mtime_ms: None,
            symlink: false,
            hidden: false,
        }
    }

    /// A full walk: every folder in the scope, plus the ancestors of
    /// configured roots, plus `Clear`s for the mounts that are left out.
    pub fn full<S: Sink>(&mut self, out: &mut Packer<S>) -> Result<(), Stop> {
        if self.scope.virtual_root {
            self.virtual_root(out)?;
        }
        let roots = self.scope.roots.clone();
        for root in &roots {
            self.check()?;
            if self.scope.explicit {
                for p in Scope::chain_to(root) {
                    let parent = path::parent(&p).unwrap_or("/").to_string();
                    out.emit(IndexChange::Upsert {
                        parent,
                        entry: Self::ancestor_entry(&p),
                    })?;
                }
            }
            self.tree(root, true, false, out)?;
        }
        out.flush()
    }

    /// Fresh listings of `dirs` (and everything below them when `recursive`).
    /// Folders outside the scope are skipped.
    pub fn rescan<S: Sink>(
        &mut self,
        dirs: &[String],
        recursive: bool,
        out: &mut Packer<S>,
    ) -> Result<(), Stop> {
        let mut dirs: Vec<&String> = dirs.iter().collect();
        dirs.sort();
        dirs.dedup();
        let mut covered: Option<&String> = None;
        for d in dirs {
            if recursive && covered.is_some_and(|c| super::scope::is_within(c, d)) {
                continue;
            }
            if d == "/" && self.scope.virtual_root {
                self.virtual_root(out)?;
                continue;
            }
            if !self.scope.allows(d, true) {
                tracing::debug!("not rescanning {d}: outside the index scope");
                continue;
            }
            // The hub names folders by spelling; one may now lead through a
            // link into a protected place (macOS without Full Disk Access).
            if crate::tcc::blocked_wire(d).is_some() {
                tracing::debug!("not rescanning {d}: it leads into a protected place");
                continue;
            }
            self.tree(d, recursive, true, out)?;
            if recursive {
                covered = Some(d);
            }
        }
        out.flush()
    }

    /// Every in-scope folder with its mtime, in chunks of
    /// [`DIR_STAMPS_CHUNK`] given to `send` (which returns false to stop).
    pub fn stamps(&mut self, send: &mut dyn FnMut(Vec<DirStamp>) -> bool) -> Result<(), Stop> {
        let mut chunk: Vec<DirStamp> = Vec::new();
        if self.scope.virtual_root {
            chunk.push(DirStamp {
                path: "/".into(),
                mtime_ms: None,
            });
        }
        let roots = self.scope.roots.clone();
        for root in &roots {
            let mut stack = vec![root.clone()];
            while let Some(dir) = stack.pop() {
                self.check()?;
                if self.off_limits(&dir) {
                    continue;
                }
                let Some(native) = native_of(&dir) else {
                    continue;
                };
                let Ok(meta) = self.folder_meta(&dir, &native) else {
                    continue;
                };
                if !meta.is_dir() {
                    continue;
                }
                self.watch_dir(&dir);
                chunk.push(DirStamp {
                    path: dir.clone(),
                    mtime_ms: mtime_ms(&meta),
                });
                self.progress.dirs.fetch_add(1, Ordering::Relaxed);
                if chunk.len() >= DIR_STAMPS_CHUNK && !send(std::mem::take(&mut chunk)) {
                    return Err(Stop);
                }
                let Ok(reader) = std::fs::read_dir(&native) else {
                    self.progress.unreadable.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                for item in reader.flatten() {
                    self.count_entry();
                    // Only real folders: no stat for files, no links.
                    let Ok(ft) = item.file_type() else { continue };
                    if !ft.is_dir() || ft.is_symlink() {
                        continue;
                    }
                    let os_name = item.file_name();
                    let Some(name) = os_name.to_str() else {
                        continue;
                    };
                    let child = path::join(&dir, name);
                    if self.scope.is_ignored(&child, true) || self.scope.left_out(&child) {
                        continue;
                    }
                    stack.push(child);
                }
            }
        }
        if !chunk.is_empty() && !send(chunk) {
            return Err(Stop);
        }
        Ok(())
    }
}

/// Adds an entry to the current listing part, emitting the part when it is
/// full and more is coming.
fn cur_push<S: Sink>(
    cur: &mut Vec<IndexEntry>,
    part: &mut u32,
    dir: &str,
    dir_mtime: Option<i64>,
    out: &mut Packer<S>,
    entry: IndexEntry,
) -> Result<(), Stop> {
    if cur.len() >= LISTING_PART_ENTRIES {
        out.emit(IndexChange::Listing {
            dir: dir.to_string(),
            dir_mtime_ms: dir_mtime,
            part: *part,
            last: false,
            entries: std::mem::take(cur),
        })?;
        *part += 1;
    }
    cur.push(entry);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::scope::{Mount, MountKind, ScopeSpec};
    use crate::paths::Flavor;
    use crate::paths::symlink;
    use keepnet_proto::agent::index::IndexSettings;
    use std::collections::BTreeSet;
    use std::path::Path;

    #[derive(Default)]
    struct VecSink(Vec<Vec<IndexChange>>);
    impl Sink for VecSink {
        fn submit(&mut self, changes: Vec<IndexChange>) -> bool {
            self.0.push(changes);
            true
        }
    }

    fn w(p: &Path) -> String {
        crate::paths::wire(p)
    }

    fn settings(ignore: &[&str], net: &[&str]) -> IndexSettings {
        IndexSettings {
            ignore: ignore.iter().map(|s| s.to_string()).collect(),
            network_mounts: net.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn scope(roots: &[&Path], mounts: Vec<Mount>, st: &IndexSettings) -> Scope {
        let roots: Vec<String> = roots.iter().map(|p| w(p)).collect();
        Scope::build(ScopeSpec {
            flavor: Flavor::CURRENT,
            configured_roots: &roots,
            mounts,
            settings: st,
            home: None,
        })
    }

    fn mount(p: &Path, fs: &str, kind: MountKind) -> Mount {
        Mount {
            mount_point: w(p),
            fs_type: fs.into(),
            kind,
        }
    }

    fn run<R>(
        scope: &Scope,
        f: impl FnOnce(&mut Walk<'_>, &mut Packer<VecSink>) -> R,
    ) -> (R, Vec<Vec<IndexChange>>) {
        let progress = Progress::default();
        let never = || false;
        let touch = || {};
        let mut walk = Walk {
            scope,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut out = Packer::new(VecSink::default());
        let r = f(&mut walk, &mut out);
        out.flush().ok();
        (r, out.into_sink().0)
    }

    /// Listings (dir -> sorted names with a trailing `/` for folders),
    /// removes, clears and upserts out of a batch list.
    #[derive(Default, Debug)]
    struct Summary {
        listings: std::collections::BTreeMap<String, BTreeSet<String>>,
        removes: Vec<String>,
        clears: Vec<String>,
        upserts: Vec<(String, String)>,
    }

    fn summarize(batches: &[Vec<IndexChange>]) -> Summary {
        let mut s = Summary::default();
        for c in batches.iter().flatten() {
            match c {
                IndexChange::Listing { dir, entries, .. } => {
                    let set = s.listings.entry(dir.clone()).or_default();
                    for e in entries {
                        set.insert(if e.kind == EntryKind::Dir {
                            format!("{}/", e.name)
                        } else {
                            e.name.clone()
                        });
                    }
                }
                IndexChange::Remove { path } => s.removes.push(path.clone()),
                IndexChange::Clear { dir } => s.clears.push(dir.clone()),
                IndexChange::Upsert { parent, entry } => {
                    s.upserts.push((parent.clone(), entry.name.clone()))
                }
            }
        }
        s
    }

    fn names(s: &Summary, dir: &Path) -> Vec<String> {
        s.listings[&w(dir)].iter().cloned().collect()
    }

    fn tree() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("docs/2024")).unwrap();
        std::fs::create_dir_all(r.join("photos")).unwrap();
        std::fs::write(r.join("a.txt"), b"hello").unwrap();
        std::fs::write(r.join("docs/b.md"), b"# b").unwrap();
        std::fs::write(r.join("docs/2024/c.csv"), b"1,2").unwrap();
        std::fs::write(r.join("photos/p.jpg"), b"jpg").unwrap();
        t
    }

    #[test]
    fn a_full_walk_lists_every_folder_with_mtimes() {
        let t = tree();
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let (res, batches) = run(&sc, |wk, out| wk.full(out));
        assert_eq!(res, Ok(()));
        let s = summarize(&batches);
        let r = t.path();
        assert_eq!(names(&s, r), ["a.txt", "docs/", "photos/"]);
        assert_eq!(names(&s, &r.join("docs")), ["2024/", "b.md"]);
        assert_eq!(names(&s, &r.join("docs/2024")), ["c.csv"]);
        assert_eq!(names(&s, &r.join("photos")), ["p.jpg"]);
        assert_eq!(s.listings.len(), 4);
        // Sizes, kinds and mtimes come along; the folder's mtime is on the listing.
        let entries: Vec<_> = batches
            .iter()
            .flatten()
            .filter_map(|c| match c {
                IndexChange::Listing {
                    dir,
                    entries,
                    dir_mtime_ms,
                    last,
                    ..
                } if *dir == w(r) => Some((entries.clone(), *dir_mtime_ms, *last)),
                _ => None,
            })
            .collect();
        let (e, mtime, last) = &entries[0];
        assert!(*last && mtime.unwrap() > 1_600_000_000_000);
        let a = e.iter().find(|e| e.name == "a.txt").unwrap();
        assert_eq!((a.kind, a.size, a.symlink), (EntryKind::File, 5, false));
        assert!(a.mtime_ms.unwrap() > 1_600_000_000_000);
    }

    #[test]
    fn explicit_roots_get_ancestor_upserts_first() {
        let t = tree();
        let st = settings(&[], &[]);
        let root = t.path().join("docs");
        let sc = scope(&[&root], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        // Every ancestor from the top down, then the root's own entry.
        let chain = Scope::chain_to(&w(&root));
        assert_eq!(s.upserts.len(), chain.len());
        for (i, p) in chain.iter().enumerate() {
            assert_eq!(s.upserts[i].0, path::parent(p).unwrap_or("/"));
            assert_eq!(s.upserts[i].1, path::file_name(p));
        }
        assert_eq!(s.upserts.last().unwrap().1, "docs");
        // They come before the listing of the root.
        let first_listing = batches
            .iter()
            .flatten()
            .position(|c| matches!(c, IndexChange::Listing { .. }))
            .unwrap();
        assert_eq!(first_listing, chain.len());
        // Only the root's subtree is listed.
        assert_eq!(s.listings.len(), 2);
        assert!(!s.listings.contains_key(&w(t.path())));
        // The ancestors really are folders with a modified time.
        let up = batches.iter().flatten().find_map(|c| match c {
            IndexChange::Upsert { entry, .. } if entry.name == "docs" => Some(entry.clone()),
            _ => None,
        });
        let up = up.unwrap();
        assert_eq!(up.kind, EntryKind::Dir);
        assert!(up.mtime_ms.is_some());
    }

    #[test]
    fn ignored_names_are_left_out_and_not_descended() {
        let t = tree();
        let r = t.path();
        std::fs::create_dir_all(r.join("docs/node_modules/pkg")).unwrap();
        std::fs::write(r.join("docs/node_modules/pkg/i.js"), b"x").unwrap();
        std::fs::write(r.join("docs/keep.tmp"), b"x").unwrap();
        std::fs::write(r.join("photos/.DS_Store"), b"x").unwrap();
        // A *file* called like a folder-only pattern is kept.
        std::fs::write(r.join("node_modules"), b"x").unwrap();
        let st = settings(
            &[
                "node_modules/",
                "*.tmp",
                ".DS_Store",
                &format!("{}/photos/skip", w(r)),
            ],
            &[],
        );
        std::fs::create_dir(r.join("photos/skip")).unwrap();
        std::fs::write(r.join("photos/skip/z"), b"x").unwrap();
        let sc = scope(&[r], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        assert_eq!(names(&s, &r.join("docs")), ["2024/", "b.md"]);
        assert_eq!(names(&s, &r.join("photos")), ["p.jpg"]);
        assert!(
            names(&s, r).contains(&"node_modules".to_string()),
            "a file with that name stays"
        );
        assert!(
            !s.listings
                .keys()
                .any(|k| k.contains("node_modules") || k.contains("skip"))
        );
    }

    #[test]
    fn symlinks_are_listed_but_never_followed() {
        let t = tree();
        let r = t.path();
        symlink(r.join("docs"), r.join("link-to-docs")).unwrap();
        symlink(r.join("a.txt"), r.join("link-to-file")).unwrap();
        symlink(r, r.join("docs/loop")).unwrap();
        symlink(r.join("gone"), r.join("dangling")).unwrap();
        let st = settings(&[], &[]);
        let sc = scope(&[r], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        // Still exactly four folders: no listing of any link or the loop.
        assert_eq!(s.listings.len(), 4, "{:?}", s.listings.keys());
        let all: Vec<IndexEntry> = batches
            .iter()
            .flatten()
            .filter_map(|c| match c {
                IndexChange::Listing { entries, .. } => Some(entries.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        let by = |n: &str| all.iter().find(|e| e.name == n).unwrap().clone();
        let ld = by("link-to-docs");
        assert!(ld.symlink);
        assert_eq!(ld.kind, EntryKind::Dir, "kind of the target, like listings");
        let lf = by("link-to-file");
        assert_eq!((lf.symlink, lf.kind, lf.size), (true, EntryKind::File, 5));
        assert!(by("dangling").symlink);
        assert_eq!(by("dangling").kind, EntryKind::Other);
        assert!(by("loop").symlink);
    }

    /// A home folder with `Documents` (protected) and `projects` inside.
    fn mac_home() -> (tempfile::TempDir, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(t.path()).unwrap().join("home");
        std::fs::create_dir_all(home.join("Documents/secret")).unwrap();
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::fs::write(home.join("Documents/secret/a.txt"), b"a").unwrap();
        std::fs::write(home.join("projects/b.txt"), b"b").unwrap();
        (t, home)
    }

    #[test]
    fn a_walk_that_started_before_the_grant_was_taken_away_stops_listing_protected_places() {
        let (_t, home) = mac_home();
        let st = settings(&[], &[]);
        // The scope is built while nothing is protected (the grant is there).
        let sc = scope(&[&home], vec![], &st);
        let guard = crate::tcc::force_policy_for_tests(&home, true);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        assert!(s.listings.contains_key(&w(&home.join("Documents/secret"))));
        // The grant goes away: the same scope, run again (a queued job, or
        // the rest of a running walk), leaves protected places alone.
        guard.set_granted(false);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        assert!(s.listings.contains_key(&w(&home)));
        assert!(s.listings.contains_key(&w(&home.join("projects"))));
        assert!(!s.listings.contains_key(&w(&home.join("Documents"))));
        assert!(!s.listings.contains_key(&w(&home.join("Documents/secret"))));
        assert_eq!(s.clears, [w(&home.join("Documents"))]);
        // A rescan and the folder stamps skip them too.
        let (res, batches) = run(&sc, |wk, out| {
            wk.rescan(&[w(&home.join("Documents/secret"))], true, out)
        });
        assert_eq!(res, Ok(()));
        assert!(summarize(&batches).listings.is_empty());
        let mut stamped = Vec::new();
        let (res, _) = run(&sc, |wk, _| {
            wk.stamps(&mut |c| {
                stamped.extend(c.into_iter().map(|d| d.path));
                true
            })
        });
        assert_eq!(res, Ok(()));
        assert!(stamped.contains(&w(&home.join("projects"))));
        assert!(
            !stamped.iter().any(|p| p.contains("Documents")),
            "{stamped:?}"
        );
    }

    // Unix only: the macOS protection reads a link's own text, and its
    // link reader takes a wire path as a native one, which only Unix has.
    #[cfg(unix)]
    #[test]
    fn a_root_that_leads_into_a_protected_place_is_not_opened() {
        let (t, home) = mac_home();
        let base = std::fs::canonicalize(t.path()).unwrap();
        symlink(home.join("Documents"), base.join("shortcut")).unwrap();
        let st = settings(&[], &[]);
        // Built without protection: the root is kept.
        let sc = scope(&[&base.join("shortcut")], vec![], &st);
        let _guard = crate::tcc::force_policy_for_tests(&home, false);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        assert!(summarize(&batches).listings.is_empty(), "{batches:?}");
        let mut stamped = 0;
        let (_, _) = run(&sc, |wk, _| {
            wk.stamps(&mut |c| {
                stamped += c.len();
                true
            })
        });
        assert_eq!(stamped, 0);
    }

    #[test]
    fn excluded_mounts_appear_in_the_listing_but_are_cleared_not_walked() {
        let t = tree();
        let r = t.path();
        std::fs::create_dir_all(r.join("proc-like/inner")).unwrap();
        std::fs::write(r.join("proc-like/inner/x"), b"x").unwrap();
        std::fs::create_dir_all(r.join("share/deep")).unwrap();
        std::fs::write(r.join("share/deep/y.txt"), b"y").unwrap();
        std::fs::create_dir_all(r.join("layer")).unwrap();
        let mounts = vec![
            mount(&r.join("proc-like"), "proc", MountKind::Pseudo),
            mount(&r.join("share"), "cifs", MountKind::Network),
            mount(&r.join("layer"), "overlay", MountKind::Overlay),
        ];
        let st = settings(&[], &[]);
        let sc = scope(&[r], mounts.clone(), &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        assert!(names(&s, r).contains(&"proc-like/".to_string()));
        assert!(names(&s, r).contains(&"share/".to_string()));
        let mut clears = s.clears.clone();
        clears.sort();
        assert_eq!(
            clears,
            [
                w(&r.join("layer")),
                w(&r.join("proc-like")),
                w(&r.join("share"))
            ]
        );
        assert!(
            !s.listings
                .keys()
                .any(|k| k.contains("proc-like/") || k.contains("share/") || k.ends_with("/layer"))
        );
        // The clears come after the listing of their parent.
        let flat: Vec<_> = batches.iter().flatten().collect();
        let root_listing = flat
            .iter()
            .position(|c| matches!(c, IndexChange::Listing { dir, .. } if *dir == w(r)))
            .unwrap();
        let first_clear = flat
            .iter()
            .position(|c| matches!(c, IndexChange::Clear { .. }))
            .unwrap();
        assert!(first_clear > root_listing);

        // Opting the network mount in indexes it.
        let st = settings(&[], &[&w(&r.join("share"))]);
        let sc = scope(&[r], mounts, &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        assert_eq!(names(&s, &r.join("share/deep")), ["y.txt"]);
        assert!(!s.clears.contains(&w(&r.join("share"))));
        assert!(s.clears.contains(&w(&r.join("proc-like"))));
    }

    #[test]
    fn big_folders_split_into_parts_and_batches_stay_within_the_weight() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let n = LISTING_PART_ENTRIES * 2 + 5;
        for i in 0..n {
            std::fs::write(r.join(format!("f{i:05}")), b"").unwrap();
        }
        let st = settings(&[], &[]);
        let sc = scope(&[r], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let parts: Vec<_> = batches
            .iter()
            .flatten()
            .filter_map(|c| match c {
                IndexChange::Listing {
                    part,
                    last,
                    entries,
                    ..
                } => Some((*part, *last, entries.len())),
                _ => None,
            })
            .collect();
        assert_eq!(parts, [(0, false, 2000), (1, false, 2000), (2, true, 5)]);
        for b in &batches {
            let weight: usize = b.iter().map(IndexChange::weight).sum();
            assert!(weight <= INDEX_BATCH_MAX_CHANGES, "{weight}");
        }
        // Exactly one part when the folder holds exactly 2000 entries.
        let t2 = tempfile::tempdir().unwrap();
        for i in 0..LISTING_PART_ENTRIES {
            std::fs::write(t2.path().join(format!("g{i}")), b"").unwrap();
        }
        let sc = scope(&[t2.path()], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let parts: Vec<_> = batches
            .iter()
            .flatten()
            .filter_map(|c| match c {
                IndexChange::Listing {
                    part,
                    last,
                    entries,
                    ..
                } => Some((*part, *last, entries.len())),
                _ => None,
            })
            .collect();
        assert_eq!(parts, [(0, true, 2000)]);
    }

    #[test]
    fn many_small_folders_pack_into_few_batches() {
        let t = tempfile::tempdir().unwrap();
        for d in 0..50 {
            let dir = t.path().join(format!("d{d}"));
            std::fs::create_dir(&dir).unwrap();
            for f in 0..100 {
                std::fs::write(dir.join(format!("f{f}")), b"").unwrap();
            }
        }
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        // 50 folders * 100 files, the root's 50 folder entries, and one
        // upsert per folder on the way down to the root.
        let total: usize = batches.iter().flatten().map(IndexChange::weight).sum();
        let chain = Scope::chain_to(&w(t.path())).len();
        assert_eq!(total, 5000 + 50 + chain, "{total}");
        assert!(batches.len() <= 4, "{}", batches.len());
        assert!(
            batches.iter().all(
                |b| b.iter().map(IndexChange::weight).sum::<usize>() <= INDEX_BATCH_MAX_CHANGES
            )
        );
    }

    #[test]
    fn rescan_lists_one_folder_or_a_subtree_and_removes_vanished_ones() {
        let t = tree();
        let r = t.path();
        let st = settings(&["node_modules/"], &[]);
        let sc = scope(&[r], vec![], &st);
        let docs = w(&r.join("docs"));
        let (res, batches) = run(&sc, |wk, out| {
            wk.rescan(std::slice::from_ref(&docs), false, out)
        });
        assert_eq!(res, Ok(()));
        let s = summarize(&batches);
        assert_eq!(
            s.listings.keys().cloned().collect::<Vec<_>>(),
            std::slice::from_ref(&docs)
        );

        let (_, batches) = run(&sc, |wk, out| {
            wk.rescan(&[docs.clone(), w(&r.join("docs/2024"))], true, out)
        });
        let s = summarize(&batches);
        assert_eq!(s.listings.len(), 2, "the nested folder isn't walked twice");

        // A folder that no longer exists is removed; one outside the scope,
        // or inside an ignored folder, is skipped.
        std::fs::create_dir_all(r.join("docs/node_modules/x")).unwrap();
        let gone = w(&r.join("gone"));
        let ignored = w(&r.join("docs/node_modules/x"));
        let outside = w(&std::env::temp_dir());
        let (_, batches) = run(&sc, |wk, out| {
            wk.rescan(&[gone.clone(), ignored, outside, "/".into()], false, out)
        });
        let s = summarize(&batches);
        assert_eq!(s.removes, [gone]);
        assert!(s.listings.is_empty());
    }

    #[test]
    fn a_rescan_of_a_link_lists_nothing_below_it() {
        let t = tree();
        let r = t.path();
        symlink(r.join("docs"), r.join("link-to-docs")).unwrap();
        let st = settings(&[], &[]);
        let sc = scope(&[r], vec![], &st);
        let link = w(&r.join("link-to-docs"));
        for recursive in [false, true] {
            let (res, batches) = run(&sc, |wk, out| {
                wk.rescan(std::slice::from_ref(&link), recursive, out)
            });
            assert_eq!(res, Ok(()));
            let s = summarize(&batches);
            // Never read through the link; the entry is kept as a plain one,
            // and whatever the index held below it (from when it was a real
            // folder) is dropped.
            assert!(s.listings.is_empty(), "{:?}", s.listings.keys());
            assert!(s.removes.is_empty(), "the link itself stays");
            assert_eq!(s.upserts, [(w(r), "link-to-docs".to_string())]);
            assert_eq!(s.clears, std::slice::from_ref(&link));
        }
        // A configured root may be a link: that is followed.
        let sc = scope(&[&r.join("link-to-docs")], vec![], &st);
        let (_, batches) = run(&sc, |wk, out| wk.full(out));
        let s = summarize(&batches);
        assert_eq!(names(&s, &r.join("link-to-docs")), ["2024/", "b.md"]);
    }

    #[test]
    fn stamps_skip_links_below_the_roots() {
        let t = tree();
        let r = t.path();
        symlink(r.join("docs"), r.join("link")).unwrap();
        let st = settings(&[], &[]);
        let sc = scope(&[r], vec![], &st);
        let progress = Progress::default();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut chunks = Vec::new();
        walk.stamps(&mut |c| {
            chunks.push(c);
            true
        })
        .unwrap();
        assert!(
            !chunks
                .concat()
                .iter()
                .any(|s| s.path.ends_with("/link") || s.path.contains("/link/"))
        );
    }

    #[test]
    fn stamps_cover_only_folders_in_scope() {
        let t = tree();
        let r = t.path();
        std::fs::create_dir_all(r.join("docs/node_modules/x")).unwrap();
        std::fs::create_dir_all(r.join("mnt/inner")).unwrap();
        symlink(r.join("docs"), r.join("link")).unwrap();
        let mounts = vec![mount(&r.join("mnt"), "nfs4", MountKind::Network)];
        let st = settings(&["node_modules/"], &[]);
        let sc = scope(&[r], mounts, &st);
        let progress = Progress::default();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut chunks = Vec::new();
        walk.stamps(&mut |c| {
            chunks.push(c);
            true
        })
        .unwrap();
        let stamps: Vec<_> = chunks.concat();
        let paths: BTreeSet<_> = stamps.iter().map(|s| s.path.clone()).collect();
        let expect: BTreeSet<_> = ["", "/docs", "/docs/2024", "/photos"]
            .iter()
            .map(|p| format!("{}{p}", w(r)))
            .collect();
        assert_eq!(paths, expect);
        assert!(
            stamps
                .iter()
                .all(|s| s.mtime_ms.unwrap() > 1_600_000_000_000)
        );
        assert_eq!(paths.len(), stamps.len(), "no folder twice");
    }

    #[test]
    fn stamps_stream_in_chunks_and_stop_when_the_receiver_goes() {
        let t = tempfile::tempdir().unwrap();
        for d in 0..(DIR_STAMPS_CHUNK + 10) {
            std::fs::create_dir(t.path().join(format!("d{d}"))).unwrap();
        }
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let progress = Progress::default();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut sizes = Vec::new();
        walk.stamps(&mut |c| {
            sizes.push(c.len());
            true
        })
        .unwrap();
        assert_eq!(sizes, [DIR_STAMPS_CHUNK, 11]);
        let mut calls = 0;
        let res = walk.stamps(&mut |_| {
            calls += 1;
            false
        });
        assert_eq!(res, Err(Stop));
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_cancelled_walk_stops() {
        let t = tree();
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let progress = Progress::default();
        let cancel = || true;
        let touch = || {};
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &cancel,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut out = Packer::new(VecSink::default());
        assert_eq!(walk.full(&mut out), Err(Stop));
        assert!(out.into_sink().0.is_empty());
    }

    #[test]
    fn a_sink_that_refuses_stops_the_walk() {
        struct Refuse;
        impl Sink for Refuse {
            fn submit(&mut self, _: Vec<IndexChange>) -> bool {
                false
            }
        }
        let t = tree();
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let progress = Progress::default();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut out = Packer::new(Refuse);
        assert_eq!(walk.full(&mut out), Err(Stop));
    }

    // Unix only: a folder is made unreadable with a permission mode, which
    // Windows has no equivalent of short of editing ACLs.
    #[cfg(unix)]
    #[test]
    fn unreadable_folders_are_counted_and_not_listed() {
        use std::os::unix::fs::PermissionsExt;
        let t = tree();
        let locked = t.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("x"), b"").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&locked).is_ok();
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let progress = Progress::default();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut out = Packer::new(VecSink::default());
        walk.full(&mut out).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let s = summarize(&out.into_sink().0);
        // The folder itself is listed in its parent either way.
        assert!(names(&s, t.path()).contains(&"locked/".to_string()));
        if !readable {
            assert_eq!(progress.unreadable.load(Ordering::Relaxed), 1);
            assert!(!s.listings.contains_key(&w(&locked)));
        }
    }

    #[test]
    fn walk_progress_counts_folders_and_entries() {
        let t = tree();
        let st = settings(&[], &[]);
        let sc = scope(&[t.path()], vec![], &st);
        let progress = Progress::default();
        progress.reset();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &sc,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: Throttle::none(),
        };
        let mut out = Packer::new(VecSink::default());
        walk.full(&mut out).unwrap();
        assert_eq!(progress.dirs.load(Ordering::Relaxed), 4);
        // a.txt, docs, photos, b.md, 2024, c.csv, p.jpg
        assert_eq!(progress.entries.load(Ordering::Relaxed), 7);
        assert!(progress.started_ms.load(Ordering::Relaxed) > 0);
    }
}
