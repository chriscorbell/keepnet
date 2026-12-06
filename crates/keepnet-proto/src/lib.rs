//! Shared types and the versioned wire protocol for Keepnet.
//!
//! Everything that crosses a process boundary is defined here:
//!
//! - [`agent`]: the agent <-> hub control protocol, sent as JSON text frames
//!   over one WebSocket that the agent dials out to the hub.
//! - [`api`]: the hub's JSON HTTP API used by the web UI (and later by a CLI
//!   or native app).
//! - [`fs`], [`path`], [`error`]: shared building blocks.
//! - [`ignore`]: index ignore patterns, shared by the hub (validation) and
//!   the agent (matching).
//! - [`routes`]: URL paths, header and cookie names both sides must agree on.
//!
//! The TypeScript types the web UI uses are generated from the `api` types
//! (and the shared types they reference) into `web/src/proto/generated.ts`.
//! `cargo test -p keepnet-proto` fails when that file is stale; regenerate it
//! with `KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings`.
//!
//! # Compatibility rules
//!
//! - New fields are added as optional (`#[serde(default)]`), so older peers
//!   ignore them and newer peers tolerate their absence.
//! - New agent operations are new enum variants, sent only to agents that
//!   advertise the matching capability in [`agent::Hello::capabilities`].
//! - Messages whose `type` a peer doesn't know are ignored (or answered with
//!   [`error::ErrorCode::Unsupported`] when they carry a request id).
//! - A breaking change bumps [`PROTOCOL_VERSION`]; the hub accepts agents in
//!   `MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION`.

pub mod agent;
pub mod api;
pub mod error;
pub mod fs;
pub mod ignore;
pub mod names;
pub mod path;
pub mod routes;

/// Current agent <-> hub protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Oldest agent protocol version the hub still accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

pub use error::{ErrorBody, ErrorCode};
pub use fs::{EntryKind, FileCategory, FileEntry, Volume};
pub use path::{Location, PathError};
