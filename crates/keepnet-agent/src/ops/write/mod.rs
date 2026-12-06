//! `fs.write` (M4): every operation that changes files. See
//! `keepnet_proto::agent::write` for the protocol and the rules.
//!
//! Layout (one owner per file):
//! - [`guard`]: read-only paths and path safety; every path that will be
//!   created, changed or removed goes through [`guard::WriteGuard::check`].
//! - [`fsutil`]: rename without overwriting, fsync, mtimes, tree removal.
//! - [`conflict`]: picks the destination under a `ConflictMode`.
//! - [`upload`]: resumable uploads and whole-file writes, pulling bytes from
//!   the hub.
//! - [`basic`]: mkdir, rename, permanent delete.
//! - [`copy`]: copy and move within the node (reflink / clonefile / block
//!   cloning with a plain-copy fallback).
//! - [`trash`]: trash, list, restore, purge.
//!
//! Blocking work runs on the blocking pool with a [`Work`] handle for
//! progress and cancellation; [`handle`] turns its progress into keepalive
//! frames and tells the indexer about every change.

pub mod basic;
pub mod conflict;
pub mod copy;
pub mod fsutil;
pub mod guard;
pub mod trash;
pub mod upload;

use crate::config::AgentConfig;
use crate::dispatch::{Ctx, Out};
use keepnet_proto::ErrorBody;
use keepnet_proto::agent::write::WriteRequest;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Everything write operations need, built once per connection from the
/// agent config.
pub struct WriteCtx {
    pub guard: guard::WriteGuard,
    pub trash: trash::TrashConfig,
    pub uploads: upload::UploadLocks,
}

impl WriteCtx {
    pub fn from_config(cfg: &AgentConfig) -> anyhow::Result<WriteCtx> {
        let _ = cfg;
        todo!("A1: guard from cfg.read_only_paths, trash from cfg.trash_roots + home")
    }
}

/// Progress and cancellation shared between [`handle`] and blocking work.
/// Cheap to clone. Dropping the request (hub `Cancel`) sets `cancel`.
#[derive(Clone, Default)]
pub struct Work {
    cancel: Arc<AtomicBool>,
    bytes_done: Arc<AtomicU64>,
    /// `u64::MAX` = unknown.
    bytes_total: Arc<AtomicU64>,
}

impl Work {
    pub fn new() -> Self {
        let w = Self::default();
        w.bytes_total.store(u64::MAX, Ordering::Relaxed);
        w
    }
    /// True once the request was cancelled; long loops check it between
    /// steps and stop (cleaning up partial results).
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    /// `Err(Cancelled)` once cancelled.
    pub fn check(&self) -> Result<(), ErrorBody> {
        if self.cancelled() {
            Err(ErrorBody::new(
                keepnet_proto::ErrorCode::Cancelled,
                "the request was cancelled",
            ))
        } else {
            Ok(())
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn add_bytes(&self, n: u64) {
        self.bytes_done.fetch_add(n, Ordering::Relaxed);
    }
    pub fn set_total(&self, n: u64) {
        self.bytes_total.store(n, Ordering::Relaxed);
    }
    pub fn bytes_done(&self) -> u64 {
        self.bytes_done.load(Ordering::Relaxed)
    }
    pub fn bytes_total(&self) -> Option<u64> {
        match self.bytes_total.load(Ordering::Relaxed) {
            u64::MAX => None,
            n => Some(n),
        }
    }
}

/// Serves one `fs.write` request to completion (called by `dispatch`).
pub async fn handle(ctx: &Ctx, out: &Out, id: u64, req: WriteRequest) {
    let _ = (ctx, out, id, req);
    todo!("A1")
}
