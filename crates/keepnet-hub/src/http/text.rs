//! `PUT /api/v1/nodes/{node}/text?path=...`: save a quick text edit. The new
//! contents (bounded) are offered to the agent as a pull; the agent replaces
//! the file atomically after checking it still matches what the editor loaded.

use super::extract::ApiQuery;
use super::nodes::{normalize_query_path, resolve_node};
use crate::error::{ApiErr, ApiResult};
use crate::fileops;
use crate::preview::TEXT_EDIT_MAX_BYTES;
use crate::state::Shared;
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, header};
use axum::routing::put;
use keepnet_proto::agent::write::{FileBaseline, WriteRequest, WriteResponse};
use keepnet_proto::api::{SaveTextQuery, StatResponse};
use keepnet_proto::{ErrorCode, routes};

const ACTION: &str = "file.edit";

pub fn routes() -> Router<Shared> {
    Router::new().route(routes::NODE_TEXT, put(save))
}

fn too_large() -> ApiErr {
    ApiErr::invalid(format!(
        "the file is too large to edit (at most {} bytes)",
        TEXT_EDIT_MAX_BYTES
    ))
}

async fn save(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiQuery(q): ApiQuery<SaveTextQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<StatResponse>> {
    let row = resolve_node(&state, &node).await?;
    let wire = normalize_query_path(Some(&q.path))?;
    let force = q.force == Some(true);
    let expect = if force {
        None
    } else {
        // Both, so the stale check isn't size-only: an edit that keeps the
        // size would slip through otherwise.
        let size = q
            .base_size
            .ok_or_else(|| ApiErr::invalid("base_size is required unless force is set"))?;
        let mtime_ms = q
            .base_mtime_ms
            .ok_or_else(|| ApiErr::invalid("base_mtime_ms is required unless force is set"))?;
        Some(FileBaseline {
            size,
            mtime_ms: Some(mtime_ms),
        })
    };
    if !state.agents.is_online(&row.id) {
        return Err(ApiErr::new(
            ErrorCode::NodeOffline,
            "the node's agent is not connected",
        ));
    }
    if !fileops::node_writable(&state, &row.id) {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "the agent on this node doesn't support file changes; update it",
        ));
    }
    // Refuse early when the client says it is big; the bounded read below
    // covers a missing or wrong Content-Length.
    let announced: Option<u64> = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok());
    if announced.is_some_and(|n| n > TEXT_EDIT_MAX_BYTES) {
        return Err(too_large());
    }
    let bytes = axum::body::to_bytes(body, TEXT_EDIT_MAX_BYTES as usize)
        .await
        .map_err(|_| too_large())?;
    let length = bytes.len() as u64;

    let location = fileops::location(&row.name, &wire);
    // Detached: the replacement is audited even if the browser goes away.
    fileops::detached(async move {
        let (transfer_id, _ticket) = state.pulls.offer(&row.id, Body::from(bytes), length);
        let answer = fileops::write_request(
            &state,
            &row.id,
            WriteRequest::WriteFile {
                path: wire,
                transfer_id,
                length,
                expect,
            },
        )
        .await;
        match answer {
            Ok(WriteResponse::Done { entry }) => {
                let detail = if force {
                    format!("{} bytes, forced", entry.size)
                } else {
                    format!("{} bytes", entry.size)
                };
                fileops::audit_file(&state, ACTION, &location, Ok(()), &detail).await;
                Ok(Json(StatResponse {
                    node: row.name,
                    entry,
                }))
            }
            Ok(other) => Err(ApiErr::new(
                ErrorCode::Internal,
                format!("unexpected answer to a text save: {other:?}"),
            )),
            Err(e) => {
                if !matches!(e.code, ErrorCode::NodeOffline | ErrorCode::Unsupported) {
                    fileops::audit_file(&state, ACTION, &location, Err(&e), "").await;
                }
                Err(e.into())
            }
        }
    })
    .await
}
