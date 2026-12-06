//! Keepnet agent: serves one machine's files to a Keepnet hub.
//!
//! The agent dials out to the hub over one WebSocket, answers its requests
//! (list, stat, volumes, byte ranges, and with `fs.write` uploads, edits,
//! folders, rename, copy, move, delete and trash) and moves file bytes over
//! separate HTTPS requests: it pushes bytes the hub reads, and pulls bytes
//! the hub writes. It listens on no ports.
//!
//! Modules:
//! - [`config`]: the TOML config file.
//! - [`enroll`]: `join`, trading a join token for a credential.
//! - [`connection`]: the WebSocket loop with reconnect and backoff.
//! - `dispatch`: routes requests to [`ops`]; [`inflight`] tracks them for `Cancel`.
//! - [`ops`]: `fs` (list/stat), `read` (ranges), `volumes`, and `write` (M4:
//!   everything that changes files, with the read-only guard, resumable
//!   uploads, conflict handling and the trash). `hash` (M5) comes later.
//! - [`index`]: the indexer (capability `index`): walking, watching, change
//!   batches. Write operations tell it what they changed so the hub's index
//!   follows within about a second; `.keepnet-trash` and `.keepnet-partial*`
//!   never enter it.
//! - [`paths`]: wire path <-> native path mapping, Windows drive listing.
//! - [`readonly`], [`endpoint`], [`tls`]: read-only paths, hub URL rules, rustls setup.
//! - [`install`]: `install`/`uninstall` (systemd, launchd, Windows task or service).
//! - [`doctor`]: `doctor`, the setup checks.
//! - [`status`]: `agent-status.json`, what the running agent reports about itself
//!   (read by `doctor` and `healthcheck`).
//! - [`container`]: first-start enrollment from `KEEPNET_HUB_URL`/`KEEPNET_JOIN_TOKEN`.
//! - [`private`], [`sysuser`]: owner-only files, and who the agent runs as.
//! - [`launcher`]: the macOS launcher that holds the Full Disk Access grant across upgrades.
//! - [`tcc`]: macOS privacy-protected locations the agent keeps away from until Full Disk
//!   Access is granted.

pub mod config;
pub mod connection;
pub mod container;
mod dispatch;
pub mod doctor;
pub mod endpoint;
pub mod enroll;
pub mod index;
pub mod inflight;
pub mod install;
pub mod launcher;
pub mod ops;
pub mod paths;
pub mod places;
pub mod private;
pub mod readonly;
pub mod status;
pub mod sysuser;
pub mod tcc;
pub mod tls;

pub use config::{AgentConfig, default_config_path};
pub use enroll::{JoinOptions, join};

use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Runs the agent until `shutdown` is cancelled. Re-reads the config file
/// before every (re)connect attempt, so running [`join`] again (re-enroll)
/// takes effect without a restart.
pub async fn run(config_path: &Path, shutdown: CancellationToken) -> anyhow::Result<()> {
    connection::run_with_timings(config_path, shutdown, connection::Timings::default()).await
}

#[doc(hidden)]
pub use connection::{Timings, run_with_timings};
