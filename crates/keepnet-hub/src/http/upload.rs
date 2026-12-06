//! Resumable uploads. The browser sends a file in chunks; the agent keeps the
//! bytes in a hidden partial file next to the target, so a dropped connection
//! (or a hub restart) resumes from what the agent has fsynced.
//!
//! `POST` opens a session, `PUT ?offset=n` sends the next bytes (the request
//! body is offered to the agent as a pull, never buffered here), `POST
//! .../finish` moves the complete file into place and `DELETE` cancels.

use super::extract::{ApiJson, ApiQuery};
use super::nodes::normalize_query_path;
use crate::error::{ApiErr, ApiResult};
use crate::fileops;
use crate::state::{AppState, Shared};
use crate::util::{now_ms, random_token};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, response::IntoResponse};
use keepnet_proto::agent::write::{WriteRequest, WriteResponse, valid_upload_id};
use keepnet_proto::api::{
    ConflictMode, CreateUploadRequest, CreateUploadResponse, FinishUploadRequest, ItemResult,
    ItemStatus, UploadOpenStatus, UploadSession,
};
use keepnet_proto::{ErrorCode, names, path, routes};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::time::Duration;

/// Sessions untouched for this long are abandoned.
const STALE_AFTER_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How often abandoned sessions are swept, and how long after start the
/// first sweep runs.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);
const FIRST_SWEEP_AFTER: Duration = Duration::from_secs(60);
/// The `finish` body is a tiny JSON object.
const FINISH_BODY_MAX: usize = 4096;

const ACTION: &str = "file.upload";

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::NODE_UPLOADS, post(create))
        .route(routes::UPLOAD, get(status).put(send_chunk).delete(cancel))
        .route(routes::UPLOAD_FINISH, post(finish))
}

/// A row of the `uploads` table with its node's name.
struct Session {
    id: String,
    node_id: String,
    node: String,
    path: String,
    size: u64,
    mtime_ms: Option<i64>,
    conflict: ConflictMode,
}

impl Session {
    fn api(&self, offset: u64) -> UploadSession {
        UploadSession {
            id: self.id.clone(),
            node: self.node.clone(),
            path: self.path.clone(),
            size: self.size,
            offset,
        }
    }
}

fn conflict_str(mode: ConflictMode) -> String {
    serde_json::to_value(mode)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "ask".into())
}

fn conflict_from_str(s: &str) -> ConflictMode {
    serde_json::from_value(serde_json::Value::String(s.to_string())).unwrap_or_default()
}

async fn load_session(state: &AppState, id: &str) -> ApiResult<Session> {
    let id = id.to_string();
    let row = state
        .db
        .call(move |c| {
            c.query_row(
                "SELECT u.id, u.node_id, n.name, u.path, u.size, u.mtime_ms, u.conflict \
                 FROM uploads u JOIN nodes n ON n.id = u.node_id WHERE u.id = ?1",
                [&id],
                |r| {
                    Ok(Session {
                        id: r.get(0)?,
                        node_id: r.get(1)?,
                        node: r.get(2)?,
                        path: r.get(3)?,
                        size: r.get::<_, i64>(4)?.max(0) as u64,
                        mtime_ms: r.get(5)?,
                        conflict: conflict_from_str(&r.get::<_, String>(6)?),
                    })
                },
            )
            .optional()
        })
        .await?;
    row.ok_or_else(|| ApiErr::new(ErrorCode::NotFound, "no such upload"))
}

async fn touch(state: &AppState, id: &str) {
    let id = id.to_string();
    let _ = state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE uploads SET updated_at = ?2 WHERE id = ?1",
                params![id, now_ms()],
            )
        })
        .await;
}

async fn delete_row(state: &AppState, id: &str) {
    let id = id.to_string();
    if let Err(e) = state
        .db
        .call(move |c| c.execute("DELETE FROM uploads WHERE id = ?1", [&id]))
        .await
    {
        tracing::error!("could not delete an upload session: {e}");
    }
}

/// The node must be online and its agent must support `fs.write`.
fn require_writable(state: &AppState, node_id: &str) -> ApiResult<()> {
    if !state.agents.is_online(node_id) {
        return Err(ApiErr::new(
            ErrorCode::NodeOffline,
            "the node's agent is not connected",
        ));
    }
    if !fileops::node_writable(state, node_id) {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "the agent on this node doesn't support file changes; update it",
        ));
    }
    Ok(())
}

fn unexpected(what: &str, got: WriteResponse) -> ApiErr {
    ApiErr::new(
        ErrorCode::Internal,
        format!("unexpected answer to {what}: {got:?}"),
    )
}

async fn create(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiJson(req): ApiJson<CreateUploadRequest>,
) -> ApiResult<Json<CreateUploadResponse>> {
    let row = super::nodes::resolve_node(&state, &node).await?;
    require_writable(&state, &row.id)?;
    let dir = normalize_query_path(Some(&req.dir))?;
    let windows = row.os == "windows";
    if req.relative_path.is_empty() {
        return Err(ApiErr::invalid("the file name is empty"));
    }
    let mut target = dir;
    for seg in req.relative_path.split('/') {
        names::validate_name(seg, windows).map_err(ApiErr::invalid)?;
        target = path::join(&target, seg);
    }
    let conflict = req.conflict.unwrap_or(ConflictMode::Ask);
    let id = random_token(18);
    debug_assert!(valid_upload_id(&id));
    let location = fileops::location(&row.name, &target);
    // Opening and recording the session go together: a browser that gives up
    // in between must not leave a partial file nobody can resume.
    fileops::detached(async move {
        let answer = fileops::write_request(
            &state,
            &row.id,
            WriteRequest::UploadOpen {
                upload_id: id.clone(),
                path: target.clone(),
                size: req.size,
                conflict,
            },
        )
        .await;
        let answer = match answer {
            Ok(a) => a,
            Err(e) => {
                if !matches!(e.code, ErrorCode::NodeOffline | ErrorCode::Unsupported) {
                    fileops::audit_file(&state, ACTION, &location, Err(&e), "open").await;
                }
                return Err(e.into());
            }
        };
        match answer {
            WriteResponse::UploadState { offset } => {
                let (sid, nid, p) = (id.clone(), row.id.clone(), target.clone());
                let (size, mtime, mode) = (req.size, req.mtime_ms, conflict_str(conflict));
                let now = now_ms();
                let inserted = state
                    .db
                    .call(move |c| {
                        c.execute(
                            "INSERT INTO uploads(id, node_id, path, size, mtime_ms, conflict, created_at, updated_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                            params![sid, nid, p, size as i64, mtime, mode, now],
                        )
                    })
                    .await;
                if let Err(e) = inserted {
                    // Don't leave a partial nobody can resume.
                    let _ = fileops::write_request(
                        &state,
                        &row.id,
                        WriteRequest::UploadAbort {
                            upload_id: id,
                            path: target,
                        },
                    )
                    .await;
                    return Err(e.into());
                }
                Ok(Json(CreateUploadResponse {
                    status: UploadOpenStatus::Ready,
                    session: Some(UploadSession {
                        id,
                        node: row.name,
                        path: target,
                        size: req.size,
                        offset,
                    }),
                    existing: None,
                }))
            }
            WriteResponse::Conflict { existing } => Ok(Json(CreateUploadResponse {
                status: UploadOpenStatus::Conflict,
                session: None,
                existing: Some(existing),
            })),
            WriteResponse::Skipped { existing } => Ok(Json(CreateUploadResponse {
                status: UploadOpenStatus::Skipped,
                session: None,
                existing: Some(existing),
            })),
            other => Err(unexpected("opening an upload", other)),
        }
    })
    .await
}

async fn status(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<UploadSession>> {
    let session = load_session(&state, &id).await?;
    let answer = fileops::write_request(
        &state,
        &session.node_id,
        WriteRequest::UploadStatus {
            upload_id: session.id.clone(),
            path: session.path.clone(),
        },
    )
    .await?;
    match answer {
        WriteResponse::UploadState { offset } => Ok(Json(session.api(offset))),
        other => Err(unexpected("an upload status request", other)),
    }
}

#[derive(Deserialize)]
struct ChunkQuery {
    offset: u64,
}

async fn send_chunk(
    State(state): State<Shared>,
    Path(id): Path<String>,
    ApiQuery(q): ApiQuery<ChunkQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<UploadSession>> {
    // The agent needs the length up front, so chunked bodies are refused. A
    // request with neither header has an empty body (RFC 9110).
    let length: u64 = match headers.get(header::CONTENT_LENGTH) {
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| ApiErr::invalid("the Content-Length header is invalid"))?,
        None if headers.contains_key(header::TRANSFER_ENCODING) => {
            return Err(ApiErr::invalid("a Content-Length header is required"));
        }
        None => 0,
    };
    let session = load_session(&state, &id).await?;
    match q.offset.checked_add(length) {
        Some(end) if end <= session.size => {}
        _ => {
            return Err(ApiErr::invalid(
                "the chunk would go past the end of the file",
            ));
        }
    }
    require_writable(&state, &session.node_id)?;
    touch(&state, &session.id).await;

    if length == 0 {
        // Nothing to send; answer with where the agent stands.
        let answer = fileops::write_request(
            &state,
            &session.node_id,
            WriteRequest::UploadStatus {
                upload_id: session.id.clone(),
                path: session.path.clone(),
            },
        )
        .await?;
        return match answer {
            WriteResponse::UploadState { offset } if offset == q.offset => {
                Ok(Json(session.api(offset)))
            }
            WriteResponse::UploadState { .. } => Err(ApiErr::new(
                ErrorCode::RangeNotSatisfiable,
                "the upload is not at that offset",
            )),
            other => Err(unexpected("an upload status request", other)),
        };
    }

    // The offer is withdrawn when the ticket drops, whatever happens next.
    let (transfer_id, _ticket) = state.pulls.offer(&session.node_id, body, length);
    let answer = fileops::write_request(
        &state,
        &session.node_id,
        WriteRequest::UploadChunk {
            upload_id: session.id.clone(),
            path: session.path.clone(),
            transfer_id,
            offset: q.offset,
            length,
        },
    )
    .await?;
    match answer {
        WriteResponse::UploadState { offset } => {
            touch(&state, &session.id).await;
            Ok(Json(session.api(offset)))
        }
        other => Err(unexpected("an upload chunk", other)),
    }
}

async fn finish(
    State(state): State<Shared>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<ItemResult>> {
    let req: FinishUploadRequest = if body.iter().all(u8::is_ascii_whitespace) {
        FinishUploadRequest::default()
    } else if body.len() > FINISH_BODY_MAX {
        return Err(ApiErr::invalid("the request is too large"));
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiErr::invalid(e.to_string()))?
    };
    let session = load_session(&state, &id).await?;
    // Detached: once the agent starts moving the file into place, the answer
    // is audited and the session forgotten whether or not the browser waits.
    fileops::detached(async move { finish_session(&state, session, req).await }).await
}

async fn finish_session(
    state: &AppState,
    session: Session,
    req: FinishUploadRequest,
) -> ApiResult<Json<ItemResult>> {
    let location = fileops::location(&session.node, &session.path);
    let mode = req.conflict.unwrap_or(session.conflict);
    let answer = fileops::write_request(
        state,
        &session.node_id,
        WriteRequest::UploadFinish {
            upload_id: session.id.clone(),
            path: session.path.clone(),
            size: session.size,
            mtime_ms: session.mtime_ms,
            conflict: mode,
        },
    )
    .await;
    let answer = match answer {
        Ok(a) => a,
        Err(e) => {
            if !matches!(e.code, ErrorCode::NodeOffline | ErrorCode::Unsupported) {
                fileops::audit_file(state, ACTION, &location, Err(&e), "finish").await;
            }
            return Err(e.into());
        }
    };
    let item = |status, entry, existing| ItemResult {
        source: session.path.clone(),
        status,
        entry,
        existing,
        trash_item: None,
        error: None,
    };
    match answer {
        WriteResponse::Done { entry } => {
            delete_row(state, &session.id).await;
            let mut detail = format!("{} bytes", entry.size);
            if entry.path != session.path {
                detail.push_str(&format!(", saved as {}", entry.name));
            }
            if mode == ConflictMode::Replace {
                detail.push_str(" (replace; any existing item went to the trash)");
            }
            fileops::audit_file(state, ACTION, &location, Ok(()), &detail).await;
            Ok(Json(item(ItemStatus::Done, Some(entry), None)))
        }
        WriteResponse::Conflict { existing } => {
            touch(state, &session.id).await;
            Ok(Json(item(ItemStatus::Conflict, None, Some(existing))))
        }
        WriteResponse::Skipped { existing } => {
            delete_row(state, &session.id).await;
            Ok(Json(item(ItemStatus::Skipped, None, Some(existing))))
        }
        other => Err(unexpected("finishing an upload", other)),
    }
}

async fn cancel(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let session = load_session(&state, &id).await?;
    // Detached, so the partial and the session row go together.
    fileops::detached(async move {
        let location = fileops::location(&session.node, &session.path);
        let answer = fileops::write_request(
            &state,
            &session.node_id,
            WriteRequest::UploadAbort {
                upload_id: session.id.clone(),
                path: session.path.clone(),
            },
        )
        .await;
        match answer {
            Ok(WriteResponse::Ack) => {}
            Ok(other) => return Err(unexpected("cancelling an upload", other)),
            Err(e) => {
                if !matches!(e.code, ErrorCode::NodeOffline | ErrorCode::Unsupported) {
                    fileops::audit_file(&state, ACTION, &location, Err(&e), "cancel").await;
                }
                return Err(e.into());
            }
        }
        delete_row(&state, &session.id).await;
        crate::audit::record(&state.db, "owner", ACTION, &location, "cancelled", "").await;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Aborts and forgets every session untouched since `cutoff_ms` (Unix ms).
/// A row goes only once its partial file is gone: the agent acknowledged the
/// abort or said it never heard of it. A node that is offline (or can't be
/// told) keeps its row, and the next pass tries again, so no hidden partial
/// stays behind on a node forever. Returns how many sessions were removed.
pub async fn cleanup_stale(state: &AppState, cutoff_ms: i64) -> usize {
    cleanup(state, cutoff_ms, None).await
}

/// [`cleanup_stale`] for one node, run when its agent connects: whatever
/// couldn't be aborted while it was away is retried at once.
pub async fn cleanup_node(state: &AppState, node_id: &str) -> usize {
    cleanup(state, now_ms() - STALE_AFTER_MS, Some(node_id)).await
}

async fn cleanup(state: &AppState, cutoff_ms: i64, only_node: Option<&str>) -> usize {
    let only = only_node.map(str::to_string);
    let rows: Vec<(String, String, String)> = match state
        .db
        .call(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, node_id, path FROM uploads \
                 WHERE updated_at < ?1 AND (?2 IS NULL OR node_id = ?2)",
            )?;
            let rows = stmt
                .query_map(params![cutoff_ms, only], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("could not list stale uploads: {e}");
            return 0;
        }
    };
    let mut removed = 0;
    for (id, node_id, upload_path) in rows {
        if !state.agents.is_online(&node_id) {
            continue;
        }
        let abort = WriteRequest::UploadAbort {
            upload_id: id.clone(),
            path: upload_path,
        };
        match fileops::write_request(state, &node_id, abort).await {
            Ok(WriteResponse::Ack) => {}
            Err(e) if e.code == ErrorCode::NotFound => {}
            // The agent will never remove this partial (its folder became read-only, or the path is
            // no longer acceptable): retrying forever helps nobody.
            Err(e) if matches!(e.code, ErrorCode::ReadOnlyPath | ErrorCode::InvalidRequest) => {
                tracing::warn!("giving up on an abandoned upload's partial file: {e}");
            }
            Ok(other) => {
                tracing::warn!("aborting an abandoned upload: unexpected answer {other:?}");
                continue;
            }
            Err(e) => {
                tracing::warn!("aborting an abandoned upload failed, will retry: {e}");
                continue;
            }
        }
        delete_row(state, &id).await;
        removed += 1;
    }
    removed
}

/// Starts the hourly cleanup of abandoned upload sessions (first run a
/// minute after start).
pub fn spawn_cleanup(state: Shared) {
    tokio::spawn(async move {
        let mut wait = FIRST_SWEEP_AFTER;
        loop {
            tokio::select! {
                _ = state.shutdown.cancelled() => return,
                _ = tokio::time::sleep(wait) => {}
            }
            // Tracked, so a shutdown lets a pass in progress finish; none
            // starts after.
            let Some(_working) = state.work.enter() else {
                return;
            };
            let n = cleanup_stale(&state, now_ms() - STALE_AFTER_MS).await;
            if n > 0 {
                tracing::info!("removed {n} abandoned upload sessions");
            }
            // Agents that stay connected for weeks are swept too, not only
            // when they (re)connect.
            crate::agents::partials::sweep_online(&state).await;
            wait = SWEEP_EVERY;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_modes_round_trip() {
        for mode in [
            ConflictMode::Ask,
            ConflictMode::Replace,
            ConflictMode::KeepBoth,
            ConflictMode::Skip,
        ] {
            assert_eq!(conflict_from_str(&conflict_str(mode)), mode);
        }
        assert_eq!(conflict_str(ConflictMode::KeepBoth), "keep_both");
        assert_eq!(conflict_from_str("garbage"), ConflictMode::Ask);
    }

    #[test]
    fn generated_ids_are_valid_upload_ids() {
        for _ in 0..50 {
            assert!(valid_upload_id(&random_token(18)));
        }
    }
}
