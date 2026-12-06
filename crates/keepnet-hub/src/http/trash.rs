//! The trash: listing every node's, restore, purge, empty, and the hourly
//! automatic purge. The trash itself lives on the nodes.

use super::extract::ApiJson;
use super::fileops::{check_batch, done, failed, require_writable, writable_node};
use crate::error::{ApiErr, ApiResult};
use crate::fileops::{audit_file, detached, location, node_writable, write_request};
use crate::nodes::{self, NodeRow};
use crate::state::{AppState, Shared};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::api::{
    BatchResponse, ItemResult, NodeTrash, PurgeResponse, TrashIdsRequest, TrashList,
};
use keepnet_proto::{ErrorBody, ErrorCode, routes};
use std::time::Duration;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::TRASH, get(list))
        .route(routes::NODE_TRASH_RESTORE, post(restore))
        .route(routes::NODE_TRASH_PURGE, post(purge))
        .route(routes::NODE_TRASH_EMPTY, post(empty))
}

/// How long one node may take to list its trash before the page moves on.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// The first automatic purge runs this long after the hub starts.
const FIRST_PURGE_DELAY: Duration = Duration::from_secs(60);
const PURGE_INTERVAL: Duration = Duration::from_secs(3600);
const DAY_MS: i64 = 24 * 3600 * 1000;

async fn list(State(state): State<Shared>) -> ApiResult<Json<TrashList>> {
    let rows = state.db.call(|c| nodes::all(c)).await?;
    let lookups = rows.iter().map(|row| node_trash(&state, row));
    let mut nodes = futures_util::future::join_all(lookups).await;
    nodes.sort_by(|a, b| a.node.cmp(&b.node));
    Ok(Json(TrashList { nodes }))
}

async fn node_trash(state: &AppState, row: &NodeRow) -> NodeTrash {
    let mut out = NodeTrash {
        node: row.name.clone(),
        online: state.agents.is_online(&row.id),
        writable: false,
        items: Vec::new(),
        error: None,
    };
    if !out.online {
        out.error = Some(ErrorBody::new(
            ErrorCode::NodeOffline,
            format!("{} is offline; its trash is on the node", row.name),
        ));
        return out;
    }
    if !node_writable(state, &row.id) {
        out.error = Some(ErrorBody::new(
            ErrorCode::Unsupported,
            format!(
                "the agent on {} doesn't support the trash; update it",
                row.name
            ),
        ));
        return out;
    }
    out.writable = true;
    let asked = tokio::time::timeout(
        LIST_TIMEOUT,
        write_request(state, &row.id, WriteRequest::TrashList),
    )
    .await;
    match asked {
        Ok(Ok(WriteResponse::TrashItems {
            mut items,
            unreadable,
        })) => {
            items.sort_by(|a, b| {
                b.deleted_at_ms
                    .cmp(&a.deleted_at_ms)
                    .then_with(|| a.id.cmp(&b.id))
            });
            out.items = items;
            if !unreadable.is_empty() {
                out.error = Some(ErrorBody::new(
                    ErrorCode::Io,
                    format!(
                        "some trash folders couldn't be read: {}",
                        unreadable.join("; ")
                    ),
                ));
            }
        }
        Ok(Ok(other)) => {
            out.error = Some(ErrorBody::new(
                ErrorCode::Internal,
                format!("unexpected answer from the agent: {other:?}"),
            ));
        }
        Ok(Err(e)) => out.error = Some(e),
        Err(_) => {
            out.error = Some(ErrorBody::new(
                ErrorCode::Timeout,
                format!("{} didn't list its trash in time", row.name),
            ));
        }
    }
    out
}

async fn restore(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<TrashIdsRequest>,
) -> ApiResult<Json<BatchResponse>> {
    let row = writable_node(&state, &node).await?;
    check_batch(req.ids.len(), "ids")?;
    detached(async move { Ok(Json(run_restore(&state, row, req).await)) }).await
}

/// Restores each trash entry in turn. Runs detached.
async fn run_restore(state: &AppState, row: NodeRow, req: TrashIdsRequest) -> BatchResponse {
    let mut results = Vec::with_capacity(req.ids.len());
    for id in &req.ids {
        let result =
            match write_request(state, &row.id, WriteRequest::Restore { id: id.clone() }).await {
                Ok(WriteResponse::Done { entry }) => {
                    audit_file(
                        state,
                        "file.restore",
                        &location(&row.name, &entry.path),
                        Ok(()),
                        "from the trash",
                    )
                    .await;
                    ItemResult {
                        entry: Some(entry),
                        ..done(id)
                    }
                }
                Ok(other) => {
                    let err = ErrorBody::new(
                        ErrorCode::Internal,
                        format!("unexpected answer from the agent: {other:?}"),
                    );
                    audit_file(
                        state,
                        "file.restore",
                        &location(&row.name, id),
                        Err(&err),
                        "",
                    )
                    .await;
                    failed(id, err)
                }
                Err(e) => {
                    audit_file(state, "file.restore", &location(&row.name, id), Err(&e), "").await;
                    failed(id, e)
                }
            };
        results.push(result);
    }
    BatchResponse {
        node: row.name,
        results,
    }
}

async fn purge(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<TrashIdsRequest>,
) -> ApiResult<Json<BatchResponse>> {
    let row = writable_node(&state, &node).await?;
    check_batch(req.ids.len(), "ids")?;
    detached(async move { Ok(Json(run_purge(&state, row, req).await)) }).await
}

/// Purges each trash entry in turn. Runs detached.
async fn run_purge(state: &AppState, row: NodeRow, req: TrashIdsRequest) -> BatchResponse {
    let mut results = Vec::with_capacity(req.ids.len());
    for id in &req.ids {
        let target = location(&row.name, id);
        let result =
            match write_request(state, &row.id, WriteRequest::Purge { id: id.clone() }).await {
                Ok(WriteResponse::Ack) => {
                    audit_file(state, "file.purge", &target, Ok(()), "").await;
                    done(id)
                }
                Ok(other) => {
                    let err = ErrorBody::new(
                        ErrorCode::Internal,
                        format!("unexpected answer from the agent: {other:?}"),
                    );
                    audit_file(state, "file.purge", &target, Err(&err), "").await;
                    failed(id, err)
                }
                Err(e) => {
                    audit_file(state, "file.purge", &target, Err(&e), "").await;
                    failed(id, e)
                }
            };
        results.push(result);
    }
    BatchResponse {
        node: row.name,
        results,
    }
}

async fn empty(
    State(state): State<Shared>,
    Path(node): Path<String>,
) -> ApiResult<Json<PurgeResponse>> {
    let row = writable_node(&state, &node).await?;
    detached(async move {
        match write_request(&state, &row.id, WriteRequest::EmptyTrash).await {
            Ok(WriteResponse::Purged { count }) => {
                audit_file(
                    &state,
                    "trash.empty",
                    &row.name,
                    Ok(()),
                    &format!("{count} {}", plural(count)),
                )
                .await;
                Ok(Json(PurgeResponse { purged: count }))
            }
            Ok(other) => Err(ApiErr::from(ErrorBody::new(
                ErrorCode::Internal,
                format!("unexpected answer from the agent: {other:?}"),
            ))),
            Err(e) => {
                audit_file(&state, "trash.empty", &row.name, Err(&e), "").await;
                Err(e.into())
            }
        }
    })
    .await
}

fn plural(count: u64) -> &'static str {
    if count == 1 { "item" } else { "items" }
}

/// Starts the automatic purge of trash older than `trash_days`: the first
/// pass about a minute after start, then hourly, until the hub shuts down.
pub fn spawn_auto_purge(state: Shared) {
    tokio::spawn(async move {
        let mut wait = FIRST_PURGE_DELAY;
        loop {
            tokio::select! {
                _ = state.shutdown.cancelled() => return,
                _ = tokio::time::sleep(wait) => {}
            }
            // Tracked like a request's change, so a shutdown lets a pass in
            // progress finish (and write its audit rows); none starts after.
            let Some(_working) = state.work.enter() else {
                return;
            };
            purge_expired_now(&state).await;
            wait = PURGE_INTERVAL;
        }
    });
}

/// One automatic purge pass: every online node whose agent supports the
/// trash deletes what was trashed more than `trash_days` ago. Returns how
/// many items were purged in all. Does nothing when `trash_days` is 0.
pub async fn purge_expired_now(state: &AppState) -> u64 {
    let days = state.config.trash_days;
    if days == 0 {
        return 0;
    }
    let rows = match state.db.call(|c| nodes::all(c)).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("automatic trash purge: {e}");
            return 0;
        }
    };
    let mut total = 0;
    for row in rows {
        if require_writable(state, &row).is_err() {
            continue;
        }
        // An age, not a cutoff: the agent compares it with its own clock, which stamped the items.
        let request = WriteRequest::PurgeExpired {
            max_age_ms: i64::from(days) * DAY_MS,
        };
        match write_request(state, &row.id, request).await {
            Ok(WriteResponse::Purged { count }) if count > 0 => {
                total += count;
                audit_file(
                    state,
                    "trash.auto_purge",
                    &row.name,
                    Ok(()),
                    &format!("{count} {} older than {days} days", plural(count)),
                )
                .await;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("automatic trash purge on {}: {e}", row.name);
                audit_file(state, "trash.auto_purge", &row.name, Err(&e), "").await;
            }
        }
    }
    total
}
