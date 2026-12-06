//! Per-connection indexer control.
//!
//! When an agent that advertises `index` connects, [`start`] spawns two
//! tasks for the connection:
//!
//! - the **apply task** takes the agent's `IndexBatch` and `IndexStatus`
//!   events from a channel and handles them strictly in arrival order: each
//!   batch is applied in one transaction, then acknowledged. The WebSocket
//!   reader only pushes into the channel (never waits for the database), and
//!   the agent's window of unacknowledged batches bounds the queue.
//! - the **control task** sends `Start` (with the hub's settings and the
//!   node's change cursor), runs the reconcile when the agent asks for one or
//!   when a batch gap shows the hub missed changes, and pushes settings
//!   changes.
//!
//! Nothing here may disturb the agent connection: failures are logged, and
//! browse and download requests never wait on any of it.
//!
//! # Reconcile
//!
//! The hub asks for `DirStamps` (every indexed folder with its mtime, as a
//! stream), compares each stamp with the folder row's `listed`/`listed_mtime`
//! and sends `Rescan` requests for the folders that are unknown, were never
//! fully listed, or have another mtime. Requests go out in groups of at most
//! [`RESCAN_MAX_DIRS`] as the stamps stream in, so memory stays bounded for
//! any number of folders. The fresh listings arrive as ordinary batches.

use super::ingest::{self, ApplyStatus, ListingState};
use super::settings;
use super::store::{node_key, split_path};
use crate::agents::registry::{AgentHandle, Outbound};
use crate::state::Shared;
use keepnet_proto::ErrorBody;
use keepnet_proto::agent::index::{
    AgentIndexStatus, CAP_INDEX, DirStamp, IndexBatch, IndexRequest, IndexResponse, IndexSyncMode,
    RESCAN_MAX_DIRS,
};
use keepnet_proto::agent::{AgentRequest, AgentResponse, HubMessage};
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

/// How many times a failing batch is retried before the hub moves on (the
/// next batch then shows as a gap and triggers a reconcile).
const APPLY_RETRIES: u32 = 2;

enum SyncMsg {
    Batch(IndexBatch),
    Status(AgentIndexStatus),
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
    events: mpsc::UnboundedSender<SyncMsg>,
    ctl: mpsc::UnboundedSender<Ctl>,
}

impl SyncHandle {
    /// Queues a batch. Never blocks.
    pub fn batch(&self, batch: IndexBatch) {
        let _ = self.events.send(SyncMsg::Batch(batch));
    }

    pub fn status(&self, status: AgentIndexStatus) {
        let _ = self.events.send(SyncMsg::Status(status));
    }

    /// Asks the control task to push the node's settings to its agent.
    pub fn settings_changed(&self) {
        let _ = self.ctl.send(Ctl::Settings);
    }
}

/// The live sync handle of every connected index-capable agent, by node id.
#[derive(Default)]
pub struct SyncRegistry {
    map: Mutex<HashMap<String, SyncHandle>>,
    orphans_checked: AtomicBool,
}

impl SyncRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, node_id: &str, h: SyncHandle) {
        self.map
            .lock()
            .expect("sync registry poisoned")
            .insert(node_id.to_string(), h);
    }

    /// Removes the handle, but only if it still belongs to `conn_id`.
    pub fn unregister(&self, node_id: &str, conn_id: u64) {
        let mut m = self.map.lock().expect("sync registry poisoned");
        if m.get(node_id).is_some_and(|h| h.conn_id == conn_id) {
            m.remove(node_id);
        }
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
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
    let sync = SyncHandle {
        conn_id: handle.conn_id,
        events: events_tx,
        ctl: ctl_tx.clone(),
    };
    state.index_sync.register(&handle.node_id, sync.clone());
    tokio::spawn(apply_task(
        state.clone(),
        handle.clone(),
        out,
        events_rx,
        ctl_tx,
    ));
    tokio::spawn(control_task(state.clone(), handle.clone(), ctl_rx));
    Some(sync)
}

/// Drops index data of nodes that no longer exist (a node deletion that was
/// interrupted, or lost a race with a batch).
async fn purge_orphans(state: &Shared) {
    match ingest::purge_orphans(&state.index, &state.index_counts, &state.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("removed the index of {n} deleted node(s)"),
        Err(e) => tracing::warn!("removing orphaned index data failed: {e}"),
    }
}

async fn apply_task(
    state: Shared,
    handle: Arc<AgentHandle>,
    out: mpsc::UnboundedSender<Outbound>,
    mut rx: mpsc::UnboundedReceiver<SyncMsg>,
    ctl: mpsc::UnboundedSender<Ctl>,
) {
    let mut listing = ListingState::default();
    loop {
        let msg = tokio::select! {
            _ = handle.cancel.cancelled() => return,
            m = rx.recv() => match m {
                Some(m) => m,
                None => return,
            },
        };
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
                    let (l, res) = ingest::apply_batch(
                        &state.index,
                        &state.index_counts,
                        &handle.node_id,
                        listing,
                        batch.clone(),
                    )
                    .await;
                    listing = l;
                    match res {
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
                                _ = tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))) => {}
                            }
                        }
                        Err(e) => {
                            // Not acknowledged: the next batch will show as a
                            // gap and start a reconcile.
                            tracing::error!(
                                node = %handle.node_name,
                                seq,
                                "applying index batch failed: {e}"
                            );
                            break;
                        }
                    }
                }
            }
        }
    }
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
    mut rx: mpsc::UnboundedReceiver<Ctl>,
) {
    let node = handle.node_name.clone();
    match start_agent(&state, &handle).await {
        Ok(IndexSyncMode::Reconcile) => {
            if let Err(e) = reconcile(&state, &handle).await {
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
                if let Err(e) = reconcile(&state, &handle).await {
                    tracing::warn!(node = %node, "index reconcile failed: {e}");
                }
            }
        }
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
async fn reconcile(state: &Shared, handle: &Arc<AgentHandle>) -> Result<(), ErrorBody> {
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
