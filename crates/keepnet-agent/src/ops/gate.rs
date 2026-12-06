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
//!   per key. A handful of big transfers on a mount must not make browsing it
//!   fail, and a stuck listing must not block a transfer that is already
//!   running; each pool is only filled by its own kind of work.
//! * A ceiling over all keys keeps the agent well under the blocking pool's
//!   size even when many mounts hang at once.
//!
//! The key is found without touching the disk (a `stat` to find the device
//! could itself hang): a lexical longest-prefix match over the mount points
//! the OS lists. On Linux that is `/proc/self/mounts`, on macOS the kernel's
//! mount table (`getfsstat` without waiting), refreshed every few seconds. On
//! Windows the key is the drive (`/C:`) or the share (`/UNC/server/share`).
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
/// Slots over every mount together (the blocking pool holds 512 threads).
pub const GLOBAL_SLOTS: usize = 256;
/// How long the list of mount points is trusted.
const MOUNTS_TTL: Duration = Duration::from_secs(15);
/// Past this many keys, keys with nothing running are forgotten.
const MAX_KEYS: usize = 256;

/// Which pool of a key's slots work uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// Metadata and small steps that normally finish in milliseconds.
    Quick,
    /// Work that legitimately holds a thread for a long time.
    Long,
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
}

/// Where the mount points come from.
type MountSource = dyn Fn() -> Vec<String> + Send + Sync;

/// The mount points of this machine as wire paths, cheap to ask.
pub struct Mounts {
    flavor: Flavor,
    source: Box<MountSource>,
    ttl: Duration,
    cached: Mutex<Cached>,
}

struct Cached {
    at: Option<Instant>,
    set: Arc<HashSet<String>>,
}

impl Mounts {
    pub fn new(
        flavor: Flavor,
        ttl: Duration,
        source: impl Fn() -> Vec<String> + Send + Sync + 'static,
    ) -> Mounts {
        Mounts {
            flavor,
            source: Box::new(source),
            ttl,
            cached: Mutex::new(Cached {
                at: None,
                set: Arc::default(),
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

    fn set(&self) -> Arc<HashSet<String>> {
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if cached.at.is_none_or(|at| at.elapsed() >= self.ttl) {
            cached.set = Arc::new((self.source)().into_iter().collect());
            cached.at = Some(Instant::now());
        }
        Arc::clone(&cached.set)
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
    pub global: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            quick: QUICK_SLOTS,
            long: LONG_SLOTS,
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
        }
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
            // Keys with nothing running hold no state worth keeping.
            let (quick, long) = (self.limits.quick, self.limits.long);
            pools.retain(|(_, c), sem| {
                sem.available_permits() < if *c == Class::Quick { quick } else { long }
            });
        }
        let size = match class {
            Class::Quick => self.limits.quick,
            Class::Long => self.limits.long,
        };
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
            let permit = self.pool(key, scope.class).try_acquire_owned().map_err(|_| {
                ErrorBody::new(
                    ErrorCode::Timeout,
                    format!(
                        "too many operations are stuck on {} (an unresponsive network drive?); try again later",
                        key.as_str()
                    ),
                )
            })?;
            held.push(permit);
        }
        let ceiling = Arc::clone(&self.global).try_acquire_owned().map_err(|_| {
            ErrorBody::new(
                ErrorCode::Timeout,
                "too many file operations are stuck on this machine (an unresponsive network drive?); try again later",
            )
        })?;
        held.push(ceiling);
        Ok(Slots(held))
    }

    /// Runs `work` on the blocking pool if `scope` has free slots. They move
    /// into the closure, so they come back when the thread ends, not when the
    /// caller stops waiting for it.
    pub fn spawn<T: Send + 'static>(
        &self,
        scope: &Scope,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<JoinHandle<T>, ErrorBody> {
        let slots = self.acquire(scope)?;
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

#[cfg(test)]
pub(crate) mod hang;
#[cfg(test)]
mod tests;
