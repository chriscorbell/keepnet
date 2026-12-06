//! Copies and moves between nodes (M5): jobs stored in SQLite
//! (`migrations/0005_transfers.sql`), a runner that streams each file from
//! the source agent through the hub to the destination agent, verifies the
//! BLAKE3 hashes both agents computed, and resumes after any interruption.
//! The HTTP endpoints are in `http::transfers`.
//!
//! # How it fits together
//!
//! * [`TransferJobs`] (in `AppState`) owns every job in memory
//!   ([`model::JobData`]) and mirrors it to SQLite: on every state change,
//!   and every couple of seconds while bytes move. `GET` is served from
//!   memory.
//! * Each active job has one task (`runner`): scan the sources, then work
//!   through the items one at a time, a file at a time. A file streams only
//!   while it holds a slot from [`slots::Slots`] (global and per node
//!   limits). Pause and cancel stop the task; resume, retry and answers to
//!   conflicts start a new one.
//! * One file is copied by `copy`: the source's hashed read and the
//!   destination's chunk run side by side, joined by the bounded pipe in
//!   [`relay`].
//! * Stages that a cancelled job left on an offline node are listed in
//!   `transfer_cleanup` and removed when the node is back.

mod copy;
mod errors;
mod model;
mod relay;
mod runner;
mod slots;
mod store;
mod trail;

use crate::config::TransfersConfig;
use crate::state::{AppState, Shared};
use crate::util::{now_ms, random_token};
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::api::MAX_FINISHED_TRANSFERS;
use keepnet_proto::api::{
    ConflictMode, TransferItemStatus, TransferJob, TransferKind, TransferState,
};
use keepnet_proto::{ErrorBody, ErrorCode};
use model::{ItemData, JobData, StateExt};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use errors::{Class, backoff, classify};
pub use relay::{RELAY_CHUNK, RELAY_DEPTH};

/// Finished jobs (done, failed or cancelled) the hub keeps. Beyond that the
/// oldest ones are forgotten; a failed one first has its partial copy
/// removed from the destination.
const KEEP_FINISHED: usize = 200;
/// How often progress is written to the database while a job runs.
const PERSIST_EVERY_MS: i64 = 2_000;
/// How long the runner waits for a task to stop before dropping it.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// A node as the job needs to remember it.
#[derive(Debug, Clone)]
pub struct NodeRef {
    pub id: String,
    pub name: String,
    pub os: String,
}

/// What `POST /api/v1/transfers` asks for, validated.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub kind: TransferKind,
    pub source: NodeRef,
    pub dest: NodeRef,
    pub dest_dir: String,
    /// Normalized wire paths on the source node.
    pub sources: Vec<String>,
    pub conflict: ConflictMode,
}

/// A job at run time.
pub(crate) struct JobRt {
    pub id: String,
    pub data: Mutex<JobData>,
    /// Serializes changes made through the API and holds the running task.
    pub ctl: tokio::sync::Mutex<Ctl>,
    /// Bytes of the file in flight (including what it already had).
    pub live: AtomicU64,
    pub last_persist: AtomicI64,
    /// One database write of the job at a time: a second `persist` that
    /// finds nothing left to write returns only after the first one has
    /// committed, so "saved" always means saved.
    persist_lock: tokio::sync::Mutex<()>,
}

pub(crate) struct Ctl {
    pub token: CancellationToken,
    pub task: Option<JoinHandle<()>>,
}

impl JobRt {
    fn new(data: JobData) -> Arc<JobRt> {
        Arc::new(JobRt {
            id: data.id.clone(),
            data: Mutex::new(data),
            ctl: tokio::sync::Mutex::new(Ctl {
                token: CancellationToken::new(),
                task: None,
            }),
            live: AtomicU64::new(0),
            last_persist: AtomicI64::new(0),
            persist_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Changes the job; it will be written to the database.
    pub fn edit<R>(&self, f: impl FnOnce(&mut JobData) -> R) -> R {
        let mut d = self.data.lock().expect("job poisoned");
        let r = f(&mut d);
        d.dirty = true;
        d.updated_at_ms = now_ms();
        r
    }

    pub fn edit_item<R>(&self, idx: usize, f: impl FnOnce(&mut ItemData) -> R) -> R {
        self.edit(|d| {
            let i = &mut d.items[idx];
            i.dirty = true;
            let was_ended = ended(i.status);
            let r = f(i);
            // An item that ends owes its audit row from this very edit, so
            // no save can commit the end without it (see `store::save`).
            if !was_ended && ended(i.status) {
                i.audit_due = true;
            }
            r
        })
    }

    pub fn view<R>(&self, f: impl FnOnce(&JobData) -> R) -> R {
        f(&self.data.lock().expect("job poisoned"))
    }

    pub fn api(&self) -> TransferJob {
        self.view(|d| d.to_api(self.live.load(Ordering::Relaxed)))
    }

    /// The job stops working on its current item (paused, cancelled, or the
    /// task was stopped): what the file in flight had reached is kept as
    /// that item's `partial`.
    pub fn settle(&self) {
        let live = self.live.swap(0, Ordering::Relaxed);
        self.edit(|d| {
            let Some(cur) = d.current_item.take() else {
                return;
            };
            if let Some(item) = d.items.get_mut(cur)
                && item.is_open()
                && live > 0
            {
                item.partial = live.min(item.bytes_total);
                item.dirty = true;
            }
        });
    }

    pub fn state(&self) -> TransferState {
        self.view(|d| d.state)
    }
}

/// What the tasks share.
pub(crate) struct Engine {
    pub jobs: Mutex<HashMap<String, Arc<JobRt>>>,
    pub slots: Arc<slots::Slots>,
    pub throttle: Arc<relay::Throttle>,
    pub stats: Arc<relay::RelayStats>,
    pub faults: Arc<relay::Faults>,
    loaded: tokio::sync::OnceCell<()>,
    /// Stages may be waiting in `transfer_cleanup`.
    cleanup_due: AtomicBool,
    cleaning: AtomicBool,
}

/// The job runner, held in `AppState::transfer_jobs`.
pub struct TransferJobs {
    config: TransfersConfig,
    engine: Arc<Engine>,
}

fn not_found() -> ErrorBody {
    ErrorBody::new(ErrorCode::NotFound, "no such transfer")
}

fn conflict(message: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::Conflict, message)
}

fn internal(what: &str, e: impl std::fmt::Display) -> ErrorBody {
    tracing::error!("transfers: {what}: {e}");
    ErrorBody::new(ErrorCode::Internal, "internal error")
}

impl TransferJobs {
    pub fn new(config: TransfersConfig) -> Self {
        let engine = Arc::new(Engine {
            slots: slots::Slots::new(config.max_active, config.per_node),
            throttle: Arc::new(relay::Throttle::new(config.max_bytes_per_sec)),
            stats: Arc::new(relay::RelayStats::default()),
            faults: Arc::new(relay::Faults::default()),
            jobs: Mutex::new(HashMap::new()),
            loaded: tokio::sync::OnceCell::new(),
            cleanup_due: AtomicBool::new(false),
            cleaning: AtomicBool::new(false),
        });
        Self { config, engine }
    }

    /// The limits in effect.
    pub fn config(&self) -> &TransfersConfig {
        &self.config
    }

    /// Starts the runner (called once from `crate::start`): resumes the jobs
    /// a previous hub process left unfinished and runs until shutdown.
    pub fn spawn(state: Shared) {
        let engine = state.transfer_jobs.engine.clone();
        tokio::spawn(async move {
            engine.load(&state).await;
            engine.housekeeping(&state).await;
        });
    }

    /// The most bytes the hub has held in transit for transfers at any one
    /// moment since it started (relay buffers between a source agent's POST
    /// and a destination agent's pull). Tests use it to prove that a slow
    /// destination slows the source instead of filling the hub's memory.
    pub fn relay_peak_buffered_bytes(&self) -> u64 {
        self.engine.stats.peak()
    }

    /// Test hook: while set, the destination's pulls read nothing, as if its
    /// disk had stalled. Only with the `test-hooks` feature.
    #[cfg(feature = "test-hooks")]
    pub fn set_destination_reads_blocked(&self, blocked: bool) {
        self.engine.faults.set_blocked(blocked);
    }

    /// Test hook: flips one byte of a file in flight. The next `files` files
    /// that have bytes to relay pass untouched; the one after that is
    /// corrupted (once). Only with the `test-hooks` feature.
    #[cfg(feature = "test-hooks")]
    pub fn corrupt_a_relayed_file_after(&self, files: u32) {
        self.engine.faults.corrupt_after(files);
    }

    /// Test hook: every item waits this long (milliseconds) just before its
    /// source is trashed, so a test can shut the hub down in the middle of
    /// the last steps. Only with the `test-hooks` feature.
    #[cfg(feature = "test-hooks")]
    pub fn set_finish_pause_ms(&self, ms: u64) {
        self.engine.faults.set_finish_pause_ms(ms);
    }

    /// Test hook: files relayed so far (zero-length files have no relay).
    #[cfg(feature = "test-hooks")]
    pub fn relays_started(&self) -> u64 {
        self.engine.faults.started()
    }

    /// Test hook: bytes the hub has taken from source uploads so far.
    #[cfg(feature = "test-hooks")]
    pub fn relay_bytes_taken(&self) -> u64 {
        self.engine.faults.taken()
    }

    /// Creates a job and starts it.
    pub async fn create(&self, state: &Shared, new: NewJob) -> Result<TransferJob, ErrorBody> {
        let engine = &self.engine;
        engine.load(state).await;
        let now = now_ms();
        let items: Vec<ItemData> = new
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| ItemData::new(i, s.clone(), new.conflict, random_token(18)))
            .collect();
        let data = JobData {
            id: random_token(12),
            kind: new.kind,
            source_node_id: new.source.id,
            source_node: new.source.name,
            source_os: new.source.os,
            dest_node_id: new.dest.id,
            dest_node: new.dest.name,
            dest_os: new.dest.os,
            dest_dir: new.dest_dir,
            state: TransferState::Queued,
            phase: None,
            current_item: None,
            waiting_for: None,
            error: None,
            items,
            created_at_ms: now,
            updated_at_ms: now,
            finished_at_ms: None,
            finalized: false,
            dirty: false,
        };
        let row = data.clone();
        state
            .db
            .call(move |c| store::insert_job(c, &row))
            .await
            .map_err(|e| internal("saving a new job", e))?;
        let rt = JobRt::new(data);
        engine
            .jobs
            .lock()
            .expect("jobs poisoned")
            .insert(rt.id.clone(), rt.clone());
        let mut ctl = rt.ctl.lock().await;
        engine.start_task(state, &rt, &mut ctl).await;
        drop(ctl);
        Ok(rt.api())
    }

    /// Unfinished jobs and the newest finished ones, newest first.
    pub async fn list(&self, state: &Shared) -> Vec<TransferJob> {
        self.engine.load(state).await;
        let mut jobs: Vec<TransferJob> = self
            .engine
            .jobs
            .lock()
            .expect("jobs poisoned")
            .values()
            .map(|rt| rt.api())
            .collect();
        jobs.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        let mut finished = 0;
        jobs.retain(|j| match j.state {
            // A failed job still holds its partial copy until the user
            // retries, cancels or removes it: it never drops off the list.
            TransferState::Failed => true,
            s if s.is_finished() => {
                finished += 1;
                finished <= MAX_FINISHED_TRANSFERS
            }
            _ => true,
        });
        jobs
    }

    pub async fn get(&self, state: &Shared, id: &str) -> Result<TransferJob, ErrorBody> {
        Ok(self.engine.find(state, id).await?.api())
    }

    pub async fn cancel(&self, state: &Shared, id: &str) -> Result<TransferJob, ErrorBody> {
        let rt = self.engine.find(state, id).await?;
        let mut ctl = rt.ctl.lock().await;
        self.engine.still_listed(&rt)?;
        match rt.state() {
            TransferState::Done => return Err(conflict("The transfer already finished.")),
            TransferState::Cancelled => return Ok(rt.api()),
            _ => {}
        }
        if !self.engine.cancel_locked(state, &rt, &mut ctl).await {
            // It finished while the task was being stopped.
            return Err(conflict("The transfer already finished."));
        }
        drop(ctl);
        Ok(rt.api())
    }

    pub async fn pause(&self, state: &Shared, id: &str) -> Result<TransferJob, ErrorBody> {
        let rt = self.engine.find(state, id).await?;
        let mut ctl = rt.ctl.lock().await;
        self.engine.still_listed(&rt)?;
        match rt.state() {
            s if s.is_finished() => return Err(conflict("The transfer already finished.")),
            TransferState::Paused => return Ok(rt.api()),
            _ => {}
        }
        Engine::stop_task(&mut ctl).await;
        // The task may have reached its last word while it was stopped
        // (done, failed): a finished job stays what it is.
        if rt.state().is_finished() {
            return Err(conflict("The transfer already finished."));
        }
        rt.settle();
        rt.edit(|d| {
            d.state = TransferState::Paused;
            d.phase = None;
            d.waiting_for = None;
            d.finalized = true;
        });
        self.engine.persist(state, &rt).await;
        drop(ctl);
        Ok(rt.api())
    }

    pub async fn resume(&self, state: &Shared, id: &str) -> Result<TransferJob, ErrorBody> {
        let rt = self.engine.find(state, id).await?;
        let mut ctl = rt.ctl.lock().await;
        self.engine.still_listed(&rt)?;
        if rt.state() != TransferState::Paused {
            return Err(conflict("The transfer isn't paused."));
        }
        rt.edit(|d| {
            d.state = TransferState::Queued;
            d.error = None;
        });
        self.engine.persist(state, &rt).await;
        self.engine.start_task(state, &rt, &mut ctl).await;
        drop(ctl);
        Ok(rt.api())
    }

    pub async fn retry(&self, state: &Shared, id: &str) -> Result<TransferJob, ErrorBody> {
        let rt = self.engine.find(state, id).await?;
        let mut ctl = rt.ctl.lock().await;
        self.engine.still_listed(&rt)?;
        let was = rt.state();
        if !matches!(was, TransferState::Failed | TransferState::Cancelled) {
            return Err(conflict(
                "Only a failed or cancelled transfer can be retried.",
            ));
        }
        Engine::stop_task(&mut ctl).await;
        self.engine.reset_for_retry(state, &rt, was).await;
        self.engine.persist(state, &rt).await;
        self.engine.start_task(state, &rt, &mut ctl).await;
        drop(ctl);
        Ok(rt.api())
    }

    /// Applies the user's answers to conflicts.
    pub async fn resolve(
        &self,
        state: &Shared,
        id: &str,
        answers: &[(String, ConflictMode)],
    ) -> Result<TransferJob, ErrorBody> {
        let rt = self.engine.find(state, id).await?;
        let mut ctl = rt.ctl.lock().await;
        self.engine.still_listed(&rt)?;
        let changed = rt.edit(|d| {
            let mut changed = false;
            for (source, mode) in answers {
                for item in d.items.iter_mut() {
                    if item.status == TransferItemStatus::Conflict && &item.source == source {
                        item.conflict = *mode;
                        item.status = TransferItemStatus::Pending;
                        item.existing = None;
                        item.dirty = true;
                        changed = true;
                    }
                }
            }
            if changed && d.state == TransferState::NeedsAnswer {
                d.state = TransferState::Queued;
            }
            changed
        });
        if changed {
            self.engine.persist(state, &rt).await;
            if rt.state().is_active() {
                self.engine.start_task(state, &rt, &mut ctl).await;
            }
        }
        drop(ctl);
        Ok(rt.api())
    }

    /// Removes a finished job from the list. A failed job is cancelled
    /// first, so its partial data goes too.
    pub async fn delete(&self, state: &Shared, id: &str) -> Result<(), ErrorBody> {
        let rt = self.engine.find(state, id).await?;
        let mut ctl = rt.ctl.lock().await;
        self.engine.still_listed(&rt)?;
        match rt.state() {
            TransferState::Done | TransferState::Cancelled => {}
            TransferState::Failed => {
                self.engine.cancel_locked(state, &rt, &mut ctl).await;
            }
            _ => return Err(conflict("Cancel the transfer before removing it.")),
        }
        self.engine.forget(state, &rt).await;
        Ok(())
    }

    /// Removes every finished job (failed ones are cancelled first).
    pub async fn clear(&self, state: &Shared) -> Result<(), ErrorBody> {
        self.engine.load(state).await;
        let finished: Vec<Arc<JobRt>> = self
            .engine
            .jobs
            .lock()
            .expect("jobs poisoned")
            .values()
            .filter(|rt| rt.state().is_finished())
            .cloned()
            .collect();
        for rt in finished {
            let mut ctl = rt.ctl.lock().await;
            if self.engine.still_listed(&rt).is_err() {
                continue;
            }
            match rt.state() {
                TransferState::Done | TransferState::Cancelled => {}
                TransferState::Failed => {
                    self.engine.cancel_locked(state, &rt, &mut ctl).await;
                }
                _ => continue,
            }
            self.engine.forget(state, &rt).await;
        }
        Ok(())
    }
}

impl Engine {
    async fn find(self: &Arc<Self>, state: &Shared, id: &str) -> Result<Arc<JobRt>, ErrorBody> {
        self.load(state).await;
        self.jobs
            .lock()
            .expect("jobs poisoned")
            .get(id)
            .cloned()
            .ok_or_else(not_found)
    }

    /// Fails with 404 when the job was forgotten (deleted, cleared or pruned)
    /// while the caller waited for its `ctl`: such a job must not be
    /// changed, let alone restarted.
    fn still_listed(&self, rt: &Arc<JobRt>) -> Result<(), ErrorBody> {
        let listed = self
            .jobs
            .lock()
            .expect("jobs poisoned")
            .get(&rt.id)
            .is_some_and(|known| Arc::ptr_eq(known, rt));
        if listed { Ok(()) } else { Err(not_found()) }
    }

    /// Reads the jobs a previous process left, once. A read that fails is
    /// tried again the next time (until then no saved job is visible).
    async fn load(self: &Arc<Self>, state: &Shared) {
        let loaded = self
            .loaded
            .get_or_try_init(|| async {
                let loaded = match state.db.call(store::load_jobs).await {
                    Ok(jobs) => jobs,
                    Err(e) => {
                        tracing::error!("transfers: reading saved jobs failed: {e}");
                        return Err(());
                    }
                };
                if let Ok(rows) = state.db.call(|c| store::cleanup_rows(c)).await
                    && !rows.is_empty()
                {
                    self.cleanup_due.store(true, Ordering::SeqCst);
                }
                for data in loaded {
                    let rt = JobRt::new(data);
                    self.jobs
                        .lock()
                        .expect("jobs poisoned")
                        .insert(rt.id.clone(), rt.clone());
                    // A job that was running is queued again.
                    self.persist(state, &rt).await;
                    if rt.state().is_active() {
                        let mut ctl = rt.ctl.lock().await;
                        self.start_task(state, &rt, &mut ctl).await;
                    }
                }
                Ok(())
            })
            .await;
        let _ = loaded;
    }

    /// Starts the job's task unless one is already going to pick up the work.
    /// The caller holds the job's `ctl`.
    async fn start_task(self: &Arc<Self>, state: &Shared, rt: &Arc<JobRt>, ctl: &mut Ctl) {
        if let Some(task) = ctl.task.take()
            && !task.is_finished()
        {
            if !rt.view(|d| d.finalized) {
                // Still working: it takes new work by itself.
                ctl.task = Some(task);
                return;
            }
            // Deciding its last words; let it finish first.
            let _ = task.await;
        }
        rt.edit(|d| d.finalized = false);
        ctl.token = state.shutdown.child_token();
        let (engine, state, rt, token) =
            (self.clone(), state.clone(), rt.clone(), ctl.token.clone());
        ctl.task = Some(tokio::spawn(runner::run_job(engine, state, rt, token)));
    }

    /// Stops the task and waits for it (the caller holds `ctl`).
    async fn stop_task(ctl: &mut Ctl) {
        ctl.token.cancel();
        if let Some(mut task) = ctl.task.take()
            && tokio::time::timeout(STOP_WAIT, &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }

    /// Writes what changed since the last write.
    pub async fn persist(&self, state: &AppState, rt: &JobRt) {
        let _one_write = rt.persist_lock.lock().await;
        let live = rt.live.load(Ordering::Relaxed);
        let snap = {
            let mut d = rt.data.lock().expect("job poisoned");
            // Whatever the file in flight has got so far is saved with the job.
            if let Some(cur) = d.current_item
                && let Some(item) = d.items.get_mut(cur)
                && item.is_open()
            {
                let partial = live.min(item.bytes_total);
                if item.partial != partial {
                    item.partial = partial;
                    item.dirty = true;
                }
            }
            if !d.dirty && d.items.iter().all(|i| !i.dirty) {
                return;
            }
            store::take_snapshot(&mut d)
        };
        rt.last_persist.store(now_ms(), Ordering::Relaxed);
        let idxs: Vec<usize> = snap.items.iter().map(|i| i.idx).collect();
        let audited: Vec<usize> = snap.audits.iter().map(|(i, _)| *i).collect();
        if let Err(e) = state.db.call(move |c| store::save(c, &snap)).await {
            tracing::debug!("transfers: saving job {} failed: {e}", rt.id);
            let mut d = rt.data.lock().expect("job poisoned");
            d.dirty = true;
            for i in idxs {
                if let Some(item) = d.items.get_mut(i) {
                    item.dirty = true;
                    // Nothing was committed, so the audit row is still owed.
                    item.audit_due |= audited.contains(&i);
                }
            }
        }
    }

    /// Cancels a job (the caller holds `ctl`): stops its task, marks what
    /// isn't done as cancelled and sends the destination what it needs to
    /// remove the partial data, now or when the node is back.
    ///
    /// Returns false (and changes nothing) when the job turned out to be done
    /// while its task was being stopped.
    async fn cancel_locked(
        self: &Arc<Self>,
        state: &Shared,
        rt: &Arc<JobRt>,
        ctl: &mut Ctl,
    ) -> bool {
        Self::stop_task(ctl).await;
        if rt.state() == TransferState::Done {
            return false;
        }
        rt.live.store(0, Ordering::Relaxed);
        let stages = rt.edit(|d| {
            let mut stages = Vec::new();
            for item in d.items.iter_mut() {
                if !matches!(
                    item.status,
                    TransferItemStatus::Done | TransferItemStatus::Skipped
                ) {
                    item.status = TransferItemStatus::Cancelled;
                    item.partial = 0;
                    item.dirty = true;
                    // Written with the item, in one transaction.
                    item.audit_due = true;
                }
                if item.stage_open {
                    stages.push((item.receive_id.clone(), item.target(&d.dest_dir)));
                    item.stage_open = false;
                    item.dirty = true;
                }
            }
            d.state = TransferState::Cancelled;
            d.phase = None;
            d.current_item = None;
            d.waiting_for = None;
            d.error = None;
            d.finalized = true;
            d.finished_at_ms = Some(now_ms());
            stages
        });
        let node = rt.view(|d| d.dest_node_id.clone());
        self.queue_stages(state, &node, stages).await;
        self.persist(state, rt).await;
        self.prune(state).await;
        true
    }

    /// Remembers stages to remove from the destination node (now if it is
    /// online, otherwise when it is back).
    async fn queue_stages(
        self: &Arc<Self>,
        state: &Shared,
        node: &str,
        stages: Vec<(String, String)>,
    ) {
        if stages.is_empty() {
            return;
        }
        let (node, now) = (node.to_string(), now_ms());
        let saved = state
            .db
            .call(move |c| {
                for (rid, path) in &stages {
                    store::add_cleanup(c, rid, &node, path, now)?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = saved {
            tracing::error!("transfers: could not queue the cleanup: {e}");
        }
        self.cleanup_due.store(true, Ordering::SeqCst);
        let (engine, state) = (self.clone(), state.clone());
        tokio::spawn(async move { engine.run_cleanup(&state).await });
    }

    /// Puts failed (or, after a cancel, all unfinished) work back.
    async fn reset_for_retry(&self, state: &Shared, rt: &Arc<JobRt>, was: TransferState) {
        let touched: Vec<(usize, bool)> = rt.edit(|d| {
            let mut touched = Vec::new();
            for item in d.items.iter_mut() {
                let (reset, all) = match item.status {
                    TransferItemStatus::Failed => (true, false),
                    // A cancelled item lost its stage: start it over.
                    TransferItemStatus::Cancelled => (true, true),
                    _ => (false, false),
                };
                if !reset {
                    continue;
                }
                item.status = TransferItemStatus::Pending;
                item.error = None;
                item.failures.clear();
                item.files_failed = 0;
                item.existing = None;
                item.dirty = true;
                if all {
                    item.files_done = 0;
                    item.bytes_done = 0;
                    item.partial = 0;
                    item.dirs_made = false;
                    item.stage_open = false;
                    item.finishing = false;
                    item.dest = None;
                    item.source_kept = None;
                    item.receive_id = random_token(18);
                }
                touched.push((item.idx, all));
            }
            d.state = TransferState::Queued;
            d.phase = None;
            d.error = None;
            d.finished_at_ms = None;
            d.finalized = false;
            touched
        });
        let job = rt.id.clone();
        let result = state
            .db
            .call(move |c| {
                for (idx, all) in touched {
                    store::reset_files(c, &job, idx, all)?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = result {
            tracing::error!("transfers: resetting a job for retry failed: {e}");
        }
        // Counters come from the manifest.
        let _ = was;
        runner::resync_counters(state, rt).await;
    }

    /// Drops a finished job from memory and the database.
    async fn forget(&self, state: &Shared, rt: &Arc<JobRt>) {
        self.jobs.lock().expect("jobs poisoned").remove(&rt.id);
        let id = rt.id.clone();
        if let Err(e) = state.db.call(move |c| store::delete_job(c, &id)).await {
            tracing::error!("transfers: removing a job failed: {e}");
        }
    }

    /// Keeps the number of finished jobs bounded: the ones that finished
    /// longest ago are forgotten, and a failed one first has its partial
    /// copy removed from the destination.
    pub async fn prune(self: &Arc<Self>, state: &Shared) {
        let mut finished: Vec<(i64, String)> = self
            .jobs
            .lock()
            .expect("jobs poisoned")
            .values()
            .filter(|rt| rt.state().is_finished())
            .map(|rt| {
                (
                    rt.view(|d| d.finished_at_ms.unwrap_or(d.created_at_ms)),
                    rt.id.clone(),
                )
            })
            .collect();
        if finished.len() <= KEEP_FINISHED {
            return;
        }
        finished.sort();
        let excess = finished.len() - KEEP_FINISHED;
        for (_, id) in finished.into_iter().take(excess) {
            let rt = self.jobs.lock().expect("jobs poisoned").get(&id).cloned();
            let Some(rt) = rt else { continue };
            // Not while someone is acting on it (a retry, say).
            let Ok(mut ctl) = rt.ctl.try_lock() else {
                continue;
            };
            if rt.state() == TransferState::Failed {
                self.cancel_locked_quietly(state, &rt, &mut ctl).await;
            }
            self.forget(state, &rt).await;
        }
    }

    /// The part of cancelling a failed job that frees the destination: its
    /// stages are queued for removal. (Nobody is told: the job is being
    /// forgotten.)
    async fn cancel_locked_quietly(
        self: &Arc<Self>,
        state: &Shared,
        rt: &Arc<JobRt>,
        _ctl: &mut Ctl,
    ) {
        let (node, stages) = rt.edit(|d| {
            let mut stages = Vec::new();
            for item in d.items.iter_mut().filter(|i| i.stage_open) {
                stages.push((item.receive_id.clone(), item.target(&d.dest_dir)));
                item.stage_open = false;
            }
            (d.dest_node_id.clone(), stages)
        });
        self.queue_stages(state, &node, stages).await;
    }

    /// Removes stages that cancelled jobs left on nodes that were offline.
    ///
    /// `cleanup_due` means "there may be rows this run hasn't seen": it is
    /// set when a stage is queued (and when rows are left that couldn't be
    /// removed yet), and cleared here *before* the rows are read, so a stage
    /// queued while a run is going is never lost: the run goes around again,
    /// or (for a caller that found a run going) the next tick starts one.
    async fn run_cleanup(self: &Arc<Self>, state: &Shared) {
        if self.cleaning.swap(true, Ordering::SeqCst) {
            self.cleanup_due.store(true, Ordering::SeqCst);
            return;
        }
        loop {
            self.cleanup_due.store(false, Ordering::SeqCst);
            let rows = state
                .db
                .call(|c| store::cleanup_rows(c))
                .await
                .unwrap_or_default();
            let mut left = false;
            for (receive_id, node_id, path) in rows {
                if !state.agents.is_online(&node_id) {
                    left = true;
                    continue;
                }
                let abort = WriteRequest::ReceiveAbort {
                    receive_id: receive_id.clone(),
                    path,
                };
                let done = match crate::fileops::write_request(state, &node_id, abort).await {
                    Ok(WriteResponse::Ack) => true,
                    Ok(other) => {
                        tracing::warn!(
                            "transfers: unexpected answer to a stage cleanup: {other:?}"
                        );
                        true
                    }
                    Err(e) if e.code == ErrorCode::NotFound => true,
                    // Nobody will ever be able to remove it: stop asking.
                    Err(e) if classify(&e) == Class::Permanent => {
                        tracing::warn!("transfers: giving up on removing a partial copy: {e}");
                        true
                    }
                    Err(e) => {
                        tracing::debug!(
                            "transfers: removing a partial copy failed, will retry: {e}"
                        );
                        false
                    }
                };
                if done {
                    let rid = receive_id.clone();
                    let _ = state.db.call(move |c| store::remove_cleanup(c, &rid)).await;
                } else {
                    left = true;
                }
            }
            if self.cleanup_due.load(Ordering::SeqCst) {
                // More was queued while this pass ran: read the rows again.
                continue;
            }
            if left {
                self.cleanup_due.store(true, Ordering::SeqCst);
            }
            break;
        }
        self.cleaning.store(false, Ordering::SeqCst);
    }

    /// Once a second: saves progress, and removes stages once their node is
    /// back.
    async fn housekeeping(self: &Arc<Self>, state: &Shared) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = state.shutdown.cancelled() => return,
                _ = tick.tick() => {}
            }
            let running: Vec<Arc<JobRt>> = self
                .jobs
                .lock()
                .expect("jobs poisoned")
                .values()
                .filter(|rt| rt.state() == TransferState::Running)
                .cloned()
                .collect();
            let now = now_ms();
            for rt in running {
                if now - rt.last_persist.load(Ordering::Relaxed) >= PERSIST_EVERY_MS {
                    self.persist(state, &rt).await;
                }
            }
            // A write that failed leaves the job dirty (a finished job
            // included, with the audit rows it still owes): try again.
            let owing: Vec<Arc<JobRt>> = self
                .jobs
                .lock()
                .expect("jobs poisoned")
                .values()
                .filter(|rt| rt.state() != TransferState::Running && rt.view(|d| d.dirty))
                .cloned()
                .collect();
            for rt in owing {
                self.persist(state, &rt).await;
            }
            if self.cleanup_due.load(Ordering::SeqCst) && !self.cleaning.load(Ordering::Relaxed) {
                let (engine, state) = (self.clone(), state.clone());
                tokio::spawn(async move { engine.run_cleanup(&state).await });
            }
        }
    }
}

/// An item status that ends the item's run (each end gets one audit row; a
/// conflict waits for an answer and isn't one).
fn ended(status: TransferItemStatus) -> bool {
    matches!(
        status,
        TransferItemStatus::Done
            | TransferItemStatus::Skipped
            | TransferItemStatus::Failed
            | TransferItemStatus::Cancelled
    )
}
