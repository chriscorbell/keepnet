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

/// This build's release version, such as `0.1.0` or `0.1.0-rc2`.
///
/// Release builds set `KEEPNET_VERSION` from the tag (without the `v`) while
/// compiling (`scripts/release.sh`, `.github/workflows/release.yml`, the
/// container images), which keeps a prerelease suffix that Cargo's version
/// can't carry. Other builds use the crate version. Agent and hub report it
/// for display only: whether they can work together is decided by
/// [`PROTOCOL_VERSION`].
pub const VERSION: &str = match option_env!("KEEPNET_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

/// Current agent <-> hub protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Oldest agent protocol version the hub still accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

pub use error::{ErrorBody, ErrorCode};
pub use fs::{EntryKind, FileCategory, FileEntry, Place, PlaceKind, Volume};
pub use path::{Location, PathError};

#[cfg(test)]
mod tests {
    #[test]
    fn the_version_is_the_crate_version_or_a_prerelease_of_it() {
        // `0.1.0`, or `0.1.0-rc2` from a release build's KEEPNET_VERSION.
        let crate_version = env!("CARGO_PKG_VERSION");
        assert!(
            super::VERSION == crate_version
                || super::VERSION
                    .strip_prefix(crate_version)
                    .is_some_and(|rest| rest.starts_with('-') && rest.len() > 1),
            "VERSION {:?} doesn't match the crate version {crate_version}",
            super::VERSION
        );
    }
}
