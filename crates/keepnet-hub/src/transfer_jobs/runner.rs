//! The task that works on one job: scan the sources, then each item in
//! turn (open the stage on the destination, copy the files, finish, trash
//! the source for moves). Everything is raced against the job's token so
//! pause, cancel and shutdown stop it quickly.

use super::errors::{self, Class, MAX_FILE_FAILURES, classify};
use super::model::*;
use super::{Engine, JobRt, store};
use crate::fileops::write_request;
use crate::state::{AppState, Shared};
use crate::util::now_ms;
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::api::{
    TransferFileError, TransferItemStatus, TransferKind, TransferPhase, TransferState,
};
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, names};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The task was stopped (pause, cancel or shutdown); whoever stopped it
/// has set the job's state.
#[derive(Debug)]
pub(super) struct Stopped;
pub(super) type Flow<T> = Result<T, Stopped>;

/// How long to wait before asking again after a node dropped.
const OFFLINE_RECHECK: Duration = Duration::from_millis(500);
/// Files fetched from the manifest at a time.
const PAGE: usize = 64;

pub(super) async fn run_job(
    engine: Arc<Engine>,
    state: Shared,
    rt: Arc<JobRt>,
    token: CancellationToken,
) {
    let run = Run::new(engine, state, rt, token);
    // `Stopped` needs no handling here: whoever stopped the task decided
    // the job's state (a shutdown leaves it as it is; it resumes at the
    // next start).
    if run.execute().await.is_err() {
        run.rt.settle();
        if !run.state.shutdown.is_cancelled() {
            run.persist().await;
        }
    }
}

pub(super) struct Run {
    pub engine: Arc<Engine>,
    pub state: Shared,
    pub rt: Arc<JobRt>,
    pub token: CancellationToken,
    pub id: String,
    pub kind: TransferKind,
    pub src_id: String,
    pub src_name: String,
    pub dst_id: String,
    pub dst_name: String,
    pub dest_dir: String,
    dest_windows: bool,
    /// Both nodes keep Unix permission bits.
    pub keep_modes: bool,
    had_slot: AtomicBool,
}

fn offline_error(name: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::NodeOffline, format!("{name} is offline."))
}

fn unexpected(what: &str, got: impl std::fmt::Debug) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Internal,
        format!("unexpected answer to {what}: {got:?}"),
    )
}

/// What a scan of one item found.
struct Scanned {
    kind: EntryKind,
    size: u64,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
    bytes_total: u64,
    files_total: u64,
    files_failed: u64,
    left_out: u64,
    failures: Vec<TransferFileError>,
    /// The item itself is a link.
    link: bool,
}

enum Open {
    /// The stage is there; a file stage already holds this many bytes.
    Ready(u64),
    Conflict(keepnet_proto::FileEntry),
    Skipped(keepnet_proto::FileEntry),
}

pub(super) enum FileOutcome {
    Done,
    Failed,
    ItemFailed(ErrorBody),
}

impl Run {
    fn new(engine: Arc<Engine>, state: Shared, rt: Arc<JobRt>, token: CancellationToken) -> Run {
        let (id, kind, src_id, src_name, src_os, dst_id, dst_name, dst_os, dest_dir) =
            rt.view(|d| {
                (
                    d.id.clone(),
                    d.kind,
                    d.source_node_id.clone(),
                    d.source_node.clone(),
                    d.source_os.clone(),
                    d.dest_node_id.clone(),
                    d.dest_node.clone(),
                    d.dest_os.clone(),
                    d.dest_dir.clone(),
                )
            });
        Run {
            engine,
            state,
            rt,
            token,
            id,
            kind,
            src_id,
            src_name,
            dst_id,
            dst_name,
            dest_dir,
            dest_windows: dst_os == "windows",
            keep_modes: src_os != "windows" && dst_os != "windows",
            had_slot: AtomicBool::new(false),
        }
    }

    pub async fn persist(&self) {
        self.engine.persist(&self.state, &self.rt).await;
    }

    // --- plumbing -----------------------------------------------------------

    /// Runs `fut` until the job is stopped.
    pub async fn guard<T>(&self, fut: impl Future<Output = T>) -> Flow<T> {
        tokio::select! {
            biased;
            _ = self.token.cancelled() => Err(Stopped),
            v = fut => Ok(v),
        }
    }

    pub async fn sleep(&self, d: Duration) -> Flow<()> {
        self.guard(tokio::time::sleep(d)).await
    }

    /// True once the hub has begun a clean shutdown.
    pub fn draining(&self) -> bool {
        self.state.draining.is_cancelled()
    }

    /// Stops the task at a safe point when the hub is shutting down.
    pub fn stop_if_draining(&self) -> Flow<()> {
        if self.draining() {
            Err(Stopped)
        } else {
            Ok(())
        }
    }

    pub fn set_phase(&self, phase: Option<TransferPhase>) {
        self.rt.edit(|d| d.phase = phase);
    }

    pub fn note_error(&self, e: &ErrorBody) {
        self.rt.edit(|d| d.error = Some(e.clone()));
    }

    fn clear_error(&self) {
        if self.rt.view(|d| d.error.is_some()) {
            self.rt.edit(|d| d.error = None);
        }
    }

    pub fn item(&self, idx: usize) -> ItemData {
        self.rt.view(|d| d.items[idx].clone())
    }

    /// Waits while a node the job needs is offline (state `waiting_node`).
    pub async fn ensure_nodes(&self) -> Flow<()> {
        let mut changes = self.state.agents.subscribe();
        loop {
            if self.token.is_cancelled() {
                return Err(Stopped);
            }
            let offline = [
                (&self.src_id, &self.src_name),
                (&self.dst_id, &self.dst_name),
            ]
            .into_iter()
            .find(|(id, _)| !self.state.agents.is_online(id));
            if offline.is_some() && self.draining() {
                // Nobody waits for a node while the hub is going down: the
                // job resumes at the next start.
                return Err(Stopped);
            }
            let Some((id, name)) = offline else {
                let back = self.rt.edit(|d| {
                    let was = d.state == TransferState::WaitingNode;
                    if was {
                        d.state = TransferState::Running;
                        d.waiting_for = None;
                    }
                    was
                });
                if back {
                    self.persist().await;
                }
                return Ok(());
            };
            let first = self.rt.edit(|d| {
                let first = d.state != TransferState::WaitingNode;
                d.state = TransferState::WaitingNode;
                d.waiting_for = Some(name.clone());
                d.phase = None;
                first
            });
            if first {
                self.persist().await;
            }
            // A node that was removed will never come back.
            let nid = id.clone();
            if let Ok(false) = self
                .state
                .db
                .call(move |c| store::node_usable(c, &nid))
                .await
            {
                self.fail_everything(ErrorBody::new(
                    ErrorCode::NodeNotFound,
                    format!("{name} was removed."),
                ))
                .await;
                return Err(Stopped);
            }
            tokio::select! {
                _ = self.token.cancelled() => return Err(Stopped),
                _ = changes.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }

    /// Ends the job as failed because a node is gone for good.
    async fn fail_everything(&self, error: ErrorBody) {
        self.rt.edit(|d| {
            for item in d.items.iter_mut().filter(|i| i.is_open()) {
                item.status = TransferItemStatus::Failed;
                item.error = Some(error.clone());
                item.dirty = true;
                item.audit_due = true;
            }
            finalize(d);
        });
        self.persist().await;
        self.engine.prune(&self.state).await;
    }

    /// Runs `f` until it succeeds, waiting for offline nodes and retrying
    /// transient errors with backoff. `Ok(Err(e))` is an error that retrying
    /// won't fix (or the same one too many times).
    pub async fn retry<T, Fut>(&self, mut f: impl FnMut() -> Fut) -> Flow<Result<T, ErrorBody>>
    where
        Fut: Future<Output = Result<T, ErrorBody>>,
    {
        let mut failures = 0usize;
        loop {
            self.ensure_nodes().await?;
            match self.guard(f()).await? {
                Ok(v) => {
                    self.clear_error();
                    return Ok(Ok(v));
                }
                Err(e) if self.draining() && classify(&e) != Class::Permanent => {
                    // A step that has to be tried again isn't waited for
                    // during a shutdown; the next start does it.
                    return Err(Stopped);
                }
                Err(e) => match classify(&e) {
                    Class::Offline => {
                        self.note_error(&e);
                        self.sleep(OFFLINE_RECHECK).await?;
                    }
                    Class::Transient => {
                        failures += 1;
                        if failures >= MAX_FILE_FAILURES {
                            return Ok(Err(e));
                        }
                        self.note_error(&e);
                        self.sleep(errors::backoff(failures)).await?;
                    }
                    Class::Permanent => return Ok(Err(e)),
                },
            }
        }
    }

    /// One write request to a node.
    pub async fn write(
        &self,
        node_id: &str,
        req: WriteRequest,
    ) -> Result<WriteResponse, ErrorBody> {
        write_request(&self.state, node_id, req).await
    }

    /// A stream slot. Before a job has streamed anything it shows as queued
    /// while it waits.
    pub async fn acquire_slot(&self) -> Flow<super::slots::SlotGuard> {
        let slots = self.engine.slots.clone();
        if let Some(g) = slots.try_acquire(&self.src_id, &self.dst_id) {
            self.had_slot.store(true, Ordering::Relaxed);
            return Ok(g);
        }
        let first = !self.had_slot.load(Ordering::Relaxed);
        if first {
            self.rt.edit(|d| {
                d.state = TransferState::Queued;
                d.phase = None;
            });
            self.persist().await;
        }
        let guard = self
            .guard(slots.acquire(&self.src_id, &self.dst_id))
            .await?;
        self.had_slot.store(true, Ordering::Relaxed);
        if first {
            self.rt.edit(|d| d.state = TransferState::Running);
            self.persist().await;
        }
        Ok(guard)
    }

    // --- the job ------------------------------------------------------------

    pub async fn execute(&self) -> Flow<()> {
        self.rt.edit(|d| {
            d.state = TransferState::Running;
            d.phase = None;
            d.waiting_for = None;
            d.error = None;
            d.finished_at_ms = None;
        });
        self.persist().await;
        self.ensure_nodes().await?;
        self.scan_all().await?;
        loop {
            let next = self.rt.edit(|d| {
                let next = d.next_open_item();
                if next.is_none() {
                    finalize(d);
                }
                next
            });
            let Some(idx) = next else { break };
            // A shutdown has begun: take no new item (what is under way
            // finishes; the rest resumes at the next start).
            self.stop_if_draining()?;
            self.process_item(idx).await?;
        }
        self.rt.live.store(0, Ordering::Relaxed);
        self.persist().await;
        if self.rt.state().is_finished() {
            self.engine.prune(&self.state).await;
        }
        Ok(())
    }

    // --- scanning -----------------------------------------------------------

    async fn scan_all(&self) -> Flow<()> {
        let todo: Vec<usize> = self.rt.view(|d| {
            d.items
                .iter()
                .filter(|i| i.is_open() && !i.scanned)
                .map(|i| i.idx)
                .collect()
        });
        if todo.is_empty() {
            return Ok(());
        }
        self.set_phase(Some(TransferPhase::Scanning));
        for idx in todo {
            self.scan_item(idx).await?;
        }
        Ok(())
    }

    async fn scan_item(&self, idx: usize) -> Flow<()> {
        let item = self.item(idx);
        self.rt.edit(|d| d.current_item = Some(idx));
        let found = self.retry(|| self.scan_once(idx, &item.source)).await?;
        match found {
            Ok(s) if s.link => {
                let e = ErrorBody::new(
                    ErrorCode::InvalidRequest,
                    format!(
                        "“{}” is a link; links aren't copied between nodes.",
                        item.name
                    ),
                );
                self.fail_item(idx, e).await?;
            }
            Ok(s) => {
                self.rt.edit_item(idx, |i| {
                    i.kind = s.kind;
                    i.size = s.size;
                    i.mtime_ms = s.mtime_ms;
                    i.mode = s.mode;
                    i.bytes_total = s.bytes_total;
                    i.files_total = s.files_total;
                    i.files_failed = s.files_failed;
                    i.left_out = s.left_out;
                    i.failures = s.failures;
                    i.scanned = true;
                });
                self.persist().await;
            }
            Err(e) => self.fail_item(idx, e).await?,
        }
        Ok(())
    }

    /// Walks the item on the source and writes its manifest.
    async fn scan_once(&self, idx: usize, source: &str) -> Result<Scanned, ErrorBody> {
        let handle = self
            .state
            .agents
            .get(&self.src_id)
            .ok_or_else(|| offline_error(&self.src_name))?;
        let (job, db) = (self.id.clone(), self.state.db.clone());
        {
            let job = job.clone();
            db.call(move |c| store::clear_manifest(c, &job, idx))
                .await
                .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
        }
        let mut stream = handle.request_stream(AgentRequest::Tree {
            path: source.to_string(),
        })?;
        let mut out = Scanned {
            kind: EntryKind::File,
            size: 0,
            mtime_ms: None,
            mode: None,
            bytes_total: 0,
            files_total: 0,
            files_failed: 0,
            left_out: 0,
            failures: Vec::new(),
            link: false,
        };
        let mut seq = 0i64;
        let mut seen_top = false;
        // Folders that can't be copied; everything below them can't either.
        let mut failed_dirs: Vec<String> = Vec::new();
        loop {
            let (resp, more) = stream.next().await?;
            let AgentResponse::Tree { entries } = resp else {
                return Err(unexpected("a folder walk", resp));
            };
            let mut batch = Vec::with_capacity(entries.len());
            for e in entries {
                if e.rel.is_empty() {
                    seen_top = true;
                    if e.is_symlink || !matches!(e.kind, EntryKind::File | EntryKind::Dir) {
                        out.link = true;
                        return Ok(out);
                    }
                    if let Some(err) = e.error {
                        return Err(err);
                    }
                    out.kind = e.kind;
                    out.size = e.size;
                    out.mtime_ms = e.mtime_ms;
                    out.mode = e.mode;
                } else if e.is_symlink || !matches!(e.kind, EntryKind::File | EntryKind::Dir) {
                    out.left_out += 1;
                    continue;
                }
                let mut failed = e.error.clone();
                if failed.is_none() && !e.rel.is_empty() {
                    if failed_dirs.iter().any(|p| e.rel.starts_with(p.as_str())) {
                        failed = Some(ErrorBody::new(
                            ErrorCode::InvalidRequest,
                            format!("“{}” is in a folder that can't be copied.", e.rel),
                        ));
                    } else if let Some(bad) = e
                        .rel
                        .split('/')
                        .find_map(|s| names::validate_name(s, self.dest_windows).err())
                    {
                        failed = Some(ErrorBody::new(
                            ErrorCode::InvalidRequest,
                            format!("“{}” can't be copied to {}. {bad}", e.rel, self.dst_name),
                        ));
                    }
                }
                if let (Some(_), EntryKind::Dir, false) = (&failed, e.kind, e.rel.is_empty()) {
                    failed_dirs.push(format!("{}/", e.rel));
                }
                if e.kind == EntryKind::File {
                    out.bytes_total += e.size;
                    out.files_total += 1;
                } else if failed.is_some() {
                    // A folder that can't be copied counts as a failed file.
                    out.files_total += 1;
                }
                if let Some(err) = &failed {
                    out.files_failed += 1;
                    if out.failures.len() < keepnet_proto::api::MAX_ITEM_FAILURES {
                        out.failures.push(TransferFileError {
                            rel: e.rel.clone(),
                            error: err.clone(),
                        });
                    }
                }
                batch.push(store::NewEntry {
                    rel: e.rel,
                    kind: e.kind,
                    size: e.size,
                    mtime_ms: e.mtime_ms,
                    mode: e.mode,
                    failed,
                });
            }
            if !batch.is_empty() {
                let (job, first) = (job.clone(), seq);
                seq += batch.len() as i64;
                db.call(move |c| store::insert_entries(c, &job, idx, first, &batch))
                    .await
                    .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
            }
            if !more {
                break;
            }
        }
        if !seen_top {
            return Err(unexpected("a folder walk", "no entry for the item itself"));
        }
        Ok(out)
    }

    // --- one item -----------------------------------------------------------

    async fn process_item(&self, idx: usize) -> Flow<()> {
        let mut item = self.item(idx);
        let target = item.target(&self.dest_dir);
        self.rt.live.store(0, Ordering::Relaxed);
        self.rt.edit(|d| {
            d.current_item = Some(idx);
            d.phase = Some(TransferPhase::Scanning);
            let i = &mut d.items[idx];
            i.status = TransferItemStatus::Running;
            i.dirty = true;
        });

        // The copy is already in place (the destination's answer was saved
        // before a pause, a crash or a restart): only a move's last step is
        // left. The stage must not be opened again: it is gone, and a new
        // one would collide with the copy (or replace it with nothing).
        if item.dest.is_some() {
            let Some(_work) = self.state.work.enter() else {
                return Err(Stopped);
            };
            return self.complete_item(idx, &item).await;
        }
        // An item whose finish was sent but not answered (and saved) skips
        // the copying: its files were all verified, and the stage may
        // already be in place; the destination answers a repeated finish
        // with the copy it made.
        if !item.finishing && !self.copy_item(idx, &mut item, &target).await? {
            return Ok(());
        }
        self.finish_item(idx, &target).await
    }

    /// Opens the stage and copies every file that isn't verified yet.
    /// Returns false when the item ended (or must wait for an answer)
    /// instead of being ready to finish.
    async fn copy_item(&self, idx: usize, item: &mut ItemData, target: &str) -> Flow<bool> {
        // A stage left by an earlier answer isn't wanted when the user now
        // says "skip".
        if item.conflict == keepnet_proto::api::ConflictMode::Skip && item.stage_open {
            let abort = WriteRequest::ReceiveAbort {
                receive_id: item.receive_id.clone(),
                path: target.to_string(),
            };
            match self
                .retry(|| self.write(&self.dst_id, abort.clone()))
                .await?
            {
                Ok(_) => {}
                Err(e) if e.code == ErrorCode::NotFound => {}
                Err(e) => {
                    self.fail_item(idx, e).await?;
                    return Ok(false);
                }
            }
            self.rt.edit_item(idx, |i| {
                i.stage_open = false;
                i.dirs_made = false;
            });
        }

        // The stage may exist from here on; record that before asking. A
        // stage this hub never opened (or removed) holds none of the files
        // the manifest may call done.
        let fresh = !self.item(idx).stage_open;
        if fresh {
            self.rt.edit_item(idx, |i| i.stage_open = true);
        }
        self.persist().await;
        let opened = self.retry(|| self.open_stage(item, target)).await?;
        let offset = match opened {
            Ok(Open::Ready(offset)) => offset,
            Ok(Open::Conflict(existing)) => {
                self.rt.edit_item(idx, |i| {
                    i.status = TransferItemStatus::Conflict;
                    i.existing = Some(existing);
                });
                self.persist().await;
                return Ok(false);
            }
            Ok(Open::Skipped(existing)) => {
                self.rt.edit_item(idx, |i| {
                    i.status = TransferItemStatus::Skipped;
                    i.existing = Some(existing);
                    i.stage_open = false;
                });
                self.end_item(idx).await;
                return Ok(false);
            }
            Err(e) => {
                self.fail_item(idx, e).await?;
                return Ok(false);
            }
        };
        self.rt.edit_item(idx, |i| i.existing = None);
        if let Err(e) = self
            .verify_done_files(idx, item, target, fresh, offset)
            .await?
        {
            self.fail_item(idx, e).await?;
            return Ok(false);
        }
        *item = self.item(idx);

        // Folders of the stage.
        if item.kind == EntryKind::Dir && !item.dirs_made {
            if let Err(e) = self.make_dirs(idx, item, target).await? {
                self.fail_item(idx, e).await?;
                return Ok(false);
            }
            self.rt.edit_item(idx, |i| i.dirs_made = true);
            self.persist().await;
        }

        // The files.
        let mut cursor = -1i64;
        loop {
            let job = self.id.clone();
            let page = self
                .state
                .db
                .call(move |c| store::pending_files(c, &job, idx, cursor, PAGE))
                .await;
            let page = match page {
                Ok(p) => p,
                Err(e) => {
                    let e = ErrorBody::new(ErrorCode::Internal, e.to_string());
                    self.fail_item(idx, e).await?;
                    return Ok(false);
                }
            };
            if page.is_empty() {
                break;
            }
            for file in page {
                self.stop_if_draining()?;
                cursor = file.seq;
                // The item may have changed (size after a stale restart).
                *item = self.item(idx);
                match self.copy_file(idx, item, file).await? {
                    FileOutcome::Done | FileOutcome::Failed => {}
                    FileOutcome::ItemFailed(e) => {
                        self.fail_item(idx, e).await?;
                        return Ok(false);
                    }
                }
            }
        }

        // Counters come from the manifest, which is the truth.
        let (job, id) = (self.id.clone(), idx);
        let tally = self
            .state
            .db
            .call(move |c| {
                let t = store::tally(c, &job, id)?;
                let failed =
                    store::failed_files(c, &job, id, keepnet_proto::api::MAX_ITEM_FAILURES)?;
                Ok((t, failed))
            })
            .await;
        let ((done_bytes, files_done, files_failed), failed) = match tally {
            Ok(t) => t,
            Err(e) => {
                let e = ErrorBody::new(ErrorCode::Internal, e.to_string());
                self.fail_item(idx, e).await?;
                return Ok(false);
            }
        };
        self.rt.edit_item(idx, |i| {
            i.bytes_done = done_bytes;
            i.files_done = files_done;
            i.files_failed = files_failed;
            if i.kind == EntryKind::Dir {
                i.failures = failed
                    .iter()
                    .map(|f| TransferFileError {
                        rel: f.rel.clone(),
                        error: f
                            .error
                            .clone()
                            .unwrap_or_else(|| ErrorBody::new(ErrorCode::Io, "couldn't be copied")),
                    })
                    .collect();
            }
        });
        self.rt.live.store(0, Ordering::Relaxed);
        if files_failed > 0 {
            let first = failed.first().and_then(|f| f.error.clone());
            let e = if item.kind == EntryKind::File {
                first.unwrap_or_else(|| ErrorBody::new(ErrorCode::Io, "couldn't be copied"))
            } else {
                ErrorBody::new(
                    first.as_ref().map(|e| e.code).unwrap_or(ErrorCode::Io),
                    if files_failed == 1 {
                        "1 file couldn't be copied.".to_string()
                    } else {
                        format!("{files_failed} files couldn't be copied.")
                    },
                )
            };
            self.fail_item(idx, e).await?;
            return Ok(false);
        }

        // Folder times, deepest first (a folder's time changes whenever
        // something is created in it).
        if item.kind == EntryKind::Dir
            && let Err(e) = self.set_dir_times(idx, item, target).await?
        {
            tracing::debug!("transfers: setting folder times failed: {e}");
        }
        Ok(true)
    }

    /// Makes sure the manifest doesn't call a file done that the stage on
    /// the destination doesn't hold (a stage this hub opens afresh, or one
    /// that vanished since): such rows go back to pending, so the files are
    /// copied again instead of a finish failing on missing bytes.
    async fn verify_done_files(
        &self,
        idx: usize,
        item: &ItemData,
        target: &str,
        fresh: bool,
        offset: u64,
    ) -> Flow<Result<(), ErrorBody>> {
        let job = self.id.clone();
        let last = self
            .state
            .db
            .call(move |c| store::last_done_file(c, &job, idx))
            .await;
        let last = match last {
            Ok(Some(last)) => last,
            Ok(None) => {
                // Nothing verified to check the stage by: a folder stage that
                // vanished comes back empty from `ReceiveOpen`, so make its
                // folders again (`ReceiveMkdir` takes existing ones in stride).
                if item.kind == EntryKind::Dir && item.dirs_made {
                    self.rt.edit_item(idx, |i| i.dirs_made = false);
                }
                return Ok(Ok(()));
            }
            Err(e) => return Ok(Err(ErrorBody::new(ErrorCode::Internal, e.to_string()))),
        };
        let holds = if fresh {
            false
        } else if item.kind == EntryKind::File {
            // `ReceiveOpen` told us how much the stage file holds.
            offset == last.size
        } else {
            // A folder: ask for the file that was verified last.
            match self
                .retry(|| self.stage_file_len(item, target, &last.rel))
                .await?
            {
                Ok(len) => len == Some(last.size),
                Err(e) => return Ok(Err(e)),
            }
        };
        if holds {
            return Ok(Ok(()));
        }
        tracing::info!(
            "transfers: {} no longer holds what was copied of “{}”; copying it again",
            self.dst_name,
            item.name
        );
        Ok(self.reset_copied_files(idx).await)
    }

    /// Puts every file of the item back to pending (the stage doesn't hold
    /// them).
    async fn reset_copied_files(&self, idx: usize) -> Result<(), ErrorBody> {
        let job = self.id.clone();
        self.state
            .db
            .call(move |c| store::reset_files(c, &job, idx, true))
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
        self.rt.edit_item(idx, |i| {
            i.bytes_done = 0;
            i.files_done = 0;
            i.partial = 0;
            i.dirs_made = false;
        });
        Ok(())
    }

    /// The length of a file of the stage; `None` when there is no such file.
    async fn stage_file_len(
        &self,
        item: &ItemData,
        target: &str,
        rel: &str,
    ) -> Result<Option<u64>, ErrorBody> {
        let req = WriteRequest::ReceiveStatus {
            receive_id: item.receive_id.clone(),
            path: target.to_string(),
            rel: rel.to_string(),
        };
        match self.write(&self.dst_id, req).await {
            Ok(WriteResponse::ReceiveState { offset }) => Ok(Some(offset)),
            Ok(other) => Err(unexpected("a status request", other)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Moves the stage into place. The intent is saved before the request
    /// goes out and the answer right after it comes back, so that whatever
    /// happens in between (a crash, a pause, a lost reply) the next pass
    /// knows what it has to do.
    async fn finish_item(&self, idx: usize, target: &str) -> Flow<()> {
        // From here to the audit row a shutdown waits for the item (see
        // `work`), unless it has begun already.
        let Some(_work) = self.state.work.enter() else {
            return Err(Stopped);
        };
        self.set_phase(Some(TransferPhase::Finishing));
        self.rt.edit_item(idx, |i| i.finishing = true);
        self.persist().await;
        let item = self.item(idx);
        let finish = self.retry(|| self.finish_stage(&item, target)).await?;
        let entry = match finish {
            Ok(Finish::Done(entry)) => entry,
            Ok(Finish::Conflict(existing)) => {
                self.rt.edit_item(idx, |i| {
                    i.status = TransferItemStatus::Conflict;
                    i.existing = Some(existing);
                    i.finishing = false;
                });
                self.persist().await;
                return Ok(());
            }
            Ok(Finish::Skipped(existing)) => {
                self.rt.edit_item(idx, |i| {
                    i.status = TransferItemStatus::Skipped;
                    i.existing = Some(existing);
                    i.stage_open = false;
                    i.finishing = false;
                });
                self.end_item(idx).await;
                return Ok(());
            }
            Err(e) if e.code == ErrorCode::NotFound => {
                // The stage is gone and no finished copy was found: what was
                // copied is lost. Start the item over on the next retry.
                let _ = self.reset_copied_files(idx).await;
                self.rt.edit_item(idx, |i| i.finishing = false);
                let e = ErrorBody::new(
                    ErrorCode::NotFound,
                    format!(
                        "The partial copy of “{}” disappeared from {} before it was finished. \
                         Retry to copy it again.",
                        item.name, self.dst_name
                    ),
                );
                return self.fail_item(idx, e).await;
            }
            Err(e) => return self.fail_item(idx, e).await,
        };
        self.rt.edit_item(idx, |i| {
            i.stage_open = false;
            i.finishing = false;
            i.dest = Some(entry.path.clone());
            i.error = None;
        });
        // One write for the answer: from here on the item is never opened
        // again.
        self.persist().await;
        self.complete_item(idx, &item).await
    }

    /// The last step of an item whose copy is in place: a move trashes the
    /// source (but only a source that is still what was copied).
    async fn complete_item(&self, idx: usize, item: &ItemData) -> Flow<()> {
        let kept = if self.kind == TransferKind::Move {
            self.set_phase(Some(TransferPhase::Trashing));
            self.engine.faults.finish_pause().await;
            self.finish_move(idx, item).await?
        } else {
            None
        };
        self.rt.edit_item(idx, |i| {
            i.status = TransferItemStatus::Done;
            i.source_kept = kept;
            i.bytes_done = i.bytes_total;
            i.finishing = false;
        });
        self.end_item(idx).await;
        Ok(())
    }

    async fn open_stage(&self, item: &ItemData, target: &str) -> Result<Open, ErrorBody> {
        let req = WriteRequest::ReceiveOpen {
            receive_id: item.receive_id.clone(),
            path: target.to_string(),
            kind: item.kind,
            size: if item.kind == EntryKind::File {
                item.size
            } else {
                0
            },
            conflict: item.conflict,
        };
        match self.write(&self.dst_id, req).await? {
            WriteResponse::ReceiveState { offset } => Ok(Open::Ready(offset)),
            WriteResponse::Conflict { existing } => Ok(Open::Conflict(existing)),
            WriteResponse::Skipped { existing } => Ok(Open::Skipped(existing)),
            other => Err(unexpected("opening a copy", other)),
        }
    }

    /// Creates the stage's folders, in manifest order.
    async fn make_dirs(
        &self,
        idx: usize,
        item: &ItemData,
        target: &str,
    ) -> Flow<Result<(), ErrorBody>> {
        let mut cursor = None;
        loop {
            let (job, c0) = (self.id.clone(), cursor);
            let page = self
                .state
                .db
                .call(move |c| store::dirs_page(c, &job, idx, c0, false, 500))
                .await;
            let page = match page {
                Ok(p) => p,
                Err(e) => return Ok(Err(ErrorBody::new(ErrorCode::Internal, e.to_string()))),
            };
            let Some(last) = page.last() else {
                return Ok(Ok(()));
            };
            cursor = Some(last.seq);
            for dir in page {
                let req = WriteRequest::ReceiveMkdir {
                    receive_id: item.receive_id.clone(),
                    path: target.to_string(),
                    rel: dir.rel,
                };
                if let Err(e) = self.retry(|| self.write(&self.dst_id, req.clone())).await? {
                    return Ok(Err(e));
                }
            }
        }
    }

    async fn set_dir_times(
        &self,
        idx: usize,
        item: &ItemData,
        target: &str,
    ) -> Flow<Result<(), ErrorBody>> {
        let mut cursor = None;
        loop {
            let (job, c0) = (self.id.clone(), cursor);
            let page = self
                .state
                .db
                .call(move |c| store::dirs_page(c, &job, idx, c0, true, 500))
                .await;
            let page = match page {
                Ok(p) => p,
                Err(e) => return Ok(Err(ErrorBody::new(ErrorCode::Internal, e.to_string()))),
            };
            let Some(last) = page.last() else {
                return Ok(Ok(()));
            };
            cursor = Some(last.seq);
            for dir in page {
                let req = WriteRequest::ReceiveMeta {
                    receive_id: item.receive_id.clone(),
                    path: target.to_string(),
                    rel: dir.rel,
                    mtime_ms: dir.mtime_ms,
                    mode: if self.keep_modes { dir.mode } else { None },
                };
                if let Err(e) = self.retry(|| self.write(&self.dst_id, req.clone())).await? {
                    return Ok(Err(e));
                }
            }
        }
    }

    async fn finish_stage(&self, item: &ItemData, target: &str) -> Result<Finish, ErrorBody> {
        let req = WriteRequest::ReceiveFinish {
            receive_id: item.receive_id.clone(),
            path: target.to_string(),
            size: if item.kind == EntryKind::File {
                item.size
            } else {
                0
            },
            mtime_ms: item.mtime_ms,
            mode: if self.keep_modes { item.mode } else { None },
            conflict: item.conflict,
        };
        match self.write(&self.dst_id, req).await? {
            WriteResponse::Done { entry } => Ok(Finish::Done(entry)),
            WriteResponse::Conflict { existing } => Ok(Finish::Conflict(existing)),
            WriteResponse::Skipped { existing } => Ok(Finish::Skipped(existing)),
            other => Err(unexpected("finishing a copy", other)),
        }
    }

    // --- ending an item -----------------------------------------------------

    /// The item can't go on: it failed (the stage stays for a retry).
    pub async fn fail_item(&self, idx: usize, error: ErrorBody) -> Flow<()> {
        self.rt.edit_item(idx, |i| {
            i.status = TransferItemStatus::Failed;
            i.error = Some(error);
            i.partial = 0;
        });
        self.rt.live.store(0, Ordering::Relaxed);
        self.end_item(idx).await;
        Ok(())
    }

    /// Saves an item that reached its end. Its audit row is written by the
    /// same database transaction (see `store::save`), so a crash can't leave
    /// the item ended without the row, nor make a replay write it twice.
    async fn end_item(&self, idx: usize) {
        self.rt.edit_item(idx, |i| i.audit_due = true);
        self.persist().await;
    }

    // --- moves ----------------------------------------------------------------

    /// Trashes the source of a copied item. `None` when it went to the
    /// trash; otherwise why it stayed.
    async fn finish_move(&self, idx: usize, item: &ItemData) -> Flow<Option<ErrorBody>> {
        if item.left_out > 0 {
            return Ok(Some(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!(
                    "{} inside “{}” weren't copied, so it stayed on {}.",
                    if item.left_out == 1 {
                        "1 link or special file".to_string()
                    } else {
                        format!("{} links or special files", item.left_out)
                    },
                    item.name,
                    self.src_name
                ),
            )));
        }
        match self.retry(|| self.source_unchanged(idx, item)).await? {
            Ok(Source::Same) => {}
            Ok(Source::Changed) => {
                return Ok(Some(ErrorBody::new(
                    ErrorCode::Stale,
                    format!(
                        "“{}” changed after it was copied, so it stayed on {}.",
                        item.name, self.src_name
                    ),
                )));
            }
            Ok(Source::Gone) => return self.gone_source(item).await,
            Err(e) => return Ok(Some(e)),
        }
        let req = WriteRequest::Trash {
            path: item.source.clone(),
        };
        // A request that was sent may have been carried out even though its
        // answer never came; asking again then finds nothing to trash.
        let sent = AtomicBool::new(false);
        let trash = || async {
            let before = sent.swap(true, Ordering::SeqCst);
            match self.write(&self.src_id, req.clone()).await {
                Err(e) if before && e.code == ErrorCode::NotFound => Ok(None),
                other => other.map(Some),
            }
        };
        match self.retry(trash).await? {
            Ok(Some(WriteResponse::Trashed { .. }) | None) => Ok(None),
            Ok(Some(other)) => Ok(Some(unexpected("trashing the source", other))),
            Err(e) => Ok(Some(e)),
        }
    }

    /// The source of a move that is missing when its last step runs. After a
    /// crash during the trash step (or a reply that never came) the hub asks
    /// again, and the source is gone because the first request did trash it.
    /// The node's trash tells: an entry that was trashed from this path since
    /// the job began means the source did go to the trash (whoever put it
    /// there, the move's outcome is the same). `None`: it did.
    async fn gone_source(&self, item: &ItemData) -> Flow<Option<ErrorBody>> {
        let since = self.rt.view(|d| d.created_at_ms);
        let listed = self
            .retry(|| self.write(&self.src_id, WriteRequest::TrashList))
            .await?;
        match listed {
            Ok(WriteResponse::TrashItems { items, .. })
                if items.iter().any(|t| trashed_from(t, item, since)) =>
            {
                Ok(None)
            }
            _ => Ok(Some(ErrorBody::new(
                ErrorCode::NotFound,
                format!(
                    "“{}” was no longer on {} after it was copied (it was moved or deleted), \
                     so there was nothing to move to the trash.",
                    item.name, self.src_name
                ),
            ))),
        }
    }

    /// Compares the source with what was scanned.
    async fn source_unchanged(&self, idx: usize, item: &ItemData) -> Result<Source, ErrorBody> {
        if item.kind == EntryKind::File {
            let entry = match self.state.agents.stat(&self.src_id, &item.source).await {
                Ok(e) => e,
                Err(e) if e.code == ErrorCode::NotFound => return Ok(Source::Gone),
                Err(e) => return Err(e),
            };
            return Ok(Source::from_same(
                entry.kind == EntryKind::File
                    && !entry.is_symlink
                    && entry.size == item.size
                    && entry.mtime_ms == item.mtime_ms,
            ));
        }
        let handle = self
            .state
            .agents
            .get(&self.src_id)
            .ok_or_else(|| offline_error(&self.src_name))?;
        let mut stream = match handle.request_stream(AgentRequest::Tree {
            path: item.source.clone(),
        }) {
            Ok(s) => s,
            Err(e) if e.code == ErrorCode::NotFound => return Ok(Source::Gone),
            Err(e) => return Err(e),
        };
        let mut count = 0u64;
        loop {
            let (resp, more) = match stream.next().await {
                Ok(r) => r,
                Err(e) if e.code == ErrorCode::NotFound => return Ok(Source::Gone),
                Err(e) => return Err(e),
            };
            let AgentResponse::Tree { entries } = resp else {
                return Err(unexpected("a folder walk", resp));
            };
            let mut seen = Vec::with_capacity(entries.len());
            for e in entries {
                if e.is_symlink
                    || e.error.is_some()
                    || !matches!(e.kind, EntryKind::File | EntryKind::Dir)
                {
                    return Ok(Source::Changed);
                }
                seen.push(store::Seen {
                    rel: e.rel,
                    kind: e.kind,
                    size: e.size,
                    mtime_ms: e.mtime_ms,
                });
            }
            count += seen.len() as u64;
            let job = self.id.clone();
            let same = self
                .state
                .db
                .call(move |c| store::all_in_manifest(c, &job, idx, &seen))
                .await
                .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
            if !same {
                return Ok(Source::Changed);
            }
            if !more {
                break;
            }
        }
        let job = self.id.clone();
        let total = self
            .state
            .db
            .call(move |c| store::manifest_len(c, &job, idx))
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
        Ok(Source::from_same(count == total))
    }

    /// Where a file of the item sits on the source node.
    pub fn source_path(&self, item: &ItemData, rel: &str) -> String {
        join_rel(&item.source, rel)
    }
}

/// What the source of a move looks like when its last step runs.
enum Source {
    /// Exactly what was scanned.
    Same,
    /// Something is there, but not what was copied.
    Changed,
    /// Nothing is there any more.
    Gone,
}

impl Source {
    fn from_same(same: bool) -> Source {
        if same { Source::Same } else { Source::Changed }
    }
}

enum Finish {
    Done(keepnet_proto::FileEntry),
    Conflict(keepnet_proto::FileEntry),
    Skipped(keepnet_proto::FileEntry),
}

/// Settles a job that has nothing left to do (the caller holds the lock via
/// `edit`).
pub(super) fn finalize(d: &mut JobData) {
    let state = d.final_state();
    d.state = state;
    d.phase = None;
    d.current_item = None;
    d.waiting_for = None;
    d.finalized = true;
    match state {
        TransferState::Done => {
            d.error = None;
            d.finished_at_ms = Some(now_ms());
        }
        TransferState::Failed => {
            d.error = d.failure_summary();
            d.finished_at_ms = Some(now_ms());
        }
        _ => {
            d.error = None;
            d.finished_at_ms = None;
        }
    }
}

/// Recomputes the counters of items that start over from the manifest, and
/// marks items for a new scan when their manifest has folders that failed
/// (those can only be fixed by listing them again).
pub(super) async fn resync_counters(state: &AppState, rt: &JobRt) {
    let pending: Vec<usize> = rt.view(|d| {
        d.items
            .iter()
            .filter(|i| i.status == TransferItemStatus::Pending && i.scanned)
            .map(|i| i.idx)
            .collect()
    });
    let job = rt.id.clone();
    let tallies = state
        .db
        .call(move |c| {
            let mut out = Vec::new();
            for idx in pending {
                let (bytes, done, _failed) = store::tally(c, &job, idx)?;
                let dirs_failed: i64 = c.query_row(
                    "SELECT COUNT(*) FROM transfer_files WHERE job_id=?1 AND item_idx=?2 \
                     AND kind='dir' AND state='failed'",
                    rusqlite::params![job, idx as i64],
                    |r| r.get(0),
                )?;
                out.push((idx, bytes, done, dirs_failed > 0));
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();
    for (idx, bytes, done, rescan) in tallies {
        rt.edit_item(idx, |i| {
            i.bytes_done = bytes;
            i.files_done = done;
            if rescan {
                i.scanned = false;
                i.bytes_done = 0;
                i.files_done = 0;
                i.dirs_made = false;
            }
        });
    }
}

/// How far the source node's clock may run ahead of the hub's when matching
/// a trash entry to a move that began at a hub time.
const TRASH_CLOCK_SLACK_MS: i64 = 60_000;

/// Whether trash entry `t` is plausibly the source of `item`, trashed since
/// the job began (`since`, hub clock; the entry's time is the node's clock):
/// same path, same kind, and for a file the same size as was copied.
fn trashed_from(t: &keepnet_proto::api::TrashItem, item: &ItemData, since: i64) -> bool {
    t.original_path == item.source
        && t.kind == item.kind
        && (item.kind != EntryKind::File || t.size == item.size)
        && t.deleted_at_ms >= since - TRASH_CLOCK_SLACK_MS
}
