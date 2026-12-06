//! Folder creation, rename, copy, move, trash and delete (`fs.write`).

use super::extract::ApiJson;
use super::library::{drop_paths, rewrite_paths};
use super::nodes::resolve_node;
use crate::error::{ApiErr, ApiResult};
use crate::fileops::{audit_file, audit_file_to, detached, location, node_writable, write_request};
use crate::nodes::NodeRow;
use crate::state::{AppState, Shared};
use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use keepnet_proto::agent::write::{TransferOp, WriteRequest, WriteResponse};
use keepnet_proto::api::{
    BatchResponse, ConflictMode, CopyMoveRequest, ItemResult, ItemStatus, MAX_BATCH_ITEMS,
    MkdirRequest, PathsRequest, RenameEntryRequest, StatResponse,
};
use keepnet_proto::{ErrorBody, ErrorCode, names, path, routes};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::NODE_MKDIR, post(mkdir))
        .route(routes::NODE_RENAME, post(rename))
        .route(routes::NODE_COPY, post(copy))
        .route(routes::NODE_MOVE, post(move_items))
        .route(routes::NODE_TRASH, post(trash))
        .route(routes::NODE_DELETE, post(delete))
}

/// Resolves a node for a file change: it must be online with `fs.write`.
pub async fn writable_node(state: &Shared, name: &str) -> ApiResult<NodeRow> {
    let row = resolve_node(state, name).await?;
    require_writable(state, &row)?;
    Ok(row)
}

pub fn require_writable(state: &AppState, row: &NodeRow) -> ApiResult<()> {
    if !state.agents.is_online(&row.id) {
        return Err(ApiErr::new(
            ErrorCode::NodeOffline,
            format!("{} is offline", row.name),
        ));
    }
    if !node_writable(state, &row.id) {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            format!(
                "the agent on {} can't change files; update it to a newer version",
                row.name
            ),
        ));
    }
    Ok(())
}

pub fn is_windows(row: &NodeRow) -> bool {
    row.os == "windows"
}

/// The conflict mode as the audit detail shows it: `replace` says what
/// happens to an item that was in the way, so the Activity page does too.
pub fn conflict_detail(mode: ConflictMode) -> &'static str {
    match mode {
        ConflictMode::Replace => "replace; any existing item went to the trash",
        other => conflict_name(other),
    }
}

pub fn conflict_name(mode: ConflictMode) -> &'static str {
    match mode {
        ConflictMode::Ask => "ask",
        ConflictMode::Replace => "replace",
        ConflictMode::KeepBoth => "keep_both",
        ConflictMode::Skip => "skip",
    }
}

fn unexpected(other: WriteResponse) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Internal,
        format!("unexpected answer from the agent: {other:?}"),
    )
}

/// Checks a batch's size.
pub fn check_batch(len: usize, what: &str) -> ApiResult<()> {
    if len == 0 {
        return Err(ApiErr::invalid(format!("{what} is empty")));
    }
    if len > MAX_BATCH_ITEMS {
        return Err(ApiErr::invalid(format!(
            "too many items (at most {MAX_BATCH_ITEMS} per request)"
        )));
    }
    Ok(())
}

pub fn failed(source: &str, error: ErrorBody) -> ItemResult {
    ItemResult {
        source: source.to_string(),
        status: ItemStatus::Failed,
        entry: None,
        existing: None,
        trash_item: None,
        error: Some(error),
    }
}

pub fn done(source: &str) -> ItemResult {
    ItemResult {
        source: source.to_string(),
        status: ItemStatus::Done,
        entry: None,
        existing: None,
        trash_item: None,
        error: None,
    }
}

/// Runs a database change on pins and recent rows after a file change.
/// Failing to keep them in step is logged, never fatal: the file change
/// already happened.
async fn adjust_library(
    state: &AppState,
    node_id: &str,
    f: impl FnOnce(&rusqlite::Connection, &str) -> rusqlite::Result<()> + Send + 'static,
) {
    let node_id = node_id.to_string();
    if let Err(e) = state.db.call(move |c| f(c, &node_id)).await {
        tracing::warn!("could not update pins and recent files: {e}");
    }
}

async fn mkdir(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<MkdirRequest>,
) -> ApiResult<Json<StatResponse>> {
    let row = writable_node(&state, &node).await?;
    let wire = path::normalize(&req.path).map_err(|e| ApiErr::invalid(e.to_string()))?;
    let Some(_parent) = path::parent(&wire) else {
        return Err(ApiErr::invalid("choose a name for the new folder"));
    };
    names::validate_name(path::file_name(&wire), is_windows(&row)).map_err(ApiErr::invalid)?;
    let target = location(&row.name, &wire);
    detached(async move {
        match write_request(&state, &row.id, WriteRequest::Mkdir { path: wire }).await {
            Ok(WriteResponse::Done { entry }) => {
                audit_file(&state, "file.mkdir", &target, Ok(()), "").await;
                Ok(Json(StatResponse {
                    node: row.name,
                    entry,
                }))
            }
            Ok(other) => Err(unexpected(other).into()),
            Err(e) => {
                audit_file(&state, "file.mkdir", &target, Err(&e), "").await;
                Err(e.into())
            }
        }
    })
    .await
}

async fn rename(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<RenameEntryRequest>,
) -> ApiResult<Json<StatResponse>> {
    let row = writable_node(&state, &node).await?;
    let wire = path::normalize(&req.path).map_err(|e| ApiErr::invalid(e.to_string()))?;
    if path::parent(&wire).is_none() {
        return Err(ApiErr::invalid("the root can't be renamed"));
    }
    names::validate_name(&req.new_name, is_windows(&row)).map_err(ApiErr::invalid)?;
    let target = location(&row.name, &wire);
    let detail = format!("to {}", req.new_name);
    let request = WriteRequest::Rename {
        path: wire.clone(),
        new_name: req.new_name,
    };
    detached(async move {
        match write_request(&state, &row.id, request).await {
            Ok(WriteResponse::Done { entry }) => {
                let dest = location(&row.name, &entry.path);
                audit_file_to(&state, "file.rename", &target, Ok(()), &detail, Some(&dest)).await;
                let new = entry.path.clone();
                adjust_library(&state, &row.id, move |c, id| {
                    rewrite_paths(c, id, &wire, &new)
                })
                .await;
                Ok(Json(StatResponse {
                    node: row.name,
                    entry,
                }))
            }
            Ok(other) => Err(unexpected(other).into()),
            Err(e) => {
                audit_file(&state, "file.rename", &target, Err(&e), &detail).await;
                Err(e.into())
            }
        }
    })
    .await
}

async fn copy(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<CopyMoveRequest>,
) -> ApiResult<Json<BatchResponse>> {
    transfer(state, node, req, TransferOp::Copy).await
}

async fn move_items(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<CopyMoveRequest>,
) -> ApiResult<Json<BatchResponse>> {
    transfer(state, node, req, TransferOp::Move).await
}

async fn transfer(
    state: Shared,
    node: String,
    req: CopyMoveRequest,
    op: TransferOp,
) -> ApiResult<Json<BatchResponse>> {
    let row = writable_node(&state, &node).await?;
    check_batch(req.sources.len(), "sources")?;
    let dest = path::normalize(&req.dest_dir).map_err(|e| ApiErr::invalid(e.to_string()))?;
    detached(async move { Ok(Json(run_transfer(&state, row, req, dest, op).await)) }).await
}

/// The items of a copy or move, one agent request each. Runs detached.
async fn run_transfer(
    state: &AppState,
    row: NodeRow,
    req: CopyMoveRequest,
    dest: String,
    op: TransferOp,
) -> BatchResponse {
    let mode = req.conflict.unwrap_or_default();
    let (action, verb) = match op {
        TransferOp::Copy => ("file.copy", "copy"),
        TransferOp::Move => ("file.move", "move"),
    };
    let mut results = Vec::with_capacity(req.sources.len());
    for raw in &req.sources {
        let target = location(&row.name, raw);
        let source = match path::normalize(raw) {
            Ok(p) => p,
            Err(e) => {
                let err = ErrorBody::new(ErrorCode::InvalidRequest, e.to_string());
                audit_file(state, action, &target, Err(&err), "").await;
                results.push(failed(raw, err));
                continue;
            }
        };
        let target = location(&row.name, &source);
        let detail = format!(
            "to {} ({})",
            location(&row.name, &dest),
            conflict_name(mode)
        );
        let into_itself = dest == source || dest.starts_with(&format!("{source}/"));
        if into_itself || path::parent(&source).is_none() {
            let message = if into_itself {
                format!("can't {verb} a folder into itself")
            } else {
                format!("can't {verb} the root")
            };
            let err = ErrorBody::new(ErrorCode::InvalidRequest, message);
            audit_file(state, action, &target, Err(&err), &detail).await;
            results.push(failed(raw, err));
            continue;
        }
        let request = WriteRequest::Transfer {
            transfer_op: op,
            source: source.clone(),
            dest_dir: dest.clone(),
            conflict: mode,
        };
        let result = match write_request(state, &row.id, request).await {
            Ok(WriteResponse::Done { entry }) => {
                let detail = format!(
                    "to {} ({})",
                    location(&row.name, &entry.path),
                    conflict_detail(mode)
                );
                let dest = location(&row.name, &entry.path);
                audit_file_to(state, action, &target, Ok(()), &detail, Some(&dest)).await;
                if op == TransferOp::Move {
                    let new = entry.path.clone();
                    adjust_library(state, &row.id, move |c, id| {
                        rewrite_paths(c, id, &source, &new)
                    })
                    .await;
                }
                ItemResult {
                    entry: Some(entry),
                    ..done(raw)
                }
            }
            Ok(WriteResponse::Conflict { existing }) => ItemResult {
                status: ItemStatus::Conflict,
                existing: Some(existing),
                ..done(raw)
            },
            Ok(WriteResponse::Skipped { existing }) => ItemResult {
                status: ItemStatus::Skipped,
                existing: Some(existing),
                ..done(raw)
            },
            Ok(other) => {
                let err = unexpected(other);
                audit_file(state, action, &target, Err(&err), &detail).await;
                failed(raw, err)
            }
            Err(e) => {
                audit_file(state, action, &target, Err(&e), &detail).await;
                failed(raw, e)
            }
        };
        results.push(result);
    }
    BatchResponse {
        node: row.name,
        results,
    }
}

async fn trash(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<PathsRequest>,
) -> ApiResult<Json<BatchResponse>> {
    remove_batch(state, node, req, false).await
}

async fn delete(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<PathsRequest>,
) -> ApiResult<Json<BatchResponse>> {
    remove_batch(state, node, req, true).await
}

/// Trash (`permanent` false) or delete permanently, item by item.
async fn remove_batch(
    state: Shared,
    node: String,
    req: PathsRequest,
    permanent: bool,
) -> ApiResult<Json<BatchResponse>> {
    let row = writable_node(&state, &node).await?;
    check_batch(req.paths.len(), "paths")?;
    detached(async move { Ok(Json(run_remove(&state, row, req, permanent).await)) }).await
}

/// The items of a trash or permanent delete. Runs detached.
async fn run_remove(
    state: &AppState,
    row: NodeRow,
    req: PathsRequest,
    permanent: bool,
) -> BatchResponse {
    let action = if permanent {
        "file.delete"
    } else {
        "file.trash"
    };
    let mut results = Vec::with_capacity(req.paths.len());
    for raw in &req.paths {
        let wire = match path::normalize(raw) {
            Ok(p) if path::parent(&p).is_some() => p,
            Ok(_) => {
                let err = ErrorBody::new(ErrorCode::InvalidRequest, "the root can't be removed");
                audit_file(state, action, &location(&row.name, raw), Err(&err), "").await;
                results.push(failed(raw, err));
                continue;
            }
            Err(e) => {
                let err = ErrorBody::new(ErrorCode::InvalidRequest, e.to_string());
                audit_file(state, action, &location(&row.name, raw), Err(&err), "").await;
                results.push(failed(raw, err));
                continue;
            }
        };
        let target = location(&row.name, &wire);
        let request = if permanent {
            WriteRequest::Delete { path: wire.clone() }
        } else {
            WriteRequest::Trash { path: wire.clone() }
        };
        let result = match write_request(state, &row.id, request).await {
            Ok(WriteResponse::Trashed { item }) if !permanent => {
                audit_file(
                    state,
                    action,
                    &target,
                    Ok(()),
                    &format!("trash entry {}", item.id),
                )
                .await;
                forget(state, &row.id, &wire).await;
                ItemResult {
                    trash_item: Some(item),
                    ..done(raw)
                }
            }
            Ok(WriteResponse::Ack) if permanent => {
                audit_file(state, action, &target, Ok(()), "").await;
                forget(state, &row.id, &wire).await;
                done(raw)
            }
            Ok(other) => {
                let err = unexpected(other);
                audit_file(state, action, &target, Err(&err), "").await;
                failed(raw, err)
            }
            Err(e) => {
                audit_file(state, action, &target, Err(&e), "").await;
                failed(raw, e)
            }
        };
        results.push(result);
    }
    BatchResponse {
        node: row.name,
        results,
    }
}

async fn forget(state: &AppState, node_id: &str, wire: &str) {
    let wire = wire.to_string();
    adjust_library(state, node_id, move |c, id| drop_paths(c, id, &wire)).await;
}
