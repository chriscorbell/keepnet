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
use scope::{Scope, ScopeSpec};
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
    started: AtomicBool,
    full_active: AtomicBool,
    hub_jobs: AtomicUsize,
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
    Full,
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
        let _ = cmd.send(Cmd::JobDone {
            generation: job.generation,
            hub: job.hub,
            completed,
            full: matches!(job.kind, JobKind::Full),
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
        JobKind::Full => walk.full(&mut out),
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
    Rescan {
        dirs: Vec<String>,
        recursive: bool,
        reply: oneshot::Sender<()>,
    },
    JobDone {
        generation: u64,
        hub: bool,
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
        let shared = Arc::new(Shared {
            watch: WatchHub::new(cfg.max_watches),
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
            worker: None,
            full_gen: None,
            full_built: BuiltWith::default(),
            next_partial: None,
            debounce: None,
            reconcile_until: None,
        };
        tokio::spawn(actor.run(cmd_rx, shutdown));
        Indexer {
            shared,
            cmd: cmd_tx,
        }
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

    /// The hub acknowledged every batch up to `seq`.
    pub fn ack(&self, seq: u64) {
        self.shared().ack(seq);
    }

    /// Starts a folder-stamp walk on its own low-priority thread and returns
    /// the chunks as they are produced. Dropping the receiver stops the walk.
    /// The channel is empty and closed when indexing is disabled.
    pub fn dir_stamps(&self) -> mpsc::Receiver<Vec<DirStamp>> {
        let (tx, rx) = mpsc::channel(2);
        let shared = self.shared().clone();
        if !shared.cfg.enabled {
            return rx;
        }
        let scope = lock(&shared.info).scope.clone();
        shared.stamps_active.fetch_add(1, Ordering::SeqCst);
        shared.progress.reset();
        shared.touch();
        let cmd = self.indexer.cmd.clone();
        let thread_shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("keepnet-index-stamps".into())
            .spawn(move || {
                priority::lower_current_thread();
                let shared = thread_shared;
                let is_cancelled = || tx.is_closed();
                let touch = || shared.touch();
                let mut walk = Walk {
                    scope: &scope,
                    watch: Some(&shared.watch),
                    sweep: shared.watch.current_sweep(),
                    cancelled: &is_cancelled,
                    progress: &shared.progress,
                    touch: &touch,
                    throttle: Throttle::gentle(),
                };
                let _ = walk.stamps(&mut |chunk| tx.blocking_send(chunk).is_ok());
                shared.stamps_active.fetch_sub(1, Ordering::SeqCst);
                let _ = cmd.send(Cmd::StampsDone);
                shared.touch();
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start the folder stamp walk: {e}");
            shared.stamps_active.fetch_sub(1, Ordering::SeqCst);
        }
        rx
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
    worker: Option<std_mpsc::Sender<Job>>,
    /// Generation of the full walk that is queued or running.
    full_gen: Option<u64>,
    full_built: BuiltWith,
    next_partial: Option<Instant>,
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
                        self.debounce = Some(Instant::now() + DEBOUNCE);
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
        let mut next = [self.debounce, self.next_partial, self.reconcile_until]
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
            return;
        }
        if self.debounce.is_some_and(|t| t <= now) {
            self.debounce = None;
            self.process_watch_events().await;
        }
        if self.next_partial.is_some_and(|t| t <= now) {
            self.schedule_partial_rescan();
        }
        if self.full_gen.is_none() {
            let due = self
                .state
                .last_full_scan_ms
                .is_some_and(|t| t + hours_ms(self.shared.cfg.full_scan_hours) <= now_ms());
            if due {
                tracing::info!("daily full rescan");
                self.start_full(false);
            }
        }
    }

    fn save_state(&self) {
        if let Err(e) = self.state.save(&self.state_path) {
            tracing::warn!("{e:#}");
        }
    }

    fn fingerprint(&self) -> BuiltWith {
        BuiltWith::new(&self.scope.roots, &self.settings)
    }

    async fn rebuild_scope(&mut self) {
        let settings = self.settings.clone();
        let roots = self.shared.cfg.wire_roots().unwrap_or_default();
        let built = tokio::task::spawn_blocking(move || {
            Scope::build(ScopeSpec {
                flavor: Flavor::CURRENT,
                configured_roots: &roots,
                mounts: scope::discover_mounts(),
                settings: &settings,
                home: home_wire(),
            })
        })
        .await;
        if let Ok(s) = built {
            self.scope = Arc::new(s);
            lock(&self.shared.info).scope = self.scope.clone();
        }
        self.shared.watch.sync_roots(&self.scope.roots);
    }

    fn enqueue(&mut self, kind: JobKind, generation: u64, sweep: u64, hub: bool) {
        if hub {
            self.shared.hub_jobs.fetch_add(1, Ordering::SeqCst);
        }
        let job = Job {
            kind,
            generation,
            scope: self.scope.clone(),
            sweep,
            hub,
            built: self.fingerprint(),
        };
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
                    if hub {
                        self.shared.hub_jobs.fetch_sub(1, Ordering::SeqCst);
                    }
                    return;
                }
            }
        }
        if let Some(w) = &self.worker {
            let _ = w.send(job);
        }
        self.shared.touch();
    }

    /// Queues a walk of the whole scope, cancelling any running walk.
    fn start_full(&mut self, reset_journal: bool) {
        let generation = self.shared.bump_gen(reset_journal);
        lock(&self.shared.journal).set_needs_reconcile(false);
        // Until it completes, a restart must walk again.
        self.state.built_with = None;
        self.save_state();
        let sweep = self.shared.watch.begin_sweep();
        self.shared.progress.reset();
        self.shared.progress.unreadable.store(0, Ordering::Relaxed);
        self.full_gen = Some(generation);
        self.full_built = self.fingerprint();
        self.shared.full_active.store(true, Ordering::SeqCst);
        self.enqueue(JobKind::Full, generation, sweep, false);
    }

    fn schedule_partial_rescan(&mut self) {
        let interval = Duration::from_secs(self.shared.cfg.rescan_interval_mins * 60);
        self.next_partial = Some(Instant::now() + interval);
        lock(&self.shared.info).next_partial_ms = Some(now_ms() + interval.as_millis() as i64);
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
        let (events, overflow) = self.shared.watch.take_events();
        if events.is_empty() && !overflow {
            return;
        }
        let scope = self.scope.clone();
        let watch = self.shared.watch.clone();
        let processed = tokio::task::spawn_blocking(move || {
            watch::process_events(&scope, Some(&watch), events, overflow)
        })
        .await;
        let Ok(p) = processed else { return };
        if !p.changes.is_empty() {
            let (accepted, connected) = {
                let mut j = lock(&self.shared.journal);
                (j.push_watch(p.changes), j.connected())
            };
            self.shared.touch();
            if !accepted {
                tracing::warn!("too many changes waiting for the hub; a full rescan will catch up");
                if connected && self.full_gen.is_none() {
                    self.start_full(false);
                    return;
                }
            }
        }
        let generation = self.shared.job_gen.load(Ordering::SeqCst);
        let sweep = self.shared.watch.current_sweep();
        if p.rescan_roots {
            let roots = self.scope.roots.clone();
            self.enqueue(
                JobKind::Rescan {
                    dirs: roots,
                    recursive: true,
                },
                generation,
                sweep,
                false,
            );
        } else if !p.rescan.is_empty() {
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
                    self.start_full(false);
                }
                let _ = reply.send(());
            }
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
                let _ = reply.send(());
            }
            Cmd::JobDone {
                generation,
                hub,
                completed,
                full,
                mark,
                sweep,
                built,
            } => {
                if hub {
                    self.shared.hub_jobs.fetch_sub(1, Ordering::SeqCst);
                }
                if full && self.full_gen == Some(generation) {
                    self.full_gen = None;
                    self.shared.full_active.store(false, Ordering::SeqCst);
                    if completed {
                        self.shared.watch.end_sweep(sweep);
                        let now = now_ms();
                        self.state.last_full_scan_ms = Some(now);
                        self.state.built_with = Some(built);
                        lock(&self.shared.info).last_full_scan_ms = Some(now);
                        self.save_state();
                    }
                } else if mark && completed {
                    self.state.built_with = Some(built);
                    self.save_state();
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

    fn remember_settings(&mut self, settings: IndexSettings) {
        if self.state.settings.as_ref() != Some(&settings) {
            self.state.settings = Some(settings.clone());
            self.save_state();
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
        self.remember_settings(settings);
        self.rebuild_scope().await;
        let built_with_matches = self.state.built_with.as_ref() == Some(&self.fingerprint());
        let full_scan_due = self
            .state
            .last_full_scan_ms
            .is_none_or(|t| t + hours_ms(self.shared.cfg.full_scan_hours) <= now_ms());
        let mode = {
            let j = lock(&self.shared.journal);
            decide_mode(&ModeInputs {
                enabled: true,
                cursor: cursor.as_ref(),
                built_with_matches,
                full_scan_due,
                needs_reconcile: j.needs_reconcile(),
                journal_covers: cursor.as_ref().is_some_and(|c| j.covers(c)),
            })
        };
        tracing::info!("index sync mode: {mode:?}");
        match mode {
            IndexSyncMode::Full => self.start_full(true),
            IndexSyncMode::Reconcile => {
                self.shared.bump_gen(true);
                lock(&self.shared.journal).set_needs_reconcile(false);
                self.shared.progress.reset();
                self.shared.reconciling.store(true, Ordering::SeqCst);
                self.reconcile_until = Some(Instant::now() + RECONCILE_GRACE);
            }
            IndexSyncMode::Journal => {
                if let Some(c) = &cursor {
                    lock(&self.shared.journal).resume(c.seq);
                }
            }
            IndexSyncMode::Disabled => {}
        }
        self.shared.started.store(true, Ordering::SeqCst);
        if self.next_partial.is_none() {
            let interval = Duration::from_secs(self.shared.cfg.rescan_interval_mins * 60);
            self.next_partial = Some(Instant::now() + interval);
            lock(&self.shared.info).next_partial_ms = Some(now_ms() + interval.as_millis() as i64);
        }
        let epoch = lock(&self.shared.journal).epoch().to_string();
        self.shared.touch();
        (epoch, mode)
    }

    /// New settings while connected: rescan what they affect.
    async fn apply_settings(&mut self, settings: IndexSettings) {
        let old = self.settings.clone();
        let old_roots = self.scope.roots.clone();
        self.remember_settings(settings);
        if !self.active() {
            return;
        }
        self.rebuild_scope().await;
        let new = self.settings.clone();
        let mounts = |s: &IndexSettings| s.network_mounts.iter().cloned().collect::<BTreeSet<_>>();
        let (old_m, new_m) = (mounts(&old), mounts(&new));
        if old.ignore != new.ignore || old_roots != self.scope.roots {
            tracing::info!("index settings changed; rescanning everything");
            self.start_full(false);
        } else if old_m != new_m {
            self.state.built_with = None;
            self.save_state();
            let generation = self.shared.job_gen.load(Ordering::SeqCst);
            let sweep = self.shared.watch.current_sweep();
            let added: Vec<String> = new_m.difference(&old_m).cloned().collect();
            let removed: Vec<String> = old_m.difference(&new_m).cloned().collect();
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
            self.enqueue(JobKind::Mark, generation, sweep, false);
        }
        self.shared.touch();
    }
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
}
