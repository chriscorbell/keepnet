//! `GET /api/v1/search`.

use super::extract::ApiQuery;
use crate::error::{ApiErr, ApiResult};
use crate::index::search::{SearchError, SearchNode, search_with, validate};
use crate::index::settings;
use crate::nodes;
use crate::state::Shared;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use keepnet_proto::api::{SearchQuery, SearchResponse};
use std::time::Instant;

pub fn routes() -> Router<Shared> {
    Router::new().route(keepnet_proto::routes::SEARCH, get(search_index))
}

/// The palette aborts the request of every earlier keystroke. The server
/// drops this handler's future when the client disconnects, and dropping the
/// search future stops its database work (see `index::search`), so abandoned
/// searches don't pile up on the shared readers.
async fn search_index(
    State(state): State<Shared>,
    ApiQuery(query): ApiQuery<SearchQuery>,
) -> ApiResult<Json<SearchResponse>> {
    let started = Instant::now();
    validate(&query).map_err(ApiErr::invalid)?;
    // The index roots matter only for leaving out what is inside dot folders.
    let nodes = load_nodes(&state, query.exclude_hidden == Some(true)).await?;
    let tuning = state.config.search_tuning.clone();
    let mut resp = search_with(&state.index, &nodes, &query, tuning)
        .await
        .map_err(|e| match e {
            SearchError::Invalid(m) => ApiErr::invalid(m),
            SearchError::Db(e) => ApiErr::from(e),
        })?;
    // Include the node lookup in the time reported.
    resp.took_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    Ok(Json(resp))
}

/// Every node as the index code sees it: its live connection state and, when
/// `want_roots`, the folders its index starts from (they decide what counts
/// as inside a dot folder).
pub(super) async fn load_nodes(state: &Shared, want_roots: bool) -> ApiResult<Vec<SearchNode>> {
    let (rows, mut index_rows) = state
        .db
        .call(move |c| {
            let index_rows = if want_roots {
                settings::all_node_rows(c)?
            } else {
                Default::default()
            };
            Ok((nodes::all(c)?, index_rows))
        })
        .await?;
    let online = state.agents.online_ids();
    Ok(rows
        .into_iter()
        .map(|r| SearchNode {
            online: online.contains(&r.id),
            roots: index_rows
                .remove(&r.id)
                .and_then(|row| row.status)
                .map(|s| s.roots)
                .unwrap_or_default(),
            id: r.id,
            name: r.name,
        })
        .collect())
}
