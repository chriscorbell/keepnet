//! Placeholder (M4 builder fills this in).

use crate::state::Shared;
use axum::Router;

pub fn routes() -> Router<Shared> {
    Router::new()
}

/// Starts the hourly automatic purge of trash older than `trash_days`.
pub fn spawn_auto_purge(state: Shared) {
    let _ = state;
}
