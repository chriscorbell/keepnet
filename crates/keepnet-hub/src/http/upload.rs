//! Placeholder (M4 builder fills this in).

use crate::state::Shared;
use axum::Router;

pub fn routes() -> Router<Shared> {
    Router::new()
}

/// Starts the periodic cleanup of abandoned upload sessions.
pub fn spawn_cleanup(state: Shared) {
    let _ = state;
}
