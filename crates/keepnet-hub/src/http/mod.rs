//! Router assembly. Every feature module exposes `routes()`; adding a feature
//! means a new module and one `.merge(...)` line here.

pub mod admin;
pub mod agent;
pub mod agent_pull;
pub mod audit;
pub mod download;
pub mod extract;
pub mod fileops;
pub mod index;
pub mod library;
pub mod nodes;
pub mod prefs;
pub mod preview;
pub mod preview_media;
pub mod search;
pub mod session;
pub mod storage;
pub mod text;
pub mod transfers;
pub mod trash;
pub mod ui;
pub mod upload;
pub mod zip;

use crate::auth::api_guard;
use crate::state::Shared;
use axum::Router;
use axum::middleware::from_fn_with_state;
use tower_http::compression::CompressionLayer;

/// The complete application router.
pub fn router(state: Shared) -> Router {
    // JSON endpoints: gzip-compressed.
    let json = Router::new()
        .merge(session::routes())
        .merge(nodes::routes())
        .merge(admin::routes())
        .merge(preview::json_routes())
        .merge(index::routes())
        .merge(search::routes())
        .merge(storage::routes())
        .merge(fileops::routes())
        .merge(trash::routes())
        .merge(audit::routes())
        .merge(library::routes())
        .merge(prefs::routes())
        .merge(transfers::routes());
    let json = json.layer(CompressionLayer::new());

    // Raw bytes and zips: never compressed.
    let streams = Router::new()
        .merge(download::routes())
        .merge(zip::routes())
        .merge(preview::stream_routes())
        .merge(preview_media::routes())
        // Request bodies are streamed to the agent; answers are small JSON.
        .merge(upload::routes())
        .merge(text::routes());

    // Everything under /api/v1 goes through the CSRF + session guard.
    let api = Router::new()
        .merge(json)
        .merge(streams)
        .layer(from_fn_with_state(state.clone(), api_guard))
        // Outermost: file changes that outlive their request are counted
        // for a clean shutdown (`fileops::detached`).
        .layer(from_fn_with_state(
            state.clone(),
            crate::fileops::scope_work,
        ));

    Router::new()
        .merge(api)
        .merge(agent::routes())
        .merge(agent_pull::routes())
        .fallback(ui::fallback)
        .with_state(state)
}
