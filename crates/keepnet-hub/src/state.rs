//! Shared application state.

use crate::agents::{AgentRegistry, Pulls, Transfers};
use crate::auth::ratelimit::RateLimiter;
use crate::config::Config;
use crate::db::{Db, DbError};
use crate::index::IndexStore;
use crate::preview::Previews;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_util::sync::CancellationToken;

/// Concurrent password verifications allowed (each costs real CPU and memory).
const MAX_CONCURRENT_VERIFIES: usize = 4;

pub struct AppState {
    pub config: Config,
    /// Whether session cookies carry `Secure` (decided once at startup).
    pub cookie_secure: bool,
    pub db: Db,
    /// The file index (`index.db`).
    pub index: IndexStore,
    /// Per-node entry counts for the index status (see `index::ingest`).
    pub index_counts: crate::index::ingest::EntryCounts,
    /// The sync handles of connected index-capable agents.
    pub index_sync: crate::index::sync::SyncRegistry,
    pub limiter: RateLimiter,
    /// Bounds concurrent Argon2 password verifications.
    pub verify_slots: tokio::sync::Semaphore,
    pub agents: AgentRegistry,
    pub transfers: Transfers,
    /// Bytes waiting for an agent to fetch them (uploads, quick edits).
    pub pulls: Pulls,
    /// Cancelled when the hub is shutting down.
    pub shutdown: CancellationToken,
    /// Cancelled first when the hub is shutting down cleanly: the server
    /// stops taking requests and transfer jobs start no new work, while the
    /// file changes already running (`work`) finish with the agents still
    /// connected. A child of `shutdown`, so cancelling that stops everything.
    pub draining: CancellationToken,
    /// File changes that outlive their request, and the last steps of
    /// transfer items: what a clean shutdown waits for (see `work`).
    pub work: crate::work::WorkTracker,
    /// Directory the web UI is served from, if any.
    pub ui_dir: Option<std::path::PathBuf>,
    pub previews: Previews,
    /// Copies and moves between nodes (M5): the job runner.
    pub transfer_jobs: crate::transfer_jobs::TransferJobs,
    setup_done: AtomicBool,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(config: Config, db: Db, index: IndexStore) -> Shared {
        let cookie_secure = config.cookie_secure();
        let ui_dir = crate::http::ui::resolve_ui_dir(config.ui_dir.as_deref());
        let previews = Previews::new(
            config.previews.clone(),
            &config.data_dir,
            db.clone(),
            config.preview_cache_mb.saturating_mul(1024 * 1024),
        );
        let transfer_jobs = crate::transfer_jobs::TransferJobs::new(config.transfers.clone());
        let shutdown = CancellationToken::new();
        Arc::new(AppState {
            previews,
            transfer_jobs,
            config,
            cookie_secure,
            db,
            index,
            index_counts: crate::index::ingest::EntryCounts::new(),
            index_sync: crate::index::sync::SyncRegistry::new(),
            limiter: RateLimiter::new(),
            verify_slots: tokio::sync::Semaphore::new(MAX_CONCURRENT_VERIFIES),
            agents: AgentRegistry::new(),
            transfers: Transfers::new(),
            pulls: Pulls::new(),
            draining: shutdown.child_token(),
            shutdown,
            work: crate::work::WorkTracker::new(),
            ui_dir,
            setup_done: AtomicBool::new(false),
        })
    }

    /// True once an owner account exists (cached after the first yes).
    pub async fn setup_done(&self) -> Result<bool, DbError> {
        if self.setup_done.load(Ordering::Relaxed) {
            return Ok(true);
        }
        let exists: bool = self
            .db
            .call(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0)))
            .await?;
        if exists {
            self.setup_done.store(true, Ordering::Relaxed);
        }
        Ok(exists)
    }

    /// Starts a clean shutdown: the server stops taking requests, no new
    /// detached work starts and transfer jobs stop at their next safe point.
    /// Work already running isn't touched (wait for `work`, then cancel
    /// `shutdown`).
    pub fn begin_drain(&self) {
        self.work.close();
        self.draining.cancel();
    }

    pub fn mark_setup_done(&self) {
        self.setup_done.store(true, Ordering::Relaxed);
    }
}
