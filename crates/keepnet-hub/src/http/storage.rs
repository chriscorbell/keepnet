//! `GET /api/v1/storage/largest`: the Storage page's largest files.

use super::extract::ApiQuery;
use super::search::load_nodes;
use crate::error::{ApiErr, ApiResult};
use crate::index::largest::{Cursor, DEFAULT_BUDGET, LargestRequest, largest};
use crate::state::Shared;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use keepnet_proto::ErrorCode;
use keepnet_proto::api::{
    LargestFilesQuery, LargestFilesResponse, STORAGE_DEFAULT_LIMIT, STORAGE_MAX_LIMIT,
};

pub fn routes() -> Router<Shared> {
    Router::new().route(keepnet_proto::routes::STORAGE_LARGEST, get(largest_files))
}

async fn largest_files(
    State(state): State<Shared>,
    ApiQuery(query): ApiQuery<LargestFilesQuery>,
) -> ApiResult<Json<LargestFilesResponse>> {
    let after = match query.cursor.as_deref() {
        None => None,
        Some(raw) => {
            Some(Cursor::decode(raw).ok_or_else(|| ApiErr::invalid("that cursor is not valid"))?)
        }
    };
    let limit = query
        .limit
        .unwrap_or(STORAGE_DEFAULT_LIMIT)
        .clamp(1, STORAGE_MAX_LIMIT) as usize;
    let exclude_hidden = query.exclude_hidden == Some(true);
    let mut nodes = load_nodes(&state, exclude_hidden).await?;
    // Only nodes that still exist are listed: rows of a removed node are
    // never reached because the walk starts from this list.
    if let Some(name) = &query.node {
        nodes.retain(|n| &n.name == name);
        if nodes.is_empty() {
            return Err(ApiErr::new(ErrorCode::NodeNotFound, "no such node"));
        }
    }
    let resp = largest(
        &state.index,
        LargestRequest {
            nodes,
            limit,
            after,
            exclude_hidden,
            budget: DEFAULT_BUDGET,
        },
    )
    .await?;
    Ok(Json(resp))
}
