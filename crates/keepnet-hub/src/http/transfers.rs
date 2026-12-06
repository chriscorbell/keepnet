//! Transfers between nodes (M5): create, list, cancel, pause, resume, retry
//! and resolve conflicts. Routes are `routes::TRANSFERS` and friends; the
//! jobs themselves run in `crate::transfer_jobs`.
//!
//! Skeleton from the M5 contract; the hub builder fills it in.

use crate::state::Shared;
use axum::Router;

pub fn routes() -> Router<Shared> {
    Router::new()
}
