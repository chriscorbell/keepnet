//! Copies and moves between nodes (M5): jobs stored in SQLite
//! (`migrations/0005_transfers.sql`), a runner that streams each file from
//! the source agent through the hub to the destination agent, verifies the
//! BLAKE3 hashes both agents computed, and resumes after any interruption.
//! The HTTP endpoints are in `http::transfers`.
//!
//! Skeleton from the M5 contract; the hub builder fills it in (and may split
//! it into submodules).

use crate::config::TransfersConfig;
use crate::state::Shared;

/// The job runner, held in `AppState::transfer_jobs`.
pub struct TransferJobs {
    config: TransfersConfig,
}

impl TransferJobs {
    pub fn new(config: TransfersConfig) -> Self {
        Self { config }
    }

    /// The limits in effect.
    pub fn config(&self) -> &TransfersConfig {
        &self.config
    }

    /// Starts the runner (called once from `crate::start`): resumes the jobs
    /// a previous hub process left unfinished and runs until shutdown.
    pub fn spawn(state: Shared) {
        let _ = state;
    }

    /// The most bytes the hub has held in transit for transfers at any one
    /// moment since it started (relay buffers between a source agent's POST
    /// and a destination agent's pull). Tests use it to prove that a slow
    /// destination slows the source instead of filling the hub's memory.
    pub fn relay_peak_buffered_bytes(&self) -> u64 {
        0
    }
}
