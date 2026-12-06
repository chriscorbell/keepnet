//! What the integration tests can see of the indexer's inside, with the
//! `test-hooks` feature only (the tests enable it through a dev-dependency;
//! a normal build doesn't compile this module).
//!
//! Each hook is a set of strings that only grows. Every entry is a path or an
//! epoch that is unique to one test's temp folder or journal, so tests that
//! run side by side in one process only look at their own.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

struct Log(Mutex<BTreeSet<String>>);

impl Log {
    const fn new() -> Self {
        Self(Mutex::new(BTreeSet::new()))
    }

    fn add(&self, items: impl IntoIterator<Item = String>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(items);
    }

    fn all(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }
}

static RELISTED: Log = Log::new();
static JOURNALED: Log = Log::new();
static SETTLED: Log = Log::new();
static BLOCKED: Log = Log::new();
static SAVE_DELAYS: Mutex<Vec<(PathBuf, Duration)>> = Mutex::new(Vec::new());

/// A watcher round found changes while a walk was queued or running and
/// queued these folders to be listed again behind it.
pub(super) fn relisted_behind_walk(dirs: &[String]) {
    RELISTED.add(dirs.iter().cloned());
}

/// A watcher round appended these paths (the changed entries, or the folders
/// of a listing) to the journal.
pub(super) fn journaled_by_watcher(paths: impl IntoIterator<Item = String>) {
    JOURNALED.add(paths);
}

/// The `DirStamps` answer of a reconcile was handed over whole, so the
/// journal with this epoch stopped asking for that reconcile.
pub(super) fn reconcile_settled(epoch: &str) {
    SETTLED.add([epoch.to_string()]);
}

/// A walk that fills journal `epoch`, whose last batch is `last_seq`, is
/// holding changes it can't hand over until the hub acknowledges some.
pub(super) fn walk_waits_for_acks(epoch: &str, last_seq: u64) {
    BLOCKED.add([format!("{epoch} {last_seq}")]);
}

/// Makes every save of a *finished* index state to `path` take `delay` longer
/// (the state is written on the blocking pool, so only the save is slowed).
pub fn slow_down_state_saves(path: &Path, delay: Duration) {
    SAVE_DELAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((path.to_path_buf(), delay));
}

/// Called before the state is written to `path`.
pub(super) fn before_state_save(path: &Path, finished: bool) {
    if !finished {
        return;
    }
    let delay = SAVE_DELAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(p, _)| p == path)
        .map(|(_, d)| *d);
    if let Some(d) = delay {
        std::thread::sleep(d);
    }
}

/// The folders (wire paths) that watcher rounds queued for a fresh listing
/// behind a running walk, so far.
pub fn folders_relisted_behind_a_walk() -> Vec<String> {
    RELISTED.all()
}

/// The paths (wire paths) that watcher rounds put into the journal, so far.
pub fn paths_journaled_by_the_watcher() -> Vec<String> {
    JOURNALED.all()
}

/// The epochs of journals whose walk has had to wait for acknowledgements,
/// so far.
pub fn walks_waiting_for_acks() -> Vec<String> {
    let mut epochs: Vec<String> = BLOCKED
        .all()
        .into_iter()
        .filter_map(|e| e.split_once(' ').map(|(epoch, _)| epoch.to_string()))
        .collect();
    epochs.dedup();
    epochs
}

/// The walk filling journal `epoch` has had to wait for acknowledgements
/// with `last_seq` as its last batch: it tried to add the one after.
pub fn walk_waited_for_acks_at(epoch: &str, last_seq: u64) -> bool {
    BLOCKED.all().contains(&format!("{epoch} {last_seq}"))
}

/// The epochs of journals whose reconcile was settled, so far.
pub fn settled_reconciles() -> Vec<String> {
    SETTLED.all()
}
