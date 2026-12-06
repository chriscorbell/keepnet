//! The indexer (capability `index`): walks the machine's filesystem at low
//! priority, watches it for changes, and streams the result to the hub as
//! numbered change batches.
//!
//! One [`Indexer`] lives for the whole agent process and outlives hub
//! connections. It stays idle until the hub's first `Start` request. Each
//! connection gets an [`IndexSession`] that answers the hub's index requests
//! and forwards batches and status events while the connection is up.
//!
//! Layout:
//! * [`scope`]: roots, mount classification, exclusions (pure, unit-tested)
//! * [`walk`]: the streaming walker (full walks, rescans, folder stamps)
//! * [`watch`]: notify-based change watching and event processing
//! * [`journal`]: sequence numbers, retained batches, the ack window and the
//!   sync-mode decision
//! * `state`: `index-state.json`
//! * [`priority`]: lowers the walker thread's CPU and I/O priority
//!
//! Threads: an actor task (tokio) owns the policy (modes, schedules,
//! debouncing); one std thread at low priority runs walk jobs one after the
//! other; a short-lived low-priority thread serves each `DirStamps` request.

pub mod journal;
pub mod priority;
pub mod scope;
pub mod state;
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub mod test_hooks;
pub mod walk;
pub mod watch;

use crate::config::IndexConfig;
use crate::dispatch::{Out, frame};
use crate::paths::{self, Flavor};
use journal::{Journal, ModeInputs, decide_mode};
use keepnet_proto::ErrorBody;
use keepnet_proto::agent::index::{
    AgentIndexStatus, DirStamp, IndexChange, IndexCursor, IndexPhase, IndexResponse, IndexSettings,
    IndexSyncMode, WalkProgress,
};
use keepnet_proto::agent::{AgentEvent, AgentMessage};
use keepnet_proto::path;
use scope::{Scope, ScopeSpec, is_within};
use state::{BuiltWith, IndexState};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch as tokio_watch};
use tokio_util::sync::CancellationToken;
use walk::{Packer, Progress, Sink, Throttle, Walk};
use watch::WatchHub;

/// How long watcher events are collected before they are turned into changes.
const DEBOUNCE: Duration = Duration::from_secs(1);
/// After a `Start` that answered `reconcile`, how long the status says
/// "reconciling" while waiting for the hub's `DirStamps` request.
const RECONCILE_GRACE: Duration = Duration::from_secs(60);
/// Status events go out at most this often while only counters change.
const STATUS_MIN_INTERVAL: Duration = Duration::from_secs(5);
/// How often the mount table is read again (new network, overlay and
/// temporary mounts under an indexed tree must be left out).
const SCOPE_REFRESH: Duration = Duration::from_secs(5 * 60);

/// Where the mount table comes from (tests supply their own).
type DiscoverMounts = fn() -> Vec<scope::Mount>;
/// The hub's `Rescan` is answered only while fewer folders than this wait in
/// the walker's queue, so a long reconcile can't pile up work without bound.
const RESCAN_BACKLOG: usize = 4000;
/// ...but never for longer than this (the hub's request timeout is 30 s).
const RESCAN_ACK_WAIT: Duration = Duration::from_secs(20);
/// Most folders relisted one by one after watcher events that arrive while a
/// walk is busy; beyond it their common ancestors are rescanned instead.
const MAX_RELIST_FOLDERS: usize = 1000;

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn new_epoch() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the status report needs besides live counters.
struct Info {
    scope: Arc<Scope>,
    last_full_scan_ms: Option<i64>,
    next_partial_ms: Option<i64>,
}

struct Shared {
    cfg: IndexConfig,
    journal: Mutex<Journal>,
    /// Wakes a walk that waits for the hub to acknowledge batches.
    window: Condvar,
    /// Bumped to cancel running and queued walk jobs.
    job_gen: AtomicU64,
    /// Bumped whenever something the forwarder should look at changed.
    tick: tokio_watch::Sender<u64>,
    info: Mutex<Info>,
    progress: Progress,
    watch: Arc<WatchHub>,
    discover: DiscoverMounts,
    started: AtomicBool,
    full_active: AtomicBool,
    hub_jobs: AtomicUsize,
    /// Folders waiting in (or being read by) the hub's `Rescan` jobs.
    queued_dirs: AtomicUsize,
    stamps_active: AtomicUsize,
    reconciling: AtomicBool,
    force_status: AtomicBool,
}

impl Shared {
    fn touch(&self) {
        self.tick.send_modify(|v| *v = v.wrapping_add(1));
    }

    fn status(&self) -> AgentIndexStatus {
        let (scope, last_full, next_partial) = {
            let i = lock(&self.info);
            (i.scope.clone(), i.last_full_scan_ms, i.next_partial_ms)
        };
        let phase = if !self.cfg.enabled {
            IndexPhase::Disabled
        } else if !self.started.load(Ordering::Relaxed) {
            IndexPhase::Starting
        } else if self.full_active.load(Ordering::Relaxed) {
            IndexPhase::Walking
        } else if self.reconciling.load(Ordering::Relaxed)
            || self.stamps_active.load(Ordering::Relaxed) > 0
            || self.hub_jobs.load(Ordering::Relaxed) > 0
        {
            IndexPhase::Reconciling
        } else {
            IndexPhase::Watching
        };
        let walk =
            matches!(phase, IndexPhase::Walking | IndexPhase::Reconciling).then(|| WalkProgress {
                dirs: self.progress.dirs.load(Ordering::Relaxed),
                entries: self.progress.entries.load(Ordering::Relaxed),
                started_ms: self.progress.started_ms.load(Ordering::Relaxed),
            });
        let (watched, unwatched) = self.watch.counts();
        let mut errors = self.watch.messages();
        let unreadable = self.progress.unreadable.load(Ordering::Relaxed);
        if unreadable > 0 {
            errors.push(format!(
                "{unreadable} folders couldn't be read (permission denied or I/O errors)"
            ));
        }
        let has_partial_targets = self.watch.unwatched_targets().is_none_or(|v| !v.is_empty())
            || !scope.enabled_network.is_empty();
        let next_full = last_full.map(|t| t + hours_ms(self.cfg.full_scan_hours));
        let next_rescan_ms = [
            if has_partial_targets {
                next_partial
            } else {
                None
            },
            next_full,
        ]
        .into_iter()
        .flatten()
        .min();
        AgentIndexStatus {
            phase,
            roots: scope.roots.clone(),
            excluded: scope.excluded_mounts(),
            network_mounts: scope.network.clone(),
            watched_dirs: watched,
            unwatched_dirs: unwatched,
            last_full_scan_ms: last_full,
            next_rescan_ms: if phase == IndexPhase::Disabled {
                None
            } else {
                next_rescan_ms
            },
            walk,
            errors,
        }
    }

    /// Cancels running and queued walk jobs; optionally forgets the journal.
    /// Returns the generation new jobs must carry.
    fn bump_gen(&self, reset_journal: bool) -> u64 {
        let mut j = lock(&self.journal);
        let generation = self.job_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if reset_journal && j.last_seq() > 0 {
            j.reset(new_epoch());
        } else {
            j.close_listing();
        }
        drop(j);
        self.window.notify_all();
        generation
    }

    fn ack(&self, seq: u64) {
        lock(&self.journal).ack(seq);
        self.window.notify_all();
        self.touch();
    }
}

/// Bookkeeping for the one rescan that stands for lost watcher events: while
/// it is queued or running, further losses wait and become one more rescan
/// after it, instead of one whole-root rescan per burst.
#[derive(Default)]
struct Bulk {
    active: bool,
    again: BTreeSet<String>,
}

impl Bulk {
    /// `dirs` need rescanning. Returns what to queue right now (`None` when
    /// a rescan is already on its way: they wait for it).
    fn offer(&mut self, dirs: BTreeSet<String>, roots: &[String]) -> Option<BTreeSet<String>> {
        if dirs.is_empty() {
            return None;
        }
        if self.active {
            self.again.extend(dirs);
            if self.again.len() > MAX_RELIST_FOLDERS {
                self.again = roots.iter().cloned().collect();
            }
            return None;
        }
        self.active = true;
        Some(dirs)
    }

    /// The rescan finished: what was lost meanwhile.
    fn done(&mut self) -> BTreeSet<String> {
        self.active = false;
        std::mem::take(&mut self.again)
    }
}

/// What a scheduled rescan covers: the unwatched subtrees (`None`: everything,
/// because watching isn't working at all) and the opted-in network mounts.
fn scheduled_targets(
    roots: &[String],
    enabled_network: &[String],
    unwatched: Option<Vec<String>>,
) -> Vec<String> {
    let mut targets: BTreeSet<String> = enabled_network.iter().cloned().collect();
    match unwatched {
        None => targets.extend(roots.iter().cloned()),
        Some(v) => targets.extend(v),
    }
    targets.into_iter().collect()
}

fn hours_ms(h: u64) -> i64 {
    i64::try_from(h.saturating_mul(3_600_000)).unwrap_or(i64::MAX)
}

/// Hands a walk's batches to the journal, waiting while the window is full.
struct JournalSink {
    shared: Arc<Shared>,
    generation: u64,
}

impl Sink for JournalSink {
    fn submit(&mut self, mut changes: Vec<IndexChange>) -> bool {
        let mut j = lock(&self.shared.journal);
        loop {
            if self.shared.job_gen.load(Ordering::SeqCst) != self.generation {
                return false;
            }
            match j.push_walk(changes) {
                Ok(_) => {
                    drop(j);
                    self.shared.touch();
                    return true;
                }
                Err(back) => {
                    changes = back;
                    #[cfg(feature = "test-hooks")]
                    test_hooks::walk_waits_for_acks(j.epoch(), j.last_seq());
                    // Backpressure: the hub hasn't acknowledged enough yet.
                    j = self
                        .shared
                        .window
                        .wait_timeout(j, Duration::from_millis(200))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
        }
    }
}

enum JobKind {
    /// A walk of the whole scope. `dropped` are roots of the previous index
    /// that are no longer roots: their rows are removed first.
    Full {
        dropped: Vec<String>,
    },
    Rescan {
        dirs: Vec<String>,
        recursive: bool,
    },
    Clear {
        dirs: Vec<String>,
    },
    /// No work; its completion records what the index was built with.
    Mark,
}

struct Job {
    kind: JobKind,
    generation: u64,
    scope: Arc<Scope>,
    sweep: u64,
    /// Requested by the hub (counts toward the "reconciling" phase).
    hub: bool,
    /// A rescan that stands for lost watcher events (at most one at a time).
    bulk: bool,
    /// Folders this job holds in the hub-rescan backlog.
    queued_dirs: usize,
    built: BuiltWith,
}

fn worker_main(
    shared: Arc<Shared>,
    jobs: std_mpsc::Receiver<Job>,
    cmd: mpsc::UnboundedSender<Cmd>,
) {
    priority::lower_current_thread();
    while let Ok(job) = jobs.recv() {
        let completed =
            job.generation == shared.job_gen.load(Ordering::SeqCst) && run_job(&shared, &job);
        lock(&shared.journal).close_listing();
        shared
            .queued_dirs
            .fetch_sub(job.queued_dirs, Ordering::SeqCst);
        let _ = cmd.send(Cmd::JobDone {
            generation: job.generation,
            hub: job.hub,
            bulk: job.bulk,
            completed,
            full: matches!(job.kind, JobKind::Full { .. }),
            mark: matches!(job.kind, JobKind::Mark),
            sweep: job.sweep,
            built: job.built,
        });
    }
}

fn run_job(shared: &Arc<Shared>, job: &Job) -> bool {
    let generation = job.generation;
    let is_cancelled = {
        let shared = shared.clone();
        move || shared.job_gen.load(Ordering::SeqCst) != generation
    };
    let touch = {
        let shared = shared.clone();
        move || shared.touch()
    };
    let mut walk = Walk {
        scope: &job.scope,
        watch: Some(&shared.watch),
        sweep: job.sweep,
        cancelled: &is_cancelled,
        progress: &shared.progress,
        touch: &touch,
        throttle: Throttle::gentle(),
    };
    let mut out = Packer::new(JournalSink {
        shared: shared.clone(),
        generation,
    });
    let result = match &job.kind {
        JobKind::Full { dropped } => dropped
            .iter()
            .try_for_each(|r| {
                // `/` can't be removed: everything below it goes.
                out.emit(if r == "/" {
                    IndexChange::Clear { dir: r.clone() }
                } else {
                    IndexChange::Remove { path: r.clone() }
                })
            })
            .and_then(|()| walk.full(&mut out)),
        JobKind::Rescan { dirs, recursive } => walk.rescan(dirs, *recursive, &mut out),
        JobKind::Clear { dirs } => dirs
            .iter()
            .try_for_each(|d| out.emit(IndexChange::Clear { dir: d.clone() }))
            .and_then(|()| out.flush()),
        JobKind::Mark => Ok(()),
    };
    result.is_ok()
}

enum Cmd {
    Start {
        settings: IndexSettings,
        cursor: Option<IndexCursor>,
        reply: oneshot::Sender<(String, IndexSyncMode)>,
    },
    Settings {
        settings: IndexSettings,
        reply: oneshot::Sender<()>,
    },
    FullRescan {
        reply: oneshot::Sender<()>,
    },
    /// Full Disk Access was granted or taken away (macOS): the scope's
    /// protected locations changed.
    Rescope,
    Rescan {
        dirs: Vec<String>,
        recursive: bool,
        reply: oneshot::Sender<()>,
    },
    /// The agent changed these folders itself (a write operation): list
    /// `flat` folders again and `deep` ones with everything below them.
    Written {
        flat: Vec<String>,
        deep: Vec<String>,
    },
    JobDone {
        generation: u64,
        hub: bool,
        bulk: bool,
        completed: bool,
        full: bool,
        mark: bool,
        sweep: u64,
        built: BuiltWith,
    },
    StampsDone,
}

/// The process-wide indexer. Cheap to clone.
#[derive(Clone)]
pub struct Indexer {
    shared: Arc<Shared>,
    cmd: mpsc::UnboundedSender<Cmd>,
}

impl Indexer {
    /// Creates the indexer and starts its actor. Idle until the hub's first
    /// `Start`. `shutdown` stops the actor. Must run inside a tokio runtime.
    pub fn spawn(config_path: &Path, cfg: IndexConfig, shutdown: CancellationToken) -> Indexer {
        Self::spawn_with(
            config_path,
            cfg,
            shutdown,
            scope::discover_mounts,
            SCOPE_REFRESH,
            DEBOUNCE,
        )
    }

    fn spawn_with(
        config_path: &Path,
        cfg: IndexConfig,
        shutdown: CancellationToken,
        discover: DiscoverMounts,
        scope_refresh: Duration,
        debounce_delay: Duration,
    ) -> Indexer {
        let state_path = state::state_path(config_path);
        let state = IndexState::load(&state_path);
        let settings = state
            .settings
            .clone()
            .unwrap_or_else(Scope::default_settings);
        let flavor = Flavor::CURRENT;
        let scope = Arc::new(Scope::build(ScopeSpec {
            flavor,
            configured_roots: &cfg.wire_roots().unwrap_or_default(),
            mounts: Vec::new(),
            settings: &settings,
            home: home_wire(),
        }));
        let (tick, _) = tokio_watch::channel(0u64);
        let watch = WatchHub::new(cfg.max_watches);
        watch.set_scope(scope.clone());
        let shared = Arc::new(Shared {
            watch,
            discover,
            cfg,
            journal: Mutex::new(Journal::new(new_epoch())),
            window: Condvar::new(),
            job_gen: AtomicU64::new(0),
            tick,
            info: Mutex::new(Info {
                scope: scope.clone(),
                last_full_scan_ms: state.last_full_scan_ms,
                next_partial_ms: None,
            }),
            progress: Progress::default(),
            started: AtomicBool::new(false),
            full_active: AtomicBool::new(false),
            hub_jobs: AtomicUsize::new(0),
            queued_dirs: AtomicUsize::new(0),
            stamps_active: AtomicUsize::new(0),
            reconciling: AtomicBool::new(false),
            force_status: AtomicBool::new(false),
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let actor = Actor {
            shared: shared.clone(),
            cmd_tx: cmd_tx.clone(),
            state,
            state_path,
            settings,
            scope,
            handled: None,
            worker: None,
            full_gen: None,
            full_built: BuiltWith::default(),
            jobs_active: 0,
            bulk: Bulk::default(),
            scope_refresh,
            debounce_delay,
            next_partial: None,
            next_scope_check: None,
            debounce: None,
            reconcile_until: None,
        };
        tokio::spawn(actor.run(cmd_rx, shutdown));
        Indexer {
            shared,
            cmd: cmd_tx,
        }
    }

    /// Tells the indexer that Full Disk Access was granted or taken away, so
    /// it builds its scope again now instead of at the next scheduled check.
    /// Never blocks. Does nothing until the hub has started the index.
    pub fn protection_changed(&self) {
        let _ = self.cmd.send(Cmd::Rescope);
    }

    /// Registers a new hub connection.
    pub fn attach(&self) -> IndexSession {
        let generation = lock(&self.shared.journal).attach();
        self.shared.touch();
        IndexSession {
            indexer: self.clone(),
            generation,
        }
    }

    /// A snapshot of the status report (tests and diagnostics).
    #[doc(hidden)]
    pub fn status(&self) -> AgentIndexStatus {
        self.shared.status()
    }
}

fn home_wire() -> Option<String> {
    let home = dirs::home_dir()?;
    paths::native_to_wire(Flavor::CURRENT, home.to_str()?)
}

/// Tells whether a folder-stamp walk ran to its end.
pub struct StampsDone {
    complete: Arc<AtomicBool>,
    ticket: u64,
}

/// One hub connection's view of the indexer.
pub struct IndexSession {
    indexer: Indexer,
    generation: u64,
}

impl Drop for IndexSession {
    fn drop(&mut self) {
        lock(&self.indexer.shared.journal).detach(self.generation);
        self.indexer.shared.touch();
    }
}

fn gone() -> ErrorBody {
    ErrorBody::new(
        keepnet_proto::ErrorCode::Internal,
        "the indexer is shutting down",
    )
}

impl IndexSession {
    fn shared(&self) -> &Arc<Shared> {
        &self.indexer.shared
    }

    /// The hub's `Start`: decides the sync mode. Batches don't flow until
    /// [`Self::open_stream`] (called after the answer is queued).
    pub async fn start(
        &self,
        settings: IndexSettings,
        cursor: Option<IndexCursor>,
    ) -> Result<IndexResponse, ErrorBody> {
        let (reply, rx) = oneshot::channel();
        self.indexer
            .cmd
            .send(Cmd::Start {
                settings,
                cursor,
                reply,
            })
            .map_err(|_| gone())?;
        let (epoch, mode) = rx.await.map_err(|_| gone())?;
        Ok(IndexResponse::Started { epoch, mode })
    }

    /// Starts handing batches (and the status) to the connection.
    pub fn open_stream(&self) {
        let shared = self.shared();
        shared.force_status.store(true, Ordering::SeqCst);
        lock(&shared.journal).open_stream(self.generation);
        shared.touch();
    }

    pub async fn settings(&self, settings: IndexSettings) -> Result<(), ErrorBody> {
        let (reply, rx) = oneshot::channel();
        self.indexer
            .cmd
            .send(Cmd::Settings { settings, reply })
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())
    }

    pub async fn full_rescan(&self) -> Result<(), ErrorBody> {
        let (reply, rx) = oneshot::channel();
        self.indexer
            .cmd
            .send(Cmd::FullRescan { reply })
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())
    }

    pub async fn rescan(&self, dirs: Vec<String>, recursive: bool) -> Result<(), ErrorBody> {
        let (reply, rx) = oneshot::channel();
        self.indexer
            .cmd
            .send(Cmd::Rescan {
                dirs,
                recursive,
                reply,
            })
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())
    }

    /// A write operation changed `paths` (wire paths of created, changed,
    /// removed, renamed or restored entries): the index reflects them within
    /// about a second, without waiting for the watcher's debounce or a
    /// rescan. The folder holding each path is listed again; a path that is a
    /// folder now is walked too. Does nothing when indexing is disabled or
    /// hasn't started, and paths outside the index scope are skipped by the
    /// walker. Never blocks: the folders are looked at on the blocking pool.
    pub fn note_written(&self, paths: Vec<String>) {
        if paths.is_empty() || !self.shared().cfg.enabled {
            return;
        }
        let cmd = self.indexer.cmd.clone();
        // Looks at the disk (is the path a folder now?), so keep it off the
        // async threads: a dead mount could block there.
        drop(tokio::task::spawn_blocking(move || {
            let mut flat = BTreeSet::new();
            let mut deep = BTreeSet::new();
            for p in paths {
                if let Some(parent) = path::parent(&p) {
                    flat.insert(parent.to_string());
                }
                let is_folder = paths::resolve_current(&p).is_ok_and(|t| match t {
                    paths::Target::Path { native, .. } => {
                        std::fs::symlink_metadata(native).is_ok_and(|m| m.is_dir())
                    }
                    paths::Target::VirtualRoot => false,
                });
                if is_folder {
                    deep.insert(p);
                }
            }
            let _ = cmd.send(Cmd::Written {
                flat: flat.into_iter().collect(),
                deep: deep.into_iter().collect(),
            });
        }));
    }

    /// The hub acknowledged every batch up to `seq`.
    pub fn ack(&self, seq: u64) {
        self.shared().ack(seq);
    }

    /// Starts a folder-stamp walk on its own low-priority thread and returns
    /// the chunks as they are produced. Dropping the receiver stops the walk.
    /// The channel is empty and closed when indexing is disabled. Once the
    /// last chunk reached the hub, [`Self::stamps_delivered`] settles the
    /// reconcile.
    pub fn dir_stamps(&self) -> (mpsc::Receiver<Vec<DirStamp>>, StampsDone) {
        let (tx, rx) = mpsc::channel(2);
        let shared = self.shared().clone();
        let done = StampsDone {
            complete: Arc::new(AtomicBool::new(false)),
            ticket: lock(&shared.journal).reconcile_ticket(),
        };
        if !shared.cfg.enabled {
            return (rx, done);
        }
        let scope = lock(&shared.info).scope.clone();
        // A running full walk keeps its own progress counters.
        let own_progress = shared.full_active.load(Ordering::SeqCst);
        shared.stamps_active.fetch_add(1, Ordering::SeqCst);
        if !own_progress {
            shared.progress.reset();
        }
        shared.touch();
        let cmd = self.indexer.cmd.clone();
        let thread_shared = shared.clone();
        let complete = done.complete.clone();
        let spawned = std::thread::Builder::new()
            .name("keepnet-index-stamps".into())
            .spawn(move || {
                priority::lower_current_thread();
                let shared = thread_shared;
                let private = Progress::default();
                let progress = if own_progress {
                    &private
                } else {
                    &shared.progress
                };
                let is_cancelled = || tx.is_closed();
                let touch = || shared.touch();
                let mut walk = Walk {
                    scope: &scope,
                    watch: Some(&shared.watch),
                    sweep: shared.watch.current_sweep(),
                    cancelled: &is_cancelled,
                    progress,
                    touch: &touch,
                    throttle: Throttle::gentle(),
                };
                let finished = walk.stamps(&mut |chunk| tx.blocking_send(chunk).is_ok());
                complete.store(finished.is_ok(), Ordering::SeqCst);
                shared.stamps_active.fetch_sub(1, Ordering::SeqCst);
                let _ = cmd.send(Cmd::StampsDone);
                shared.touch();
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start the folder stamp walk: {e}");
            shared.stamps_active.fetch_sub(1, Ordering::SeqCst);
        }
        (rx, done)
    }

    /// Every chunk of a `DirStamps` answer reached the hub: the reconcile the
    /// last `Start` asked for is under way, so the next `Start` needn't ask
    /// for it again. (An answer cut short leaves it pending. The rescans
    /// that follow are the hub's to finish: it keeps its own flag until the
    /// last one was accepted.)
    pub fn stamps_delivered(&self, done: &StampsDone) {
        if done.complete.load(Ordering::SeqCst) {
            let mut j = lock(&self.shared().journal);
            if j.is_current(self.generation) {
                j.settle_reconcile(done.ticket);
                #[cfg(feature = "test-hooks")]
                test_hooks::reconcile_settled(j.epoch());
            }
        }
    }

    /// Forwards batches and status events to the connection until it is
    /// replaced or `out` closes.
    pub async fn forward(&self, out: Out) {
        let shared = self.shared().clone();
        let mut ticks = shared.tick.subscribe();
        let mut last: Option<(AgentIndexStatus, Instant)> = None;
        loop {
            // Batches, in order, within the window.
            loop {
                let next = lock(&shared.journal).next_to_send(self.generation);
                let Some(batch) = next else { break };
                let msg = AgentMessage::Event(AgentEvent::IndexBatch(batch));
                if out.send(frame(&msg)).await.is_err() {
                    return;
                }
            }
            let (current, streaming) = {
                let j = lock(&shared.journal);
                (j.is_current(self.generation), j.streaming())
            };
            if !current {
                return;
            }
            let mut wait = None;
            if streaming {
                let status = shared.status();
                let force = shared.force_status.swap(false, Ordering::SeqCst);
                let send_now = match &last {
                    None => true,
                    Some(_) if force => true,
                    Some((prev, _)) if prev.phase != status.phase => true,
                    Some((prev, at)) if *prev != status => {
                        let since = at.elapsed();
                        if since >= STATUS_MIN_INTERVAL {
                            true
                        } else {
                            wait = Some(STATUS_MIN_INTERVAL - since);
                            false
                        }
                    }
                    Some(_) => false,
                };
                if send_now {
                    let msg = AgentMessage::Event(AgentEvent::IndexStatus {
                        status: status.clone(),
                    });
                    if out.send(frame(&msg)).await.is_err() {
                        return;
                    }
                    last = Some((status, Instant::now()));
                }
            }
            tokio::select! {
                r = ticks.changed() => if r.is_err() { return },
                () = async {
                    match wait {
                        Some(d) => tokio::time::sleep(d).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
    }
}

struct Actor {
    shared: Arc<Shared>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    state: IndexState,
    state_path: PathBuf,
    /// The settings in effect (the hub's, or the cached/default ones).
    settings: IndexSettings,
    scope: Arc<Scope>,
    /// The scope the index's mount clears and relistings were last brought
    /// in line with (`None` before the first `Start`: what the index
    /// reflects from an earlier process is unknown, and a full walk or a
    /// reconcile catches up).
    handled: Option<Arc<Scope>>,
    worker: Option<std_mpsc::Sender<Job>>,
    /// Generation of the full walk that is queued or running.
    full_gen: Option<u64>,
    full_built: BuiltWith,
    /// Jobs handed to the walker whose `JobDone` hasn't arrived yet.
    jobs_active: usize,
    bulk: Bulk,
    /// How often the mount table is read again.
    scope_refresh: Duration,
    /// How long watcher events are collected before they are processed.
    debounce_delay: Duration,
    next_partial: Option<Instant>,
    next_scope_check: Option<Instant>,
    debounce: Option<Instant>,
    reconcile_until: Option<Instant>,
}

impl Actor {
    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>, shutdown: CancellationToken) {
        loop {
            let deadline = self.next_deadline();
            let wake = self.shared.watch.clone();
            tokio::select! {
                () = shutdown.cancelled() => break,
                cmd = cmds.recv() => match cmd {
                    Some(c) => self.handle(c).await,
                    None => break,
                },
                () = wake.changed() => {
                    if self.debounce.is_none() && self.active() {
                        self.debounce = Some(Instant::now() + self.debounce_delay);
                    }
                }
                () = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d.into()).await,
                        None => std::future::pending().await,
                    }
                } => self.on_timer().await,
            }
        }
        // Cancel whatever still runs; the threads end when their queues close.
        self.shared.bump_gen(false);
    }

    fn active(&self) -> bool {
        self.shared.cfg.enabled && self.shared.started.load(Ordering::SeqCst)
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut next = [
            self.debounce,
            self.next_partial,
            self.next_scope_check,
            self.reconcile_until,
        ]
        .into_iter()
        .flatten()
        .min();
        if self.active()
            && self.full_gen.is_none()
            && let Some(last) = self.state.last_full_scan_ms
        {
            let due_in = (last + hours_ms(self.shared.cfg.full_scan_hours) - now_ms()).max(0);
            let at = Instant::now() + Duration::from_millis(u64::try_from(due_in).unwrap_or(0));
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        next
    }

    async fn on_timer(&mut self) {
        let now = Instant::now();
        if self.reconcile_until.is_some_and(|t| t <= now) {
            self.reconcile_until = None;
            self.shared.reconciling.store(false, Ordering::SeqCst);
            self.shared.touch();
        }
        if !self.active() {
            self.debounce = None;
            self.next_partial = None;
            self.next_scope_check = None;
            return;
        }
        if self.debounce.is_some_and(|t| t <= now) {
            self.debounce = None;
            self.process_watch_events().await;
        }
        if self.next_scope_check.is_some_and(|t| t <= now) {
            self.next_scope_check = Some(Instant::now() + self.scope_refresh);
            self.refresh_scope().await;
        }
        if self.next_partial.is_some_and(|t| t <= now) {
            self.schedule_partial_rescan().await;
        }
        if self.full_gen.is_none() {
            let due = self
                .state
                .last_full_scan_ms
                .is_some_and(|t| t + hours_ms(self.shared.cfg.full_scan_hours) <= now_ms());
            if due {
                tracing::info!("daily full rescan");
                self.start_full(false).await;
            }
        }
    }

    /// Writes the state file on the blocking pool (it fsyncs).
    async fn save_state(&self) {
        let (state, path) = (self.state.clone(), self.state_path.clone());
        let saved = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "test-hooks")]
            test_hooks::before_state_save(&path, state.built_with.is_some());
            state.save(&path)
        })
        .await;
        match saved {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("{e:#}"),
            Err(e) => tracing::warn!("cannot save the index state: {e}"),
        }
    }

    fn fingerprint(&self) -> BuiltWith {
        BuiltWith::new(&self.scope.roots, &self.settings)
            .with_protected_left_out(self.scope.leaves_out_protected())
    }

    async fn rebuild_scope(&mut self) {
        let settings = self.settings.clone();
        let roots = self.shared.cfg.wire_roots().unwrap_or_default();
        let discover = self.shared.discover;
        let built = tokio::task::spawn_blocking(move || {
            Scope::build(ScopeSpec {
                flavor: Flavor::CURRENT,
                configured_roots: &roots,
                mounts: discover(),
                settings: &settings,
                home: home_wire(),
            })
        })
        .await;
        if let Ok(s) = built {
            self.scope = Arc::new(s);
            lock(&self.shared.info).scope = self.scope.clone();
            self.shared.watch.set_scope(self.scope.clone());
        }
        self.shared.watch.sync_roots(&self.scope.roots);
    }

    /// Reads the mount table again and brings the index in line with it
    /// (see [`Self::apply_scope_change`]).
    async fn refresh_scope(&mut self) {
        self.rebuild_scope().await;
        self.apply_scope_change(&BTreeSet::new()).await;
    }

    /// Brings the index in line with the scope as rebuilt since the last
    /// call (whoever rebuilt it). Mounts that appeared under an indexed tree
    /// are cleared from the index (and left out from now on); ones that went
    /// away are listed again; a changed set of roots means a new walk.
    /// Folders in `skip` were already queued by the caller.
    async fn apply_scope_change(&mut self, skip: &BTreeSet<String>) {
        let new = self.scope.clone();
        let Some(old) = self.handled.replace(new.clone()) else {
            return;
        };
        if Arc::ptr_eq(&old, &new) {
            return;
        }
        if old.roots != new.roots {
            tracing::info!("the indexed roots changed; rescanning everything");
            self.start_full_now(false).await;
            return;
        }
        let (old_x, new_x) = (old.excluded_points(), new.excluded_points());
        let appeared: Vec<String> = new_x
            .difference(&old_x)
            .filter(|m| !skip.contains(*m))
            .cloned()
            .collect();
        let gone: Vec<String> = old_x.difference(&new_x).cloned().collect();
        let net_old: BTreeSet<&String> = old.enabled_network.iter().collect();
        let joined: Vec<String> = new
            .enabled_network
            .iter()
            .filter(|m| !net_old.contains(m))
            .cloned()
            .collect();
        let generation = self.shared.job_gen.load(Ordering::SeqCst);
        let sweep = self.shared.watch.current_sweep();
        if !appeared.is_empty() {
            tracing::info!("new mounts left out of the index: {appeared:?}");
            for m in &appeared {
                self.shared.watch.forget_prefix(m);
            }
            self.enqueue(JobKind::Clear { dirs: appeared }, generation, sweep, false);
        }
        let relist: Vec<String> = gone
            .into_iter()
            .chain(joined)
            .filter(|m| !skip.contains(m))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !relist.is_empty() {
            self.enqueue(
                JobKind::Rescan {
                    dirs: relist,
                    recursive: true,
                },
                generation,
                sweep,
                false,
            );
        }
        self.shared.touch();
    }

    fn enqueue(&mut self, kind: JobKind, generation: u64, sweep: u64, hub: bool) {
        let queued_dirs = match (&kind, hub) {
            (JobKind::Rescan { dirs, .. }, true) => dirs.len(),
            _ => 0,
        };
        self.enqueue_job(kind, generation, sweep, hub, false, queued_dirs);
    }

    fn enqueue_job(
        &mut self,
        kind: JobKind,
        generation: u64,
        sweep: u64,
        hub: bool,
        bulk: bool,
        queued_dirs: usize,
    ) {
        if self.worker.is_none() {
            let (tx, rx) = std_mpsc::channel();
            let shared = self.shared.clone();
            let cmd = self.cmd_tx.clone();
            let spawned = std::thread::Builder::new()
                .name("keepnet-index-walk".into())
                .spawn(move || worker_main(shared, rx, cmd));
            match spawned {
                Ok(_) => self.worker = Some(tx),
                Err(e) => {
                    tracing::error!("cannot start the index walker: {e}");
                    if bulk {
                        self.bulk.done();
                    }
                    return;
                }
            }
        }
        let job = Job {
            kind,
            generation,
            scope: self.scope.clone(),
            sweep,
            hub,
            bulk,
            queued_dirs,
            built: self.fingerprint(),
        };
        if hub {
            self.shared.hub_jobs.fetch_add(1, Ordering::SeqCst);
        }
        self.shared
            .queued_dirs
            .fetch_add(queued_dirs, Ordering::SeqCst);
        self.jobs_active += 1;
        if let Some(w) = &self.worker {
            let _ = w.send(job);
        }
        self.shared.touch();
    }

    /// Queues a recursive rescan for lost watcher events. Only one is queued
    /// or running at a time; what is lost meanwhile is rescanned after it.
    fn enqueue_bulk(&mut self, dirs: BTreeSet<String>) {
        let Some(dirs) = self.bulk.offer(dirs, &self.scope.roots) else {
            return;
        };
        let generation = self.shared.job_gen.load(Ordering::SeqCst);
        let sweep = self.shared.watch.current_sweep();
        self.enqueue_job(
            JobKind::Rescan {
                dirs: dirs.into_iter().collect(),
                recursive: true,
            },
            generation,
            sweep,
            false,
            true,
            0,
        );
    }

    /// Queues a walk of the whole scope (after reading the mounts again),
    /// cancelling any running walk.
    async fn start_full(&mut self, reset_journal: bool) {
        self.rebuild_scope().await;
        self.start_full_now(reset_journal).await;
    }

    /// [`Self::start_full`] with the scope as it is.
    async fn start_full_now(&mut self, reset_journal: bool) {
        let generation = self.shared.bump_gen(reset_journal);
        lock(&self.shared.journal).set_needs_reconcile(false);
        // Roots the index held before that aren't roots now must be emptied.
        let current = self.scope.roots.clone();
        let dropped: Vec<String> = self
            .state
            .indexed_roots
            .iter()
            .filter(|r| !current.iter().any(|c| is_within(c, r)))
            .cloned()
            .collect();
        let mut indexed: BTreeSet<String> = self.state.indexed_roots.iter().cloned().collect();
        indexed.extend(current);
        self.state.indexed_roots = indexed.into_iter().collect();
        // Until it completes, a restart must walk again.
        self.state.built_with = None;
        self.save_state().await;
        self.bulk.again.clear();
        let sweep = self.shared.watch.begin_sweep();
        self.shared.progress.reset();
        self.shared.progress.unreadable.store(0, Ordering::Relaxed);
        self.full_gen = Some(generation);
        self.full_built = self.fingerprint();
        // The walk lists the scope as it is now.
        self.handled = Some(self.scope.clone());
        self.shared.full_active.store(true, Ordering::SeqCst);
        self.enqueue(JobKind::Full { dropped }, generation, sweep, false);
    }

    async fn schedule_partial_rescan(&mut self) {
        let interval = Duration::from_secs(self.shared.cfg.rescan_interval_mins * 60);
        self.next_partial = Some(Instant::now() + interval);
        lock(&self.shared.info).next_partial_ms = Some(now_ms() + interval.as_millis() as i64);
        self.refresh_scope().await;
        let targets = scheduled_targets(
            &self.scope.roots,
            &self.scope.enabled_network,
            self.shared.watch.unwatched_targets(),
        );
        if targets.is_empty() || self.full_gen.is_some() {
            self.shared.touch();
            return;
        }
        tracing::debug!("scheduled rescan of {} folders", targets.len());
        let generation = self.shared.job_gen.load(Ordering::SeqCst);
        self.enqueue(
            JobKind::Rescan {
                dirs: targets,
                recursive: true,
            },
            generation,
            self.shared.watch.current_sweep(),
            false,
        );
    }

    async fn process_watch_events(&mut self) {
        let watch::Taken {
            paths,
            lost,
            within,
        } = self.shared.watch.take_events();
        if paths.is_empty() && !lost && within.is_none() {
            return;
        }
        let scope = self.scope.clone();
        let watch = self.shared.watch.clone();
        let processed = tokio::task::spawn_blocking(move || {
            watch::process_events(&scope, Some(&watch), paths, lost)
        })
        .await;
        let Ok(p) = processed else { return };
        let mut bulk: BTreeSet<String> = BTreeSet::new();
        if p.rescan_roots {
            bulk.extend(self.scope.roots.iter().cloned());
        } else if let Some(dir) = &within {
            bulk.extend(watch::overflow_targets(&self.scope, dir));
        }
        if !p.changes.is_empty() {
            if self.jobs_active > 0 {
                // A walk is queued or running, and it may have read some of
                // these folders before they changed. Appending the changes
                // to the stream now would put them ahead of those older
                // listings, which would then win at the hub. List the
                // affected folders again behind the walk instead.
                let dirs = watch::folders_to_relist(&self.scope, &p.changes);
                let (dirs, recursive) = watch::bound_folders(&self.scope, dirs, MAX_RELIST_FOLDERS);
                #[cfg(feature = "test-hooks")]
                test_hooks::relisted_behind_walk(&dirs);
                let generation = self.shared.job_gen.load(Ordering::SeqCst);
                let sweep = self.shared.watch.current_sweep();
                if recursive {
                    bulk.extend(dirs);
                } else if !dirs.is_empty() {
                    self.enqueue(
                        JobKind::Rescan {
                            dirs,
                            recursive: false,
                        },
                        generation,
                        sweep,
                        false,
                    );
                }
            } else {
                #[cfg(feature = "test-hooks")]
                let paths: Vec<String> = p
                    .changes
                    .iter()
                    .map(|c| match c {
                        IndexChange::Upsert { parent, entry } => path::join(parent, &entry.name),
                        IndexChange::Remove { path } => path.clone(),
                        IndexChange::Listing { dir, .. } | IndexChange::Clear { dir } => {
                            dir.clone()
                        }
                    })
                    .collect();
                let (accepted, connected) = {
                    let mut j = lock(&self.shared.journal);
                    (j.push_watch(p.changes), j.connected())
                };
                #[cfg(feature = "test-hooks")]
                if accepted {
                    test_hooks::journaled_by_watcher(paths);
                }
                self.shared.touch();
                if !accepted {
                    tracing::warn!(
                        "too many changes waiting for the hub; a full rescan will catch up"
                    );
                    if connected && self.full_gen.is_none() {
                        self.start_full(false).await;
                        return;
                    }
                }
            }
        }
        let generation = self.shared.job_gen.load(Ordering::SeqCst);
        let sweep = self.shared.watch.current_sweep();
        if !p.rescan.is_empty() {
            self.enqueue(
                JobKind::Rescan {
                    dirs: p.rescan,
                    recursive: true,
                },
                generation,
                sweep,
                false,
            );
        }
        self.enqueue_bulk(bulk);
    }

    async fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Start {
                settings,
                cursor,
                reply,
            } => {
                let r = self.start(settings, cursor).await;
                let _ = reply.send(r);
            }
            Cmd::Settings { settings, reply } => {
                self.apply_settings(settings).await;
                let _ = reply.send(());
            }
            Cmd::FullRescan { reply } => {
                if self.active() {
                    self.start_full(false).await;
                }
                let _ = reply.send(());
            }
            Cmd::Rescope => self.rescope().await,
            Cmd::Rescan {
                dirs,
                recursive,
                reply,
            } => {
                if self.active() && !dirs.is_empty() {
                    let generation = self.shared.job_gen.load(Ordering::SeqCst);
                    let sweep = self.shared.watch.current_sweep();
                    self.enqueue(JobKind::Rescan { dirs, recursive }, generation, sweep, true);
                }
                // Answered once the backlog has room, so the hub's reconcile
                // can't queue up more than the walker will get to.
                tokio::spawn(ack_when_room(self.shared.clone(), reply));
            }
            Cmd::Written { flat, deep } => {
                if self.active() {
                    let generation = self.shared.job_gen.load(Ordering::SeqCst);
                    let sweep = self.shared.watch.current_sweep();
                    if !flat.is_empty() {
                        let kind = JobKind::Rescan {
                            dirs: flat,
                            recursive: false,
                        };
                        self.enqueue(kind, generation, sweep, false);
                    }
                    if !deep.is_empty() {
                        let kind = JobKind::Rescan {
                            dirs: deep,
                            recursive: true,
                        };
                        self.enqueue(kind, generation, sweep, false);
                    }
                }
            }
            Cmd::JobDone {
                generation,
                hub,
                bulk,
                completed,
                full,
                mark,
                sweep,
                built,
            } => {
                self.jobs_active = self.jobs_active.saturating_sub(1);
                if hub {
                    self.shared.hub_jobs.fetch_sub(1, Ordering::SeqCst);
                }
                if bulk {
                    let again = self.bulk.done();
                    if self.active() {
                        self.enqueue_bulk(again);
                    }
                }
                if full && self.full_gen == Some(generation) {
                    self.full_gen = None;
                    if completed {
                        self.shared.watch.end_sweep(sweep);
                        let now = now_ms();
                        self.state.last_full_scan_ms = Some(now);
                        self.state.indexed_roots = built.roots.clone();
                        self.state.built_with = Some(built);
                        self.save_state().await;
                        lock(&self.shared.info).last_full_scan_ms = Some(now);
                    }
                    // The status says the walk is over only once the state
                    // file remembers it: whoever stops the agent on seeing
                    // that, and starts it again, finds the walk remembered.
                    self.shared.full_active.store(false, Ordering::SeqCst);
                } else if mark && completed {
                    self.state.built_with = Some(built);
                    self.save_state().await;
                }
                self.shared.touch();
            }
            Cmd::StampsDone => {
                self.reconcile_until = None;
                self.shared.reconciling.store(false, Ordering::SeqCst);
                self.shared.touch();
            }
        }
    }

    async fn remember_settings(&mut self, settings: IndexSettings) {
        if self.state.settings.as_ref() != Some(&settings) {
            self.state.settings = Some(settings.clone());
            self.save_state().await;
        }
        self.settings = settings;
    }

    /// The hub's `Start`: picks the sync mode (see [`journal::decide_mode`]).
    async fn start(
        &mut self,
        settings: IndexSettings,
        cursor: Option<IndexCursor>,
    ) -> (String, IndexSyncMode) {
        if !self.shared.cfg.enabled {
            let epoch = lock(&self.shared.journal).epoch().to_string();
            self.shared.touch();
            return (epoch, IndexSyncMode::Disabled);
        }
        self.remember_settings(settings).await;
        self.rebuild_scope().await;
        let fingerprint = self.fingerprint();
        // A full walk that is still running (the hub reconnected in the
        // middle of it) counts as built with its own settings: the walk goes
        // on, and the journal hands the hub what it missed. That holds even
        // when the walk started a new epoch the hub hasn't applied a batch of
        // yet (its cursor is older): all of it is still held, from seq 1.
        let walking = self.full_gen.is_some() && self.full_built == fingerprint;
        let built_with_matches = walking || self.state.built_with.as_ref() == Some(&fingerprint);
        let full_scan_due = !walking
            && self
                .state
                .last_full_scan_ms
                .is_none_or(|t| t + hours_ms(self.shared.cfg.full_scan_hours) <= now_ms());
        let mode = {
            let j = lock(&self.shared.journal);
            let fresh_walk =
                walking && j.acked() == 0 && cursor.as_ref().is_none_or(|c| c.epoch != j.epoch());
            decide_mode(&ModeInputs {
                enabled: true,
                cursor: cursor.as_ref(),
                built_with_matches,
                full_scan_due,
                needs_reconcile: j.needs_reconcile(),
                journal_covers: cursor.as_ref().is_some_and(|c| j.covers(c)),
                fresh_walk,
            })
        };
        tracing::info!("index sync mode: {mode:?}");
        match mode {
            IndexSyncMode::Full => self.start_full_now(true).await,
            IndexSyncMode::Reconcile => {
                self.shared.bump_gen(true);
                // Stays pending until a `DirStamps` answer has been delivered
                // in full: a connection that drops first must be asked again.
                lock(&self.shared.journal).set_needs_reconcile(true);
                self.shared.progress.reset();
                self.shared.reconciling.store(true, Ordering::SeqCst);
                self.reconcile_until = Some(Instant::now() + RECONCILE_GRACE);
            }
            IndexSyncMode::Journal => {
                let mut j = lock(&self.shared.journal);
                match &cursor {
                    Some(c) if c.epoch == j.epoch() => j.resume(c.seq),
                    // A fresh walk: the hub gets this epoch from its start.
                    _ => j.resume(0),
                }
            }
            IndexSyncMode::Disabled => {}
        }
        if matches!(mode, IndexSyncMode::Journal | IndexSyncMode::Reconcile) {
            // Mounts that came or went while the hub was away.
            self.apply_scope_change(&BTreeSet::new()).await;
        }
        self.shared.started.store(true, Ordering::SeqCst);
        if self.next_partial.is_none() {
            let interval = Duration::from_secs(self.shared.cfg.rescan_interval_mins * 60);
            self.next_partial = Some(Instant::now() + interval);
            lock(&self.shared.info).next_partial_ms = Some(now_ms() + interval.as_millis() as i64);
        }
        if self.next_scope_check.is_none() {
            self.next_scope_check = Some(Instant::now() + self.scope_refresh);
        }
        let epoch = lock(&self.shared.journal).epoch().to_string();
        self.shared.touch();
        (epoch, mode)
    }

    /// Full Disk Access came or went: builds the scope again. Locations that
    /// are allowed now are walked; ones that aren't any more are cleared from
    /// the index and left alone.
    async fn rescope(&mut self) {
        if !self.active() {
            return;
        }
        let old_roots = self.scope.roots.clone();
        self.rebuild_scope().await;
        if old_roots != self.scope.roots {
            tracing::info!(
                "the indexed roots changed with Full Disk Access; rescanning everything"
            );
            self.start_full_now(false).await;
        } else {
            // The index is complete again once the locations are in (or out).
            self.state.built_with = None;
            self.save_state().await;
            let generation = self.shared.job_gen.load(Ordering::SeqCst);
            let sweep = self.shared.watch.current_sweep();
            self.apply_scope_change(&BTreeSet::new()).await;
            self.enqueue(JobKind::Mark, generation, sweep, false);
        }
        self.shared.touch();
    }

    /// New settings while connected: rescan what they affect.
    async fn apply_settings(&mut self, settings: IndexSettings) {
        let old = self.settings.clone();
        let old_roots = self.scope.roots.clone();
        self.remember_settings(settings).await;
        if !self.active() {
            return;
        }
        self.rebuild_scope().await;
        let new = self.settings.clone();
        let mounts = |s: &IndexSettings| s.network_mounts.iter().cloned().collect::<BTreeSet<_>>();
        let (old_m, new_m) = (mounts(&old), mounts(&new));
        if old.ignore != new.ignore || old_roots != self.scope.roots {
            tracing::info!("index settings changed; rescanning everything");
            self.start_full_now(false).await;
        } else if old_m == new_m {
            // Mounts may have come or gone since the scope was last read.
            self.apply_scope_change(&BTreeSet::new()).await;
        } else {
            self.state.built_with = None;
            self.save_state().await;
            let generation = self.shared.job_gen.load(Ordering::SeqCst);
            let sweep = self.shared.watch.current_sweep();
            let added: Vec<String> = new_m.difference(&old_m).cloned().collect();
            let removed: Vec<String> = old_m.difference(&new_m).cloned().collect();
            let skip: BTreeSet<String> = added.iter().chain(&removed).cloned().collect();
            if !added.is_empty() {
                self.enqueue(
                    JobKind::Rescan {
                        dirs: added,
                        recursive: true,
                    },
                    generation,
                    sweep,
                    false,
                );
            }
            if !removed.is_empty() {
                self.enqueue(JobKind::Clear { dirs: removed }, generation, sweep, false);
            }
            // Mount changes the settings didn't cover; before the mark, so
            // the index counts as built only once they are in.
            self.apply_scope_change(&skip).await;
            self.enqueue(JobKind::Mark, generation, sweep, false);
        }
        self.shared.touch();
    }
}

/// Answers a hub `Rescan` once the walker's backlog of hub folders is below
/// [`RESCAN_BACKLOG`] (or after [`RESCAN_ACK_WAIT`] at the latest).
async fn ack_when_room(shared: Arc<Shared>, mut reply: oneshot::Sender<()>) {
    let deadline = tokio::time::Instant::now() + RESCAN_ACK_WAIT;
    while shared.queued_dirs.load(Ordering::SeqCst) >= RESCAN_BACKLOG
        && tokio::time::Instant::now() < deadline
    {
        tokio::select! {
            () = reply.closed() => return,
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
    let _ = reply.send(());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn scheduled_rescans_cover_unwatched_subtrees_and_network_mounts() {
        let roots = v(&["/srv/data"]);
        let net = v(&["/mnt/share"]);
        // Everything watched, nothing opted in: nothing to do.
        assert!(scheduled_targets(&roots, &[], Some(vec![])).is_empty());
        // Unwatched subtrees plus the opted-in mount, sorted and unique.
        assert_eq!(
            scheduled_targets(
                &roots,
                &net,
                Some(v(&["/srv/data/z", "/srv/data/a", "/mnt/share"]))
            ),
            ["/mnt/share", "/srv/data/a", "/srv/data/z"]
        );
        // Watching unavailable: rescan every root.
        assert_eq!(
            scheduled_targets(&roots, &net, None),
            ["/mnt/share", "/srv/data"]
        );
    }

    #[test]
    fn hours_convert_to_milliseconds() {
        assert_eq!(hours_ms(24), 86_400_000);
        assert_eq!(hours_ms(u64::MAX), i64::MAX);
    }

    #[test]
    fn lost_events_queue_at_most_one_rescan_and_one_after_it() {
        let roots = v(&["/srv/data"]);
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let mut bulk = Bulk::default();
        assert_eq!(bulk.offer(BTreeSet::new(), &roots), None);
        assert_eq!(
            bulk.offer(set(&["/srv/data/a"]), &roots),
            Some(set(&["/srv/data/a"]))
        );
        // A burst of overflows while it is queued or running: nothing more is
        // queued now...
        for i in 0..50 {
            assert_eq!(
                bulk.offer(set(&[&format!("/srv/data/b{}", i % 3)]), &roots),
                None
            );
        }
        // ...and afterwards they are one rescan.
        assert_eq!(
            bulk.done(),
            set(&["/srv/data/b0", "/srv/data/b1", "/srv/data/b2"])
        );
        assert_eq!(
            bulk.offer(set(&["/srv/data/c"]), &roots),
            Some(set(&["/srv/data/c"]))
        );
        assert!(bulk.done().is_empty());
        // Too many to track: the roots stand for them.
        assert!(bulk.offer(set(&["/srv/data/d"]), &roots).is_some());
        let many: BTreeSet<String> = (0..=MAX_RELIST_FOLDERS)
            .map(|i| format!("/srv/data/{i}"))
            .collect();
        assert_eq!(bulk.offer(many, &roots), None);
        assert_eq!(bulk.done(), set(&["/srv/data"]));
    }
}

#[cfg(all(test, unix))]
mod actor_tests {
    use super::*;
    use keepnet_proto::agent::index::INDEX_WINDOW;
    use scope::{Mount, MountKind};
    use std::sync::Mutex as StdMutex;

    struct Harness {
        idx: Indexer,
        session: IndexSession,
        root: PathBuf,
        stop: CancellationToken,
        _dir: tempfile::TempDir,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.stop.cancel();
        }
    }

    fn harness(discover: DiscoverMounts, refresh: Duration) -> Harness {
        harness_in(tempfile::tempdir().unwrap(), discover, refresh)
    }

    fn harness_in(dir: tempfile::TempDir, discover: DiscoverMounts, refresh: Duration) -> Harness {
        harness_with(dir, discover, refresh, DEBOUNCE)
    }

    fn harness_with(
        dir: tempfile::TempDir,
        discover: DiscoverMounts,
        refresh: Duration,
        debounce: Duration,
    ) -> Harness {
        let root = dir.path().join("tree");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("mnt/inner")).unwrap();
        std::fs::write(root.join("docs/a.txt"), b"a").unwrap();
        std::fs::write(root.join("mnt/inner/x.txt"), b"x").unwrap();
        let cfg = IndexConfig {
            roots: vec![root.to_str().unwrap().to_string()],
            ..IndexConfig::default()
        };
        let stop = CancellationToken::new();
        let idx = Indexer::spawn_with(
            &dir.path().join("agent.toml"),
            cfg,
            stop.clone(),
            discover,
            refresh,
            debounce,
        );
        let session = idx.attach();
        Harness {
            idx,
            session,
            root,
            stop,
            _dir: dir,
        }
    }

    fn settings() -> IndexSettings {
        IndexSettings {
            ignore: vec![],
            network_mounts: vec![],
        }
    }

    /// Everything the connection would send, acknowledged as it goes.
    fn drain(h: &Harness) -> Vec<IndexChange> {
        let mut out = Vec::new();
        loop {
            let next = lock(&h.idx.shared.journal).next_to_send(h.session.generation);
            let Some(b) = next else { break };
            h.session.ack(b.seq);
            out.extend(b.changes);
        }
        out
    }

    /// How long a wait may last before the test calls it a hang. Far beyond
    /// what a slow machine needs: the waits below end when the thing they
    /// wait for happens, never when a budget runs out.
    const HANG: Duration = Duration::from_secs(60);

    /// Waits until `ready` holds, looking again at every journal tick (a
    /// batch pushed or acknowledged) and every 20 ms for what doesn't tick.
    async fn wait_until(h: &Harness, what: &str, mut ready: impl FnMut() -> bool) {
        let mut ticks = h.idx.shared.tick.subscribe();
        let limit = Instant::now() + HANG;
        while !ready() {
            assert!(Instant::now() < limit, "never saw {what}");
            let _ = tokio::time::timeout(Duration::from_millis(20), ticks.changed()).await;
        }
    }

    /// Waits until a walk that nobody acknowledges has filled the window and
    /// sits held back by it, still walking. With more entries than
    /// `INDEX_WINDOW` batches hold, that is the one place it can come to rest,
    /// and nothing it does next depends on the clock.
    async fn walk_stalled(h: &Harness) {
        wait_until(h, "the walk to fill the window", || {
            lock(&h.idx.shared.journal).retained() >= INDEX_WINDOW
                && h.idx.status().phase == IndexPhase::Walking
        })
        .await;
    }

    async fn wait_for(h: &Harness, what: &str, mut done: impl FnMut(&[IndexChange]) -> bool) {
        let mut seen = Vec::new();
        let limit = Instant::now() + HANG;
        while Instant::now() < limit {
            seen.extend(drain(h));
            if done(&seen) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never saw {what}: {seen:?}");
    }

    async fn first_walk(h: &Harness) {
        let (_, mode) = match h.session.start(settings(), None).await.unwrap() {
            IndexResponse::Started { epoch, mode } => (epoch, mode),
            other => panic!("{other:?}"),
        };
        assert_eq!(mode, IndexSyncMode::Full);
        h.session.open_stream();
        let mut done = false;
        let limit = Instant::now() + HANG;
        while !done && Instant::now() < limit {
            drain(h);
            done = h.idx.status().phase == IndexPhase::Watching;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(done, "the first walk never finished");
    }

    static MOUNTS: StdMutex<Vec<Mount>> = StdMutex::new(Vec::new());
    fn fake_mounts() -> Vec<Mount> {
        MOUNTS.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn mounts_that_appear_later_are_cleared_and_ones_that_go_are_listed_again() {
        let h = harness(fake_mounts, Duration::from_millis(100));
        first_walk(&h).await;
        let mnt = h.root.join("mnt").to_str().unwrap().to_string();

        // A temporary filesystem is mounted over a folder that was indexed.
        *MOUNTS.lock().unwrap() = vec![Mount {
            mount_point: mnt.clone(),
            fs_type: "tmpfs".into(),
            kind: MountKind::Pseudo,
        }];
        wait_for(&h, "the clear of the new mount", |c| {
            c.contains(&IndexChange::Clear { dir: mnt.clone() })
        })
        .await;
        assert_eq!(h.idx.status().excluded.len(), 1);

        // It goes away again: the folder is listed afresh.
        MOUNTS.lock().unwrap().clear();
        wait_for(&h, "the listing after the unmount", |c| {
            c.iter()
                .any(|c| matches!(c, IndexChange::Listing { dir, .. } if *dir == mnt))
        })
        .await;
        assert!(h.idx.status().excluded.is_empty());
    }

    fn listed(changes: &[IndexChange], dir: &Path) -> bool {
        let dir = dir.to_str().unwrap();
        changes
            .iter()
            .any(|c| matches!(c, IndexChange::Listing { dir: d, .. } if d == dir))
    }

    #[tokio::test]
    async fn protected_macos_folders_follow_the_full_disk_access_grant() {
        let dir = tempfile::tempdir().unwrap();
        // This temp tree plays the home folder on a Mac.
        let home = dir.path().join("tree");
        let docs = home.join("Documents");
        let guard = crate::tcc::force_policy_for_tests(&home, false);
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("secret.txt"), b"s").unwrap();
        let h = harness_in(dir, Vec::new, Duration::from_secs(3600));

        // No grant: the walk lists the home folder (Documents is an entry in
        // it) and the ordinary folders, and never Documents itself.
        let (_, mode) = match h.session.start(settings(), None).await.unwrap() {
            IndexResponse::Started { epoch, mode } => (epoch, mode),
            other => panic!("{other:?}"),
        };
        assert_eq!(mode, IndexSyncMode::Full);
        h.session.open_stream();
        let mut seen = Vec::new();
        let limit = Instant::now() + HANG;
        while h.idx.status().phase != IndexPhase::Watching && Instant::now() < limit {
            seen.extend(drain(&h));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        seen.extend(drain(&h));
        assert_eq!(h.idx.status().phase, IndexPhase::Watching);
        assert!(listed(&seen, &h.root), "{seen:?}");
        assert!(listed(&seen, &h.root.join("docs")), "{seen:?}");
        assert!(!listed(&seen, &docs), "{seen:?}");
        assert!(
            seen.iter().all(|c| match c {
                IndexChange::Listing { dir, entries, .. } =>
                    !dir.starts_with(docs.to_str().unwrap())
                        && (dir != h.root.to_str().unwrap()
                            || entries.iter().any(|e| e.name == "Documents")),
                _ => true,
            }),
            "{seen:?}"
        );

        // The grant appears: the folder is walked without a restart.
        guard.set_granted(true);
        h.idx.protection_changed();
        wait_for(&h, "Documents listed after the grant", |c| {
            c.iter().any(|c| match c {
                IndexChange::Listing { dir, entries, .. } => {
                    dir == docs.to_str().unwrap() && entries.iter().any(|e| e.name == "secret.txt")
                }
                _ => false,
            })
        })
        .await;

        // And goes away: what was indexed there is cleared, nothing more is
        // read from it.
        guard.set_granted(false);
        h.idx.protection_changed();
        let docs_wire = docs.to_str().unwrap().to_string();
        wait_for(&h, "the clear after the grant went", |c| {
            c.contains(&IndexChange::Clear {
                dir: docs_wire.clone(),
            })
        })
        .await;
    }

    /// A restart right after the status said the walk was done must find the
    /// walk remembered (the tests that stop and start an agent do exactly
    /// that). Saving the state is slowed down here so the order shows.
    #[cfg(feature = "test-hooks")]
    #[tokio::test]
    async fn the_status_reports_a_finished_walk_only_after_the_state_file_remembers_it() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = state::state_path(&dir.path().join("agent.toml"));
        test_hooks::slow_down_state_saves(&state_file, Duration::from_millis(500));
        let h = harness_in(dir, Vec::new, Duration::from_secs(3600));
        let IndexResponse::Started { .. } = h.session.start(settings(), None).await.unwrap() else {
            panic!()
        };
        h.session.open_stream();
        wait_until(&h, "the walk reported as done", || {
            drain(&h);
            let status = h.idx.status();
            status.last_full_scan_ms.is_some() || status.phase == IndexPhase::Watching
        })
        .await;
        let saved = IndexState::load(&state_file);
        assert!(saved.built_with.is_some(), "{saved:?}");
        assert_eq!(saved.last_full_scan_ms, h.idx.status().last_full_scan_ms);
    }

    #[tokio::test]
    async fn own_writes_reach_the_index_before_the_watcher_debounce() {
        // The watcher's debounce is an hour here: it never gets to run, so
        // whatever is indexed came by the write notice alone.
        let h = harness_with(
            tempfile::tempdir().unwrap(),
            Vec::new,
            Duration::from_secs(3600),
            Duration::from_secs(3600),
        );
        first_walk(&h).await;
        let docs = h.root.join("docs");
        let wire = |p: &Path| p.to_str().unwrap().to_string();

        // A new file, a new folder with a file in it, and a partial file
        // that must never show up.
        std::fs::write(docs.join("new.txt"), b"n").unwrap();
        std::fs::create_dir_all(h.root.join("fresh/deep")).unwrap();
        std::fs::write(h.root.join("fresh/deep/f.txt"), b"f").unwrap();
        std::fs::write(docs.join(".keepnet-partial-0123456789abcdef"), b"p").unwrap();
        h.session.note_written(vec![
            wire(&docs.join("new.txt")),
            wire(&h.root.join("fresh")),
        ]);
        let deep = wire(&h.root.join("fresh/deep"));
        let docs_wire = wire(&docs);
        let mut seen: Vec<IndexChange> = Vec::new();
        let limit = Instant::now() + HANG;
        let has = |seen: &[IndexChange]| {
            let listed = |dir: &str, name: &str| {
                seen.iter().any(|c| {
                    matches!(c, IndexChange::Listing { dir: d, entries, .. }
                        if d == dir && entries.iter().any(|e| e.name == name))
                })
            };
            listed(&docs_wire, "new.txt") && listed(&deep, "f.txt")
        };
        while !has(&seen) && Instant::now() < limit {
            seen.extend(drain(&h));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(has(&seen), "never indexed: {seen:?}");
        let partial_seen = seen.iter().any(|c| match c {
            IndexChange::Listing { entries, .. } => entries
                .iter()
                .any(|e| e.name.starts_with(".keepnet-partial")),
            _ => false,
        });
        assert!(!partial_seen, "a partial file was indexed: {seen:?}");

        // A removed file disappears from its folder's listing.
        std::fs::remove_file(docs.join("new.txt")).unwrap();
        h.session.note_written(vec![wire(&docs.join("new.txt"))]);
        wait_for(&h, "the listing without the removed file", |c| {
            c.iter().any(|c| {
                matches!(c, IndexChange::Listing { dir, entries, .. }
                    if *dir == docs_wire && !entries.iter().any(|e| e.name == "new.txt"))
            })
        })
        .await;
    }

    #[tokio::test]
    async fn own_writes_are_ignored_when_indexing_is_off_or_out_of_scope() {
        // Out of scope: nothing is listed for a folder outside the roots.
        let h = harness(Vec::new, Duration::from_secs(3600));
        first_walk(&h).await;
        let wire = |p: &Path| p.to_str().unwrap().to_string();
        let docs = h.root.join("docs");
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("x.txt"), b"x").unwrap();
        // One notice for both, so one job looks at both folders. A folder in
        // the roots is listed, which shows the job is running.
        h.session.note_written(vec![
            wire(&other.path().join("x.txt")),
            wire(&docs.join("a.txt")),
        ]);
        let (mut first, mut second) = (Vec::new(), Vec::new());
        wait_for(&h, "the listing of docs", |c| {
            first = c.to_vec();
            listed(c, &docs)
        })
        .await;
        // The walker runs one job at a time: once the next job's listing
        // is there, the first job (and so the out-of-scope folder) is done.
        h.session.rescan(vec![wire(&h.root)], false).await.unwrap();
        wait_for(&h, "the listing of the root", |c| {
            second = c.to_vec();
            listed(c, &h.root)
        })
        .await;
        let seen: Vec<_> = first.into_iter().chain(second).collect();
        assert!(
            seen.iter()
                .all(|c| matches!(c, IndexChange::Listing { dir, .. }
                if *dir == wire(&docs) || *dir == wire(&h.root))),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn the_hubs_rescan_is_answered_only_while_the_backlog_has_room() {
        let h = harness(Vec::new, Duration::from_secs(3600));
        first_walk(&h).await;
        let dir = h.root.to_str().unwrap().to_string();
        h.idx
            .shared
            .queued_dirs
            .store(RESCAN_BACKLOG + 50, Ordering::SeqCst);
        let session = h.session.rescan(vec![dir.clone()], false);
        tokio::pin!(session);
        let early = tokio::time::timeout(Duration::from_millis(400), &mut session).await;
        assert!(early.is_err(), "answered with a full backlog");
        h.idx.shared.queued_dirs.store(0, Ordering::SeqCst);
        tokio::time::timeout(HANG, &mut session)
            .await
            .expect("not answered once there was room")
            .unwrap();
    }

    #[tokio::test]
    async fn a_stamp_walk_leaves_the_progress_of_a_running_full_walk_alone() {
        let h = harness(Vec::new, Duration::from_secs(3600));
        let shared = &h.idx.shared;
        shared.full_active.store(true, Ordering::SeqCst);
        shared.progress.dirs.store(123, Ordering::Relaxed);
        shared.progress.entries.store(4567, Ordering::Relaxed);
        let (mut rx, done) = h.session.dir_stamps();
        let mut paths = Vec::new();
        while let Some(chunk) = rx.recv().await {
            paths.extend(chunk.into_iter().map(|s| s.path));
        }
        assert!(paths.contains(&h.root.to_str().unwrap().to_string()));
        assert_eq!(shared.progress.dirs.load(Ordering::Relaxed), 123);
        assert_eq!(shared.progress.entries.load(Ordering::Relaxed), 4567);
        assert!(done.complete.load(Ordering::SeqCst));

        // Without a full walk, the stamp walk does report its own progress.
        shared.full_active.store(false, Ordering::SeqCst);
        let (mut rx, _) = h.session.dir_stamps();
        while rx.recv().await.is_some() {}
        assert_eq!(shared.progress.dirs.load(Ordering::Relaxed), 4);
    }

    static MOUNTS_AT_RECONNECT: StdMutex<Vec<Mount>> = StdMutex::new(Vec::new());
    fn mounts_at_reconnect() -> Vec<Mount> {
        MOUNTS_AT_RECONNECT.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_mount_change_first_seen_at_a_reconnect_is_still_applied() {
        // The periodic mount check never runs: only the reconnect's `Start`
        // reads the mount table.
        let mut h = harness(mounts_at_reconnect, Duration::from_secs(3600));
        first_walk(&h).await;
        let mnt = h.root.join("mnt").to_str().unwrap().to_string();
        let epoch = lock(&h.idx.shared.journal).epoch().to_string();
        let reconnect = |h: &Harness| {
            let j = lock(&h.idx.shared.journal);
            IndexCursor {
                epoch: j.epoch().to_string(),
                seq: j.acked(),
            }
        };

        *MOUNTS_AT_RECONNECT.lock().unwrap() = vec![Mount {
            mount_point: mnt.clone(),
            fs_type: "tmpfs".into(),
            kind: MountKind::Pseudo,
        }];
        let session = h.idx.attach();
        let IndexResponse::Started { epoch: e, mode } = session
            .start(settings(), Some(reconnect(&h)))
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!((e, mode), (epoch.clone(), IndexSyncMode::Journal));
        session.open_stream();
        h.session = session;
        wait_for(&h, "the clear of the mount", |c| {
            c.contains(&IndexChange::Clear { dir: mnt.clone() })
        })
        .await;

        // And it goes away before the next reconnect: listed again.
        MOUNTS_AT_RECONNECT.lock().unwrap().clear();
        let session = h.idx.attach();
        let IndexResponse::Started { mode, .. } = session
            .start(settings(), Some(reconnect(&h)))
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(mode, IndexSyncMode::Journal);
        session.open_stream();
        h.session = session;
        wait_for(&h, "the listing of the unmounted folder", |c| {
            c.iter()
                .any(|c| matches!(c, IndexChange::Listing { dir, .. } if *dir == mnt))
        })
        .await;
    }

    #[tokio::test]
    async fn a_walk_in_a_new_epoch_survives_a_reconnect_before_the_hub_applied_any_of_it() {
        let mut h = harness(Vec::new, Duration::from_secs(3600));
        for i in 0..20_000 {
            std::fs::write(h.root.join(format!("docs/f{i:06}")), b"").unwrap();
        }
        first_walk(&h).await;
        let old = {
            let j = lock(&h.idx.shared.journal);
            IndexCursor {
                epoch: j.epoch().to_string(),
                seq: j.acked(),
            }
        };
        // The ignore list changed: a full walk in a new epoch.
        let changed = IndexSettings {
            ignore: vec!["*.bak".into()],
            network_mounts: vec![],
        };
        let session = h.idx.attach();
        let IndexResponse::Started { epoch, mode } = session
            .start(changed.clone(), Some(old.clone()))
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(mode, IndexSyncMode::Full);
        assert_ne!(epoch, old.epoch);
        session.open_stream();
        walk_stalled(&h).await;
        // The hub received a full window of batches but applied none (a long
        // prune, say) when the connection dropped.
        let mut sent = 0;
        while let Some(b) = lock(&h.idx.shared.journal).next_to_send(session.generation) {
            sent = b.seq;
        }
        assert_eq!(sent, INDEX_WINDOW as u64);
        drop(session);

        // It still holds the old cursor. The walk goes on, from seq 1.
        let session = h.idx.attach();
        let IndexResponse::Started { epoch: again, mode } =
            session.start(changed.clone(), Some(old)).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (again.clone(), mode),
            (epoch.clone(), IndexSyncMode::Journal)
        );
        assert_eq!(h.idx.status().phase, IndexPhase::Walking);
        session.open_stream();
        let first = lock(&h.idx.shared.journal).next_to_send(session.generation);
        assert_eq!(first.map(|b| (b.epoch, b.seq)), Some((epoch.clone(), 1)));

        // It finishes and counts as built with the new settings: the next
        // start resumes the journal instead of walking again.
        h.session = session;
        let limit = Instant::now() + HANG;
        while h.idx.status().phase != IndexPhase::Watching && Instant::now() < limit {
            drain(&h);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(h.idx.status().phase, IndexPhase::Watching);
        drain(&h);
        let cursor = {
            let j = lock(&h.idx.shared.journal);
            IndexCursor {
                epoch: j.epoch().to_string(),
                seq: j.acked(),
            }
        };
        let session = h.idx.attach();
        let IndexResponse::Started { mode, .. } =
            session.start(changed, Some(cursor)).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(mode, IndexSyncMode::Journal);
    }

    #[tokio::test]
    async fn a_hub_that_asked_again_during_a_full_walk_keeps_the_walk() {
        // Several thousand entries and no acknowledgements: the walk stalls
        // at the window, still running.
        let h = harness(Vec::new, Duration::from_secs(3600));
        for i in 0..20_000 {
            std::fs::write(h.root.join(format!("docs/f{i:06}")), b"").unwrap();
        }
        let IndexResponse::Started { epoch, mode } =
            h.session.start(settings(), None).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(mode, IndexSyncMode::Full);
        h.session.open_stream();
        walk_stalled(&h).await;
        // The hub got a full window of batches, acknowledged some, and
        // reconnects.
        let mut got = 0;
        while let Some(b) = lock(&h.idx.shared.journal).next_to_send(h.session.generation) {
            got = b.seq;
        }
        assert_eq!(got, INDEX_WINDOW as u64);
        h.session.ack(2);
        // The connection drops and a new one comes in.
        let session = h.idx.attach();
        let cursor = IndexCursor {
            epoch: epoch.clone(),
            seq: 2,
        };
        let IndexResponse::Started { epoch: again, mode } =
            session.start(settings(), Some(cursor)).await.unwrap()
        else {
            panic!()
        };
        assert_eq!((again, mode), (epoch, IndexSyncMode::Journal));
        assert_eq!(h.idx.status().phase, IndexPhase::Walking);
    }
}
