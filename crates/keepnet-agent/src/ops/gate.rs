//! The gate every blocking filesystem operation passes through.
//!
//! A read that hangs in the kernel (a dead network mount) can't be
//! interrupted: the request times out and is answered, but its thread stays
//! stuck until the OS gives up. Every retry would add another stuck thread,
//! and the blocking pool (512 threads by default) is shared with everything
//! else the agent does, so one dead mount could stall every other folder.
//!
//! So blocking work is keyed by the mount it touches, and each key has a
//! fixed number of slots:
//!
//! * A slot is owned by the blocking thread itself and given back only when
//!   that thread returns, so stuck threads stay counted.
//! * When a key has no free slot, new work on it fails at once with
//!   [`ErrorCode::Timeout`] instead of queueing. Work on other mounts is not
//!   affected.
//! * Quick metadata work (stat, listing, opening, rename) and long work
//!   (copying, hashing, uploading, deleting trees) have separate slot pools
//!   per key, and so does optional work (a folder's item count, an image's
//!   size, which Details leaves out when it can't be had). A handful of big
//!   transfers on a mount must not make browsing it fail, and a stuck listing
//!   must not block a transfer that is already running; each pool is only
//!   filled by its own kind of work.
//! * Reading and writing an open file is gated too ([`file::GatedFile`]): each
//!   read or write is one long call on the mount the file is on. Opening
//!   through the gate and then reading through an ungated handle would let a
//!   mount that hangs after the open park one more thread per retry.
//! * A ceiling over all keys keeps the agent well under the blocking pool's
//!   size even when many mounts hang at once.
//!
//! The key is found without touching the disk (a `stat` to find the device
//! could itself hang): a lexical longest-prefix match over the mount points
//! the OS lists. On Linux that is `/proc/self/mounts`, on macOS the kernel's
//! mount table (`getfsstat` without waiting), refreshed every few seconds in
//! the background: reading the table can itself wait on the kernel while a
//! hung mount is being unmounted, so a lookup is never made to wait for it and
//! uses the previous list meanwhile. On Windows the key is the drive (`/C:`) or the share (`/UNC/server/share`).
//! A symbolic link that leads onto another mount is judged by where the link
//! sits, since following it would mean touching the disk.
//!
//! Requests set their [`Scope`] (the class of work and the paths it touches)
//! once, and every [`blocking`] call inside it is gated on that scope, so a
//! new blocking call in an operation can't forget the gate.

use crate::paths::Flavor;
use keepnet_proto::{ErrorBody, ErrorCode, path};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

/// Quick slots per mount: stat, listing, opening a file, rename, mkdir.
pub const QUICK_SLOTS: usize = 16;
/// Long slots per mount: copies, hashing, uploads, tree removal, tree walks.
pub const LONG_SLOTS: usize = 32;
/// Optional slots per mount: a folder's item count, an image's size. Small,
/// because the answer is simply left out when none is free.
pub const OPTIONAL_SLOTS: usize = 4;
/// Slots over every mount together (the blocking pool holds 512 threads).
pub const GLOBAL_SLOTS: usize = 256;
/// How long the list of mount points is trusted.
const MOUNTS_TTL: Duration = Duration::from_secs(15);
/// After an operation was refused (a mount may have just been made, or may be
/// hanging), the list is read again early, but no more often than this.
const MOUNTS_EARLY_REFRESH: Duration = Duration::from_secs(1);
/// Past this many keys, keys with nothing running are forgotten.
const MAX_KEYS: usize = 256;

/// Which pool of a key's slots work uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// Metadata and small steps that normally finish in milliseconds.
    Quick,
    /// Work that legitimately holds a thread for a long time.
    Long,
    /// Extras that are skipped when no slot is free, so few slots: the
    /// answer is better left out than queued behind a stuck read.
    Optional,
}

/// What a blocking call is keyed by: a mount point (a wire path), a drive or
/// share on Windows, or a name for work that spans mounts (the trash).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MountKey(Arc<str>);

impl MountKey {
    pub fn named(name: &str) -> MountKey {
        MountKey(Arc::from(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The key as a person reads it in an error: the root of the machine is
    /// "the system drive", not a bare "/".
    fn describe(&self) -> &str {
        match self.as_str() {
            "/" => "the system drive",
            "other" => "other places",
            key => key,
        }
    }
}

/// Where the mount points come from.
type MountSource = dyn Fn() -> Vec<String> + Send + Sync;

/// The mount points of this machine as wire paths, cheap to ask.
pub struct Mounts {
    flavor: Flavor,
    ttl: Duration,
    shared: Arc<SharedMounts>,
}

struct SharedMounts {
    source: Box<MountSource>,
    state: Mutex<MountState>,
}

struct MountState {
    /// When the set was last read; `None` before the first read.
    at: Option<Instant>,
    set: Arc<HashSet<String>>,
    /// A read is running on its thread (at most one at a time).
    refreshing: bool,
    /// Something suggests the set is out of date (an operation was refused).
    stale: bool,
}

/// Clears `refreshing` when the reading thread ends, whatever happens to it.
struct RefreshDone(Arc<SharedMounts>);

impl Drop for RefreshDone {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.refreshing = false;
    }
}

impl Mounts {
    pub fn new(
        flavor: Flavor,
        ttl: Duration,
        source: impl Fn() -> Vec<String> + Send + Sync + 'static,
    ) -> Mounts {
        Mounts {
            flavor,
            ttl,
            shared: Arc::new(SharedMounts {
                source: Box::new(source),
                state: Mutex::new(MountState {
                    at: None,
                    set: Arc::default(),
                    refreshing: false,
                    stale: false,
                }),
            }),
        }
    }

    /// A fixed list of mount points (wire paths), for tests.
    pub fn fixed(flavor: Flavor, mounts: &[&str]) -> Mounts {
        let mounts: Vec<String> = mounts.iter().map(|m| (*m).to_string()).collect();
        Mounts::new(flavor, Duration::MAX, move || mounts.clone())
    }

    /// This machine's mount table.
    pub fn system() -> Mounts {
        Mounts::new(Flavor::CURRENT, MOUNTS_TTL, system_mounts)
    }

    /// The mount points as last read. The very first call has nothing to
    /// serve and reads them itself; after that a stale list is read again on
    /// a thread of its own, and this returns the old one without waiting:
    /// listing the mounts can block in the kernel while a hung mount is being
    /// unmounted, and that must not stall the caller (an async worker) nor
    /// whoever asks next.
    fn set(&self) -> Arc<HashSet<String>> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(at) = state.at else {
            state.set = Arc::new((self.shared.source)().into_iter().collect());
            state.at = Some(Instant::now());
            return Arc::clone(&state.set);
        };
        let age = at.elapsed();
        let due = age >= self.ttl || (state.stale && age >= MOUNTS_EARLY_REFRESH);
        if due && !state.refreshing {
            state.refreshing = true;
            state.stale = false;
            let shared = Arc::clone(&self.shared);
            let spawned = std::thread::Builder::new()
                .name("keepnet-mounts".into())
                .spawn(move || {
                    let _done = RefreshDone(Arc::clone(&shared));
                    let set: HashSet<String> = (shared.source)().into_iter().collect();
                    let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.set = Arc::new(set);
                    state.at = Some(Instant::now());
                });
            if spawned.is_err() {
                state.refreshing = false;
            }
        }
        Arc::clone(&state.set)
    }

    /// Asks for the list to be read again soon (a call was refused: a mount
    /// made since the last read may be charged to its parent, or one may be
    /// hanging). Cheap; never waits.
    pub fn note_refusal(&self) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stale = true;
    }

    /// The key of `wire`: its mount (the longest mount point that is a
    /// folder-wise prefix of it). Never touches the disk.
    pub fn key(&self, wire: &str) -> MountKey {
        let Ok(wire) = path::normalize(wire) else {
            return MountKey::named("other");
        };
        match self.flavor {
            Flavor::Windows => windows_key(&wire),
            Flavor::Unix => {
                let mounts = self.set();
                let mut at = wire.as_str();
                loop {
                    if mounts.contains(at) {
                        return MountKey(Arc::from(at));
                    }
                    match path::parent(at) {
                        Some(parent) => at = parent,
                        None => return MountKey::named("/"),
                    }
                }
            }
        }
    }
}

/// `/C:/x` is keyed `/C:`, `/UNC/server/share/x` is `/UNC/server/share`.
fn windows_key(wire: &str) -> MountKey {
    let mut segs = path::segments(wire);
    match segs.next() {
        Some(first) if path::is_drive_segment(first) => MountKey::named(&format!("/{first}")),
        Some("UNC") => match (segs.next(), segs.next()) {
            (Some(server), Some(share)) => MountKey::named(&format!("/UNC/{server}/{share}")),
            _ => MountKey::named("other"),
        },
        _ => MountKey::named("other"),
    }
}

#[cfg(target_os = "linux")]
fn system_mounts() -> Vec<String> {
    // The kernel generates this file; reading it touches no mount.
    let Ok(text) = std::fs::read_to_string("/proc/self/mounts") else {
        return Vec::new();
    };
    parse_proc_mounts(&text)
}

#[cfg(target_os = "macos")]
fn system_mounts() -> Vec<String> {
    super::volumes::mount_table()
        .into_iter()
        .filter_map(|d| crate::paths::native_to_wire(Flavor::Unix, &d.mount_point))
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn system_mounts() -> Vec<String> {
    Vec::new()
}

/// The mount points of a `/proc/self/mounts` listing, as wire paths.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_proc_mounts(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.split(' ').nth(1))
        .filter_map(|raw| path::normalize(&unescape_mount(raw)).ok())
        .collect()
}

/// Undoes the octal escapes of the mount table (`\040` for a space, `\011`
/// for a tab, `\012` for a newline, `\134` for a backslash).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn unescape_mount(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 4])
                .ok()
                .and_then(|oct| u8::from_str_radix(oct, 8).ok())
        {
            out.push(byte);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The slots of a [`Gate`].
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub quick: usize,
    pub long: usize,
    pub optional: usize,
    pub global: usize,
}

impl Limits {
    fn of(&self, class: Class) -> usize {
        match class {
            Class::Quick => self.quick,
            Class::Long => self.long,
            Class::Optional => self.optional,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            quick: QUICK_SLOTS,
            long: LONG_SLOTS,
            optional: OPTIONAL_SLOTS,
            global: GLOBAL_SLOTS,
        }
    }
}

/// What a request does to the disk: the class of its work and the mounts it
/// touches. Work that touches several mounts holds one slot on each.
#[derive(Debug, Clone)]
pub struct Scope {
    class: Class,
    keys: Arc<[MountKey]>,
}

tokio::task_local! {
    static CURRENT: Scope;
}

impl Scope {
    pub fn new(class: Class, mut keys: Vec<MountKey>) -> Scope {
        keys.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        keys.dedup();
        Scope {
            class,
            keys: keys.into(),
        }
    }

    /// Work on `wires` (wire paths), keyed by this machine's mounts.
    pub fn paths(class: Class, wires: &[&str]) -> Scope {
        Scope::paths_on(Gate::system(), class, wires)
    }

    /// Like [`Self::paths`], keyed by `gate`'s mounts.
    pub fn paths_on(gate: &Gate, class: Class, wires: &[&str]) -> Scope {
        Scope::new(class, wires.iter().map(|w| gate.mounts.key(w)).collect())
    }

    /// Work that spans mounts and is keyed by a name of its own.
    pub fn named(class: Class, name: &str) -> Scope {
        Scope::new(class, vec![MountKey::named(name)])
    }

    pub fn class(&self) -> Class {
        self.class
    }

    pub fn keys(&self) -> &[MountKey] {
        &self.keys
    }

    /// Runs `fut` with this scope: every [`blocking`] call inside it uses it.
    pub async fn run<F: Future>(self, fut: F) -> F::Output {
        CURRENT.scope(self, fut).await
    }

    /// The scope of the request being served. Work outside any request gets
    /// its own key, so it is gated all the same.
    pub fn current() -> Scope {
        CURRENT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Scope::named(Class::Long, "other"))
    }
}

/// The slots of every key.
pub struct Gate {
    mounts: Mounts,
    limits: Limits,
    global: Arc<Semaphore>,
    pools: Mutex<HashMap<(MountKey, Class), Arc<Semaphore>>>,
    /// How long a read or write of an open file waits for its slots
    /// ([`file::SLOT_WAIT`]; short in tests, where the stuck-mount cases
    /// would otherwise each wait it out).
    file_wait: Duration,
}

static SYSTEM: LazyLock<Arc<Gate>> =
    LazyLock::new(|| Arc::new(Gate::new(Mounts::system(), Limits::default())));

impl Gate {
    pub fn new(mounts: Mounts, limits: Limits) -> Gate {
        Gate {
            mounts,
            limits,
            global: Arc::new(Semaphore::new(limits.global)),
            pools: Mutex::default(),
            file_wait: if cfg!(test) {
                Duration::from_millis(50)
            } else {
                file::SLOT_WAIT
            },
        }
    }

    /// How long a read or write of an open file waits for its slots.
    pub fn file_wait(&self) -> Duration {
        self.file_wait
    }

    /// The same gate with another [`Self::file_wait`] (for tests).
    #[cfg(test)]
    pub(crate) fn with_file_wait(mut self, wait: Duration) -> Gate {
        self.file_wait = wait;
        self
    }

    /// The gate of this process.
    pub fn system() -> &'static Gate {
        &SYSTEM
    }

    /// The gate of this process, for what keeps its own handle.
    pub fn system_shared() -> Arc<Gate> {
        Arc::clone(&SYSTEM)
    }

    /// The key of a wire path (see [`Mounts::key`]).
    pub fn key(&self, wire: &str) -> MountKey {
        self.mounts.key(wire)
    }

    fn pool(&self, key: &MountKey, class: Class) -> Arc<Semaphore> {
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        if pools.len() >= MAX_KEYS && !pools.contains_key(&(key.clone(), class)) {
            // Pools nothing holds hold no state worth keeping. Every handle
            // out there (a caller about to take a slot, a slot in use, even
            // one stuck on a hung thread) is a clone of the `Arc`, and clones
            // are only made under this lock: a pool with no clone but this
            // one is idle, and one that was just handed out is never dropped
            // from under its caller (which would make a second pool, and
            // double the key's slots).
            pools.retain(|_, sem| Arc::strong_count(sem) > 1);
        }
        let size = self.limits.of(class);
        Arc::clone(
            pools
                .entry((key.clone(), class))
                .or_insert_with(|| Arc::new(Semaphore::new(size))),
        )
    }

    /// Takes a slot on each of `scope`'s keys and one of the ceiling, or
    /// fails with `Timeout` without taking any.
    fn acquire(&self, scope: &Scope) -> Result<Slots, ErrorBody> {
        let mut held = Vec::with_capacity(scope.keys.len() + 1);
        for key in scope.keys.iter() {
            let Ok(permit) = self.pool(key, scope.class).try_acquire_owned() else {
                self.mounts.note_refusal();
                return Err(ErrorBody::new(
                    ErrorCode::Timeout,
                    format!(
                        "too many operations are stuck on {} (an unresponsive network drive?); try again later",
                        key.describe()
                    ),
                ));
            };
            held.push(permit);
        }
        let Ok(ceiling) = Arc::clone(&self.global).try_acquire_owned() else {
            self.mounts.note_refusal();
            return Err(ErrorBody::new(
                ErrorCode::Timeout,
                "too many file operations are stuck on this machine (an unresponsive network drive?); try again later",
            ));
        };
        held.push(ceiling);
        Ok(Slots(held))
    }

    /// [`Self::acquire`], but waiting up to `wait` for each slot instead of
    /// failing at once. For the reads and writes of a file that is already
    /// open ([`file::GatedFile`]): on a busy but healthy mount they queue for
    /// a moment rather than cut a download or an upload short. Waiting holds
    /// no thread, so a hung mount still can't pile any up; past `wait` the
    /// slots count as stuck and the call fails like [`Self::acquire`].
    ///
    /// No deadlock with other waiters: a waiter's scope has one key, taken
    /// before the ceiling, so whoever holds the ceiling is a running call that
    /// gives it back when its thread returns.
    async fn acquire_waiting(&self, scope: &Scope, wait: Duration) -> Result<Slots, ErrorBody> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut held = Vec::with_capacity(scope.keys.len() + 1);
        for key in scope.keys.iter() {
            let pool = self.pool(key, scope.class);
            match tokio::time::timeout_at(deadline, pool.acquire_owned()).await {
                Ok(Ok(permit)) => held.push(permit),
                _ => {
                    self.mounts.note_refusal();
                    return Err(ErrorBody::new(
                        ErrorCode::Timeout,
                        format!(
                            "too many operations are stuck on {} (an unresponsive network drive?); try again later",
                            key.describe()
                        ),
                    ));
                }
            }
        }
        let global = Arc::clone(&self.global);
        match tokio::time::timeout_at(deadline, global.acquire_owned()).await {
            Ok(Ok(ceiling)) => held.push(ceiling),
            _ => {
                self.mounts.note_refusal();
                return Err(ErrorBody::new(
                    ErrorCode::Timeout,
                    "too many file operations are stuck on this machine (an unresponsive network drive?); try again later",
                ));
            }
        }
        Ok(Slots(held))
    }

    /// [`Self::spawn`], waiting up to `wait` for the slots (see
    /// [`Self::acquire_waiting`]).
    pub async fn spawn_waiting<T: Send + 'static>(
        &self,
        scope: &Scope,
        wait: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<JoinHandle<T>, ErrorBody> {
        let slots = match self.acquire_waiting(scope, wait).await {
            Ok(slots) => slots,
            Err(refused) => {
                drop_off_worker(work);
                return Err(refused);
            }
        };
        Ok(tokio::task::spawn_blocking(move || {
            let _slots = slots;
            work()
        }))
    }

    /// Runs `work` on the blocking pool if `scope` has free slots. They move
    /// into the closure, so they come back when the thread ends, not when the
    /// caller stops waiting for it.
    pub fn spawn<T: Send + 'static>(
        &self,
        scope: &Scope,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<JoinHandle<T>, ErrorBody> {
        let slots = match self.acquire(scope) {
            Ok(slots) => slots,
            Err(refused) => {
                // What `work` owns may do I/O when it is dropped (a journal
                // entry, a file about to be closed), which must not happen
                // here, on an async worker.
                drop_off_worker(work);
                return Err(refused);
            }
        };
        Ok(tokio::task::spawn_blocking(move || {
            let _slots = slots;
            work()
        }))
    }

    /// [`Self::spawn`] and wait for the answer. `what` names the task in the
    /// error when it panics.
    pub async fn run<T: Send + 'static>(
        &self,
        scope: &Scope,
        what: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ErrorBody> {
        self.spawn(scope, work)?.await.map_err(|e| {
            ErrorBody::new(ErrorCode::Internal, format!("the {what} task failed: {e}"))
        })
    }

    /// How many slots of `key`'s pool are free (for tests).
    #[cfg(test)]
    pub(crate) fn free(&self, key: &MountKey, class: Class) -> usize {
        self.pool(key, class).available_permits()
    }

    /// How many slots of the ceiling are free (for tests).
    #[cfg(test)]
    pub(crate) fn free_global(&self) -> usize {
        self.global.available_permits()
    }
}

/// Drops `value` on the blocking pool (inline when there is no runtime to
/// hand it to). Dropping is quick, so this is not gated, but it keeps whatever
/// a drop does to the disk off the async workers.
pub(crate) fn drop_off_worker<T: Send + 'static>(value: T) {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => {
            runtime.spawn_blocking(move || drop(value));
        }
        Err(_) => drop(value),
    }
}

/// The slots one blocking call holds; dropped when its thread returns.
struct Slots(#[allow(dead_code)] Vec<OwnedSemaphorePermit>);

/// Runs `work` on the blocking pool, gated by the scope of the request being
/// served (see [`Scope::current`]).
pub async fn blocking<T: Send + 'static>(
    what: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ErrorBody> {
    Gate::system().run(&Scope::current(), what, work).await
}

pub mod file;
#[cfg(test)]
pub(crate) mod hang;
#[cfg(test)]
mod tests;
