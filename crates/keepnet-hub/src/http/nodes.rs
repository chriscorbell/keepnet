//! Node list, folder listing and stat.

use super::extract::ApiQuery;
use crate::error::{ApiErr, ApiResult};
use crate::index;
use crate::nodes::{self, NodeRow};
use crate::state::Shared;
use crate::util::now_ms;
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use keepnet_proto::api::{DetailsResponse, ListResponse, NodeList, StatResponse};
use keepnet_proto::{ErrorCode, path};
use serde::Deserialize;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(keepnet_proto::routes::NODES, get(list_nodes))
        .route(keepnet_proto::routes::NODE_LIST, get(list_dir))
        .route(keepnet_proto::routes::NODE_STAT, get(stat))
        .route(keepnet_proto::routes::NODE_DETAILS, get(details))
}

/// Looks a node up by its URL name.
pub async fn resolve_node(state: &Shared, name: &str) -> ApiResult<NodeRow> {
    let name = name.to_string();
    state
        .db
        .call(move |c| nodes::by_name(c, &name))
        .await?
        .ok_or_else(|| ApiErr::new(ErrorCode::NodeNotFound, "no such node"))
}

#[derive(Deserialize)]
pub struct PathQuery {
    path: Option<String>,
}

/// Normalizes a client-supplied wire path.
pub fn normalize_query_path(raw: Option<&str>) -> ApiResult<String> {
    path::normalize(raw.unwrap_or("/")).map_err(|e| ApiErr::invalid(e.to_string()))
}

/// The node's summary with what only the live connection knows: whether
/// its agent supports file changes and which paths it keeps read-only.
pub fn live_summary(state: &Shared, row: &NodeRow, now: i64) -> keepnet_proto::api::NodeSummary {
    let agent = state.agents.get(&row.id);
    let mut summary = row.summary(agent.is_some(), now);
    if let Some(agent) = agent {
        summary.writable = agent
            .hello
            .capabilities
            .iter()
            .any(|c| c == keepnet_proto::agent::CAP_FS_WRITE);
        if summary.writable {
            summary.read_only_paths = agent.hello.read_only_paths.clone();
        }
        summary.transfers = agent
            .hello
            .capabilities
            .iter()
            .any(|c| c == keepnet_proto::agent::CAP_HASH);
    }
    summary
}

async fn list_nodes(State(state): State<Shared>) -> ApiResult<Json<NodeList>> {
    let rows = state.db.call(|c| nodes::all(c)).await?;
    let now = now_ms();
    Ok(Json(NodeList {
        nodes: rows.iter().map(|r| live_summary(&state, r, now)).collect(),
    }))
}

async fn list_dir(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiQuery(q): ApiQuery<PathQuery>,
) -> ApiResult<Json<ListResponse>> {
    let row = resolve_node(&state, &node).await?;
    let wire = normalize_query_path(q.path.as_deref())?;
    if !state.agents.is_online(&row.id) {
        // Offline: answer from the index, if the folder is in it.
        let entries = index::browse::list_dir(&state.index, &row.id, &row.name, &wire).await?;
        return Ok(Json(ListResponse {
            node: row.name,
            path: wire,
            entries,
            cached: true,
        }));
    }
    let entries = state.agents.list_dir(&row.id, &wire).await?;
    Ok(Json(ListResponse {
        node: row.name,
        path: wire,
        entries,
        cached: false,
    }))
}

async fn stat(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiQuery(q): ApiQuery<PathQuery>,
) -> ApiResult<Json<StatResponse>> {
    let row = resolve_node(&state, &node).await?;
    let wire = normalize_query_path(q.path.as_deref())?;
    if !state.agents.is_online(&row.id)
        && let Some(entry) = index::browse::stat(&state.index, &row.id, &wire).await
    {
        return Ok(Json(StatResponse {
            node: row.name,
            entry,
        }));
    }
    let entry = state.agents.stat(&row.id, &wire).await?;
    Ok(Json(StatResponse {
        node: row.name,
        entry,
    }))
}

/// The Details pane's data: the entry and, from an agent that can say, its
/// creation time, owner, permissions and a folder's item count. Offline nodes
/// answer from the index without details.
async fn details(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiQuery(q): ApiQuery<PathQuery>,
) -> ApiResult<Json<DetailsResponse>> {
    let row = resolve_node(&state, &node).await?;
    let wire = normalize_query_path(q.path.as_deref())?;
    if !state.agents.is_online(&row.id)
        && let Some(entry) = index::browse::stat(&state.index, &row.id, &wire).await
    {
        return Ok(Json(DetailsResponse {
            node: row.name,
            entry,
            details: None,
            cached: true,
        }));
    }
    let (entry, details) = state.agents.details(&row.id, &wire).await?;
    Ok(Json(DetailsResponse {
        node: row.name,
        entry,
        details,
        cached: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_paths_are_normalized() {
        assert_eq!(normalize_query_path(None).unwrap(), "/");
        assert_eq!(normalize_query_path(Some("/a//b/")).unwrap(), "/a/b");
        assert_eq!(normalize_query_path(Some("/c:/x")).unwrap(), "/C:/x");
        assert!(normalize_query_path(Some("rel")).is_err());
        assert!(normalize_query_path(Some("/a/../b")).is_err());
    }
}
