//! Per-connection indexer control.
//!
//! When an agent that advertises `index` connects, [`start`] spawns two
//! tasks for the connection:
//!
//! - the **apply task** takes the agent's `IndexBatch` and `IndexStatus`
//!   events from a channel and handles them strictly in arrival order: each
//!   batch is applied in one transaction, then acknowledged. The WebSocket
//!   reader only pushes into the channel (never waits for the database), and
//!   the agent's window of unacknowledged batches bounds the queue; the queue
//!   is bounded ([`EVENT_QUEUE`]) and an agent that overflows it (it ignored
//!   the ack window) is disconnected. Statuses never take the last
//!   `INDEX_WINDOW` slots: past that only the newest one is kept, aside, and
//!   stored once the queue ahead of it is drained.
//! - the **control task** sends `Start` (with the hub's settings and the
//!   node's change cursor), runs the reconcile when the agent asks for one or
//!   when a batch gap shows the hub missed changes, and pushes settings
//!   changes.
//!
//! Nothing here may disturb the agent connection: failures are logged, and
//! browse and download requests never wait on any of it.
//!
//! # Fencing
//!
//! Both tasks stop, and no batch is applied, once the node was deleted or a
//! newer connection of the same node registered ([`SyncRegistry::is_live`]).
//! The check also runs inside every index write (see `ingest::Fence`), so a
//! batch that was already queued can't recreate a deleted node's index or
//! move the cursor back to an older agent process.
//!
//! # Reconcile
//!
//! The hub asks for `DirStamps` (every indexed folder with its mtime, as a
//! stream), compares each stamp with the folder row's `listed`/`listed_mtime`
//! and sends `Rescan` requests for the folders that are unknown, were never
//! fully listed, or have another mtime. Requests go out in groups of at most
//! [`RESCAN_MAX_DIRS`] as the stamps stream in, so memory stays bounded for
//! any number of folders. The fresh listings arrive as ordinary batches.
//!
//! The hub owns whether a reconcile is still owed: `index_nodes.
//! reconcile_pending` is set before the stamps are asked for and cleared once
//! the agent accepted the last `Rescan`. A connection that drops in between
//! leaves it set, and the next `Start` that comes back `journal` (the agent
//! has nothing to redo on its side) reconciles again; one that comes back
//! `full` clears it, since the walk lists everything anyway.

use super::ingest::{self, ApplyStatus, Fence, ListingState};
use super::settings;
use super::store::{node_key, split_path};
use crate::agents::registry::{AgentHandle, Outbound};
use crate::state::Shared;
use keepnet_proto::agent::index::{
    AgentIndexStatus, CAP_INDEX, DirStamp, INDEX_WINDOW, IndexBatch, IndexRequest, IndexResponse,
    IndexSyncMode, RESCAN_MAX_DIRS,
};
use keepnet_proto::agent::{AgentRequest, AgentResponse, HubMessage};
use keepnet_proto::{ErrorBody, ErrorCode};
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

/// How many times a failing batch is retried before the hub moves on (the
/// next batch then shows as a gap and triggers a reconcile).
const APPLY_RETRIES: u32 = 2;

/// Events (batches and statuses) that may wait for the apply task per
/// connection. A well-behaved agent has at most `INDEX_WINDOW` batches in
/// flight, and statuses leave that many slots free, so reaching this means
/// it ignores the ack window.
pub const EVENT_QUEUE: usize = 64;
const _: () = assert!(EVENT_QUEUE > 2 * INDEX_WINDOW);

/// WebSocket close code for a policy violation.
const CLOSE_POLICY: u16 = 1008;

enum SyncMsg {
    Batch(IndexBatch),
    Status(AgentIndexStatus),
}

/// The newest status that arrived while the event queue was nearly full.
#[derive(Default)]
struct StatusSlot {
    latest: Mutex<Option<AgentIndexStatus>>,
    notify: Notify,
}

impl StatusSlot {
    fn take(&self) -> Option<AgentIndexStatus> {
        self.latest.lock().expect("status slot poisoned").take()
    }
}

enum Ctl {
    /// The hub's settings changed: push them.
    Settings,
    /// Changes were missed: compare folder stamps.
    Reconcile,
}

/// What the connection's reader uses to hand index events on.
#[derive(Clone)]
pub struct SyncHandle {
    conn_id: u64,
    agent: Arc<AgentHandle>,
    events: mpsc::Sender<SyncMsg>,
    ctl: mpsc::UnboundedSender<Ctl>,
    /// Cancelled when the node is deleted or a newer connection replaces
    /// this one.
    stop: CancellationToken,
    overflowed: Arc<AtomicBool>,
    status_slot: Arc<StatusSlot>,
}

impl SyncHandle {
    /// Queues a batch. Never blocks. An agent that has more batches waiting
    /// than the queue holds is disconnected (other nodes aren't affected).
    pub fn batch(&self, batch: IndexBatch) {
        match self.events.try_send(SyncMsg::Batch(batch)) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(_)) => self.overflow(),
        }
    }

    /// Queues a status. Never blocks, and never takes one of the last
    /// `INDEX_WINDOW` queue slots (a batch refused for want of room would
    /// disconnect the agent): past that, only the newest status is kept, and
    /// the apply task stores it once everything queued before it is handled.
    /// Only the connection's reader calls this (and [`Self::batch`]), so the
    /// queue can't fill up between the check and the send.
    pub fn status(&self, status: AgentIndexStatus) {
        let mut latest = self
            .status_slot
            .latest
            .lock()
            .expect("status slot poisoned");
        if self.events.capacity() > INDEX_WINDOW {
            // Anything kept aside is older than this one.
            *latest = None;
            let _ = self.events.try_send(SyncMsg::Status(status));
        } else {
            *latest = Some(status);
            drop(latest);
            self.status_slot.notify.notify_one();
        }
    }

    /// Asks the control task to push the node's settings to its agent.
    pub fn settings_changed(&self) {
        let _ = self.ctl.send(Ctl::Settings);
    }

    fn overflow(&self) {
        if self.overflowed.swap(true, Ordering::Relaxed) {
            return;
        }
        tracing::error!(
            node = %self.agent.node_name,
            queued = EVENT_QUEUE,
            "the agent sent index batches faster than the ack window allows; disconnecting it"
        );
        self.agent.close(
            Some(ErrorBody::new(
                ErrorCode::InvalidRequest,
                "too many unacknowledged index batches",
            )),
            CLOSE_POLICY,
            "index queue overflow",
        );
    }
}

/// The live sync handle of every connected index-capable agent, by node id.
#[derive(Default)]
pub struct SyncRegistry {
    map: Mutex<HashMap<String, SyncHandle>>,
    /// Nodes deleted while this hub runs (ids are never reused, so this
    /// never needs pruning): nothing may be written to their index again.
    deleted: Mutex<HashSet<String>>,
    orphans_checked: AtomicBool,
}

impl SyncRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `h`; the handle it replaces (an older connection of the
    /// same node) is stopped.
    fn register(&self, node_id: &str, h: SyncHandle) {
        let old = self
            .map
            .lock()
            .expect("sync registry poisoned")
            .insert(node_id.to_string(), h);
        if let Some(old) = old {
            old.stop.cancel();
        }
    }

    /// Removes the handle, but only if it still belongs to `conn_id`.
    pub fn unregister(&self, node_id: &str, conn_id: u64) {
        let mut m = self.map.lock().expect("sync registry poisoned");
        if m.get(node_id).is_some_and(|h| h.conn_id == conn_id) {
            m.remove(node_id);
        }
    }

    /// The node was deleted: stop its sync tasks and refuse every later
    /// write to its index. Call before removing its rows.
    pub fn node_deleted(&self, node_id: &str) {
        self.deleted
            .lock()
            .expect("sync registry poisoned")
            .insert(node_id.to_string());
        let old = self
            .map
            .lock()
            .expect("sync registry poisoned")
            .remove(node_id);
        if let Some(old) = old {
            old.stop.cancel();
        }
    }

    /// True while connection `conn_id` is the node's current sync connection
    /// and the node still exists.
    pub fn is_live(&self, node_id: &str, conn_id: u64) -> bool {
        if self
            .deleted
            .lock()
            .expect("sync registry poisoned")
            .contains(node_id)
        {
            return false;
        }
        self.map
            .lock()
            .expect("sync registry poisoned")
            .get(node_id)
            .is_some_and(|h| h.conn_id == conn_id)
    }

    /// Pushes settings to one node's agent (no-op when it's offline).
    pub fn settings_changed(&self, node_id: &str) {
        if let Some(h) = self
            .map
            .lock()
            .expect("sync registry poisoned")
            .get(node_id)
        {
            h.settings_changed();
        }
    }

    /// Pushes settings to every connected agent.
    pub fn settings_changed_all(&self) {
        for h in self.map.lock().expect("sync registry poisoned").values() {
            h.settings_changed();
        }
    }

    pub fn is_syncing(&self, node_id: &str) -> bool {
        self.map
            .lock()
            .expect("sync registry poisoned")
            .contains_key(node_id)
    }
}

/// Called by the connection once the agent is registered. Records whether
/// the agent supports indexing and, if it does, starts the sync tasks.
/// `out` is the connection's writer queue (for acks).
pub fn start(
    state: &Shared,
    handle: &Arc<AgentHandle>,
    out: mpsc::UnboundedSender<Outbound>,
) -> Option<SyncHandle> {
    let supported = handle
        .hello
        .capabilities
        .iter()
        .any(|c| c.as_str() == CAP_INDEX);
    {
        let (state, id) = (state.clone(), handle.node_id.clone());
        tokio::spawn(async move {
            if let Err(e) = state
                .db
                .call(move |c| settings::set_supported(c, &id, supported))
                .await
            {
                tracing::debug!("recording index support failed: {e}");
            }
        });
    }
    if !supported {
        return None;
    }
    if !state
        .index_sync
        .orphans_checked
        .swap(true, Ordering::Relaxed)
    {
        let state = state.clone();
        tokio::spawn(async move { purge_orphans(&state).await });
    }
    let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE);
    let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
    let sync = SyncHandle {
        conn_id: handle.conn_id,
        agent: handle.clone(),
        events: events_tx,
        ctl: ctl_tx.clone(),
        stop: CancellationToken::new(),
        overflowed: Arc::new(AtomicBool::new(false)),
        status_slot: Arc::new(StatusSlot::default()),
    };
    state.index_sync.register(&handle.node_id, sync.clone());
    tokio::spawn(apply_task(
        state.clone(),
        handle.clone(),
        sync.stop.clone(),
        out,
        events_rx,
        sync.status_slot.clone(),
        ctl_tx,
    ));
    tokio::spawn(control_task(
        state.clone(),
        handle.clone(),
        sync.stop.clone(),
        ctl_rx,
    ));
    Some(sync)
}

/// Drops index data of nodes that no longer exist (a node deletion that was
/// interrupted, or lost a race with a batch).
async fn purge_orphans(state: &Shared) {
    let orphans = match ingest::orphans(&state.index, &state.db).await {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!("looking for orphaned index data failed: {e}");
            return;
        }
    };
    let mut removed = 0;
    for id in orphans {
        // Fence first, so a batch that is still queued can't bring it back.
        state.index_sync.node_deleted(&id);
        match ingest::remove_node(&state.index, &state.index_counts, &id).await {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!("removing orphaned index data failed: {e}"),
        }
    }
    if removed > 0 {
        tracing::info!("removed the index of {removed} deleted node(s)");
    }
}

async fn apply_task(
    state: Shared,
    handle: Arc<AgentHandle>,
    stop: CancellationToken,
    out: mpsc::UnboundedSender<Outbound>,
    mut rx: mpsc::Receiver<SyncMsg>,
    status_slot: Arc<StatusSlot>,
    ctl: mpsc::UnboundedSender<Ctl>,
) {
    let fence = conn_fence(&state, &handle);
    let mut listing = ListingState::default();
    loop {
        if handle.cancel.is_cancelled() || stop.is_cancelled() {
            return;
        }
        // The queue first; a status kept aside only once it is empty (it
        // arrived after everything that was queued then).
        let msg = match rx.try_recv() {
            Ok(m) => m,
            Err(mpsc::error::TryRecvError::Disconnected) => return,
            Err(mpsc::error::TryRecvError::Empty) => match status_slot.take() {
                Some(status) => SyncMsg::Status(status),
                None => tokio::select! {
                    _ = handle.cancel.cancelled() => return,
                    _ = stop.cancelled() => return,
                    () = status_slot.notify.notified() => continue,
                    m = rx.recv() => match m {
                        Some(m) => m,
                        None => return,
                    },
                },
            },
        };
        if !fence() {
            // Deleted node or a newer connection: nothing queued here may
            // be applied any more.
            return;
        }
        match msg {
            SyncMsg::Status(status) => {
                let id = handle.node_id.clone();
                if let Err(e) = state
                    .db
                    .call(move |c| settings::set_status(c, &id, &status))
                    .await
                {
                    tracing::debug!(node = %handle.node_name, "storing index status failed: {e}");
                }
            }
            SyncMsg::Batch(batch) => {
                let seq = batch.seq;
                let mut attempt = 0;
                loop {
                    let (l, res) = ingest::apply_fenced(
                        &state.index,
                        &state.index_counts,
                        &handle.node_id,
                        &fence,
                        listing,
                        batch.clone(),
                    )
                    .await;
                    listing = l;
                    match res {
                        Ok(applied) if applied.status == ApplyStatus::Fenced => return,
                        Ok(applied) => {
                            if applied.status == ApplyStatus::Gap {
                                tracing::warn!(
                                    node = %handle.node_name,
                                    seq,
                                    "index batches are missing; reconciling"
                                );
                                let _ = ctl.send(Ctl::Reconcile);
                            }
                            ack(&out, applied.ack_seq);
                            break;
                        }
                        Err(e) if attempt < APPLY_RETRIES => {
                            attempt += 1;
                            tracing::warn!(
                                node = %handle.node_name,
                                seq,
                                "applying index batch failed (retrying): {e}"
                            );
                            tokio::select! {
                                _ = handle.cancel.cancelled() => return,
                                _ = stop.cancelled() => return,
                                _ = tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))) => {}
                            }
                        }
                        Err(e) => {
                            // Not acknowledged. If more batches follow, the
                            // next one shows as a gap and reconciles; if
                            // none does, nothing would ever notice, so
                            // reconcile now.
                            tracing::error!(
                                node = %handle.node_name,
                                seq,
                                "applying index batch failed: {e}; reconciling"
                            );
                            let _ = ctl.send(Ctl::Reconcile);
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// False once the node was deleted or a newer connection took over.
fn conn_fence(state: &Shared, handle: &Arc<AgentHandle>) -> Fence {
    let (state, id, conn) = (state.clone(), handle.node_id.clone(), handle.conn_id);
    Arc::new(move || state.index_sync.is_live(&id, conn))
}

fn ack(out: &mpsc::UnboundedSender<Outbound>, seq: u64) {
    match serde_json::to_string(&HubMessage::IndexAck { seq }) {
        Ok(text) => {
            let _ = out.send(Outbound::Text(text));
        }
        Err(e) => tracing::error!("encoding an index ack: {e}"),
    }
}

/// Sends an index request and waits for its single answer.
async fn index_request(
    handle: &Arc<AgentHandle>,
    req: IndexRequest,
) -> Result<IndexResponse, ErrorBody> {
    match handle
        .request_stream(AgentRequest::Index(req))?
        .single()
        .await?
    {
        AgentResponse::Index(r) => Ok(r),
        other => Err(ErrorBody::new(
            keepnet_proto::ErrorCode::Internal,
            format!("unexpected response to an index request: {other:?}"),
        )),
    }
}

async fn control_task(
    state: Shared,
    handle: Arc<AgentHandle>,
    stop: CancellationToken,
    mut rx: mpsc::UnboundedReceiver<Ctl>,
) {
    let node = handle.node_name.clone();
    let started = tokio::select! {
        _ = stop.cancelled() => return,
        r = start_agent(&state, &handle) => r,
    };
    let fence = conn_fence(&state, &handle);
    match started {
        Ok(IndexSyncMode::Full) => {
            // The walk lists everything: no reconcile is owed any more. (Read
            // first, so a connect doesn't wait for the writer for nothing.)
            let owed = ingest::reconcile_pending(&state.index, &handle.node_id)
                .await
                .unwrap_or(true);
            if owed
                && let Err(e) =
                    ingest::set_reconcile_pending(&state.index, &handle.node_id, &fence, false)
                        .await
            {
                tracing::warn!(node = %node, "clearing the reconcile flag failed: {e}");
            }
            tracing::debug!(node = %node, "index sync started with a full walk");
        }
        Ok(mode) if reconcile_owed(&state, &handle, mode).await => {
            if mode == IndexSyncMode::Journal {
                tracing::info!(node = %node, "finishing an interrupted index reconcile");
            }
            let done = tokio::select! {
                _ = stop.cancelled() => return,
                r = reconcile(&state, &handle, &fence) => r,
            };
            if let Err(e) = done {
                tracing::warn!(node = %node, "index reconcile failed: {e}");
            }
        }
        Ok(mode) => tracing::debug!(node = %node, ?mode, "index sync started"),
        Err(e) => {
            // E.g. an agent that advertises the capability but fails to
            // start: indexing stays off for this connection.
            tracing::warn!(node = %node, "starting the indexer failed: {e}");
        }
    }
    loop {
        let ctl = tokio::select! {
            _ = handle.cancel.cancelled() => return,
            _ = stop.cancelled() => return,
            c = rx.recv() => match c {
                Some(c) => c,
                None => return,
            },
        };
        match ctl {
            Ctl::Settings => {
                // Several changes in a row need one push (it reads the
                // latest settings).
                while matches!(rx.try_recv(), Ok(Ctl::Settings)) {}
                if let Err(e) = push_settings(&state, &handle).await {
                    tracing::warn!(node = %node, "pushing index settings failed: {e}");
                }
            }
            Ctl::Reconcile => {
                while matches!(rx.try_recv(), Ok(Ctl::Reconcile)) {}
                let done = tokio::select! {
                    _ = stop.cancelled() => return,
                    r = reconcile(&state, &handle, &fence) => r,
                };
                if let Err(e) = done {
                    tracing::warn!(node = %node, "index reconcile failed: {e}");
                }
            }
        }
    }
}

/// Whether `Start` answered with `mode` leaves a reconcile to run: always
/// for `reconcile`, and for `journal` when an earlier connection didn't carry
/// its reconcile through (the agent resumes its journal and has nothing to
/// redo on its side).
async fn reconcile_owed(state: &Shared, handle: &Arc<AgentHandle>, mode: IndexSyncMode) -> bool {
    match mode {
        IndexSyncMode::Reconcile => true,
        IndexSyncMode::Journal => ingest::reconcile_pending(&state.index, &handle.node_id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(node = %handle.node_name, "reading the reconcile flag failed: {e}");
                true
            }),
        IndexSyncMode::Full | IndexSyncMode::Disabled => false,
    }
}

async fn start_agent(
    state: &Shared,
    handle: &Arc<AgentHandle>,
) -> Result<IndexSyncMode, ErrorBody> {
    let internal =
        |e: crate::db::DbError| ErrorBody::new(keepnet_proto::ErrorCode::Internal, e.to_string());
    let settings = settings::settings_for_node(&state.db, &handle.node_id)
        .await
        .map_err(internal)?;
    let cursor = ingest::cursor(&state.index, &handle.node_id)
        .await
        .map_err(internal)?;
    match index_request(handle, IndexRequest::Start { settings, cursor }).await? {
        IndexResponse::Started { mode, .. } => Ok(mode),
        other => Err(ErrorBody::new(
            keepnet_proto::ErrorCode::Internal,
            format!("unexpected response to start: {other:?}"),
        )),
    }
}

async fn push_settings(state: &Shared, handle: &Arc<AgentHandle>) -> Result<(), ErrorBody> {
    let settings = settings::settings_for_node(&state.db, &handle.node_id)
        .await
        .map_err(|e| ErrorBody::new(keepnet_proto::ErrorCode::Internal, e.to_string()))?;
    index_request(handle, IndexRequest::Settings { settings })
        .await
        .map(|_| ())
}

/// Folders among `stamps` whose rows aren't in step with the agent's view:
/// unknown, never completely listed, or with another mtime.
pub(crate) fn changed_dirs(
    conn: &rusqlite::Connection,
    node_id: &str,
    stamps: &[DirStamp],
) -> rusqlite::Result<Vec<String>> {
    let Some(nkey) = node_key(conn, node_id, false)? else {
        return Ok(stamps.iter().map(|s| s.path.clone()).collect());
    };
    let mut stmt = conn.prepare_cached(
        "SELECT listed, listed_mtime FROM entries WHERE nkey = ?1 AND parent = ?2 AND name = ?3",
    )?;
    let mut changed = Vec::new();
    for s in stamps {
        let (parent, name) = split_path(&s.path);
        let row: Option<(i64, Option<i64>)> = stmt
            .query_row(params![nkey, parent, name], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let unchanged = matches!(
            (row, s.mtime_ms),
            (Some((1, Some(have))), Some(now)) if have == now
        );
        if !unchanged {
            changed.push(s.path.clone());
        }
    }
    Ok(changed)
}

/// Compares the agent's folder stamps with the index and asks for fresh
/// listings of what differs (see the module docs).
async fn reconcile(
    state: &Shared,
    handle: &Arc<AgentHandle>,
    fence: &Fence,
) -> Result<(), ErrorBody> {
    // Owed until the last rescan request went through. A failure to record
    // it only costs the retry after a dropped connection.
    if let Err(e) = ingest::set_reconcile_pending(&state.index, &handle.node_id, fence, true).await
    {
        tracing::warn!(node = %handle.node_name, "recording the reconcile failed: {e}");
    }
    let mut stream = handle.request_stream(AgentRequest::Index(IndexRequest::DirStamps))?;
    let mut pending: Vec<String> = Vec::new();
    let (mut seen, mut asked) = (0usize, 0usize);
    loop {
        let (resp, more) = stream.next().await?;
        let AgentResponse::Index(IndexResponse::DirStamps { stamps }) = resp else {
            return Err(ErrorBody::new(
                keepnet_proto::ErrorCode::Internal,
                "unexpected response to a folder stamp request",
            ));
        };
        seen += stamps.len();
        let id = handle.node_id.clone();
        let changed = state
            .index
            .read(move |c| changed_dirs(c, &id, &stamps))
            .await
            .map_err(|e| ErrorBody::new(keepnet_proto::ErrorCode::Internal, e.to_string()))?;
        pending.extend(changed);
        while pending.len() >= RESCAN_MAX_DIRS {
            let rest = pending.split_off(RESCAN_MAX_DIRS);
            let dirs = std::mem::replace(&mut pending, rest);
            asked += dirs.len();
            send_rescan(handle, dirs).await?;
        }
        if !more {
            break;
        }
    }
    if !pending.is_empty() {
        asked += pending.len();
        send_rescan(handle, pending).await?;
    }
    if let Err(e) = ingest::set_reconcile_pending(&state.index, &handle.node_id, fence, false).await
    {
        tracing::warn!(node = %handle.node_name, "clearing the reconcile flag failed: {e}");
    }
    tracing::info!(
        node = %handle.node_name,
        folders = seen,
        rescans = asked,
        "index reconcile done"
    );
    Ok(())
}

async fn send_rescan(handle: &Arc<AgentHandle>, dirs: Vec<String>) -> Result<(), ErrorBody> {
    index_request(
        handle,
        IndexRequest::Rescan {
            dirs,
            recursive: false,
        },
    )
    .await
    .map(|_| ())
}
