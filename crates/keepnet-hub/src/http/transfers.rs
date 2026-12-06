//! Transfers between nodes (M5): create, list, cancel, pause, resume, retry
//! and resolve conflicts. Routes are `routes::TRANSFERS` and friends; the
//! jobs themselves run in `crate::transfer_jobs`, detached from these
//! requests.

use super::extract::ApiJson;
use super::fileops::check_batch;
use super::nodes::resolve_node;
use crate::error::{ApiErr, ApiResult};
use crate::nodes::NodeRow;
use crate::state::Shared;
use crate::transfer_jobs::{NewJob, NodeRef};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use keepnet_proto::agent::{CAP_FS_WRITE, CAP_HASH};
use keepnet_proto::api::{
    ConflictMode, CreateTransferRequest, ResolveTransferRequest, TransferJob, TransferList,
};
use keepnet_proto::{ErrorCode, names, path, routes};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::TRANSFERS, get(list).post(create))
        // Registered before the `{id}` routes so that "clear" is not an id.
        .route(routes::TRANSFERS_CLEAR, post(clear))
        .route(routes::TRANSFER, get(show).delete(remove))
        .route(routes::TRANSFER_CANCEL, post(cancel))
        .route(routes::TRANSFER_PAUSE, post(pause))
        .route(routes::TRANSFER_RESUME, post(resume))
        .route(routes::TRANSFER_RETRY, post(retry))
        .route(routes::TRANSFER_RESOLVE, post(resolve))
}

fn node_ref(row: &NodeRow) -> NodeRef {
    NodeRef {
        id: row.id.clone(),
        name: row.name.clone(),
        os: row.os.clone(),
    }
}

fn has_cap(state: &Shared, node_id: &str, cap: &str) -> bool {
    state
        .agents
        .get(node_id)
        .is_some_and(|h| h.hello.capabilities.iter().any(|c| c == cap))
}

async fn list(State(state): State<Shared>) -> ApiResult<Json<TransferList>> {
    Ok(Json(TransferList {
        jobs: state.transfer_jobs.list(&state).await,
    }))
}

async fn create(
    State(state): State<Shared>,
    ApiJson(req): ApiJson<CreateTransferRequest>,
) -> ApiResult<(StatusCode, Json<TransferJob>)> {
    check_batch(req.sources.len(), "sources")?;
    if req.source_node == req.dest_node {
        return Err(ApiErr::invalid(
            "choose two different nodes; within one node, copy and move work directly",
        ));
    }
    let source = resolve_node(&state, &req.source_node).await?;
    let dest = resolve_node(&state, &req.dest_node).await?;
    let dest_dir = path::normalize(&req.dest_dir).map_err(|e| ApiErr::invalid(e.to_string()))?;
    let dest_windows = dest.os == "windows";
    let mut sources = Vec::with_capacity(req.sources.len());
    for raw in &req.sources {
        let wire = path::normalize(raw).map_err(|e| ApiErr::invalid(e.to_string()))?;
        if path::parent(&wire).is_none() {
            return Err(ApiErr::invalid("the root can't be copied or moved"));
        }
        names::validate_name(path::file_name(&wire), dest_windows).map_err(|why| {
            ApiErr::invalid(format!(
                "“{}” can't be copied to {}. {why}",
                path::file_name(&wire),
                dest.name
            ))
        })?;
        sources.push(wire);
    }
    reject_overlapping(&sources, source.os == "windows")?;
    for row in [&source, &dest] {
        if !state.agents.is_online(&row.id) {
            return Err(ApiErr::new(
                ErrorCode::NodeOffline,
                format!("{} is offline.", row.name),
            ));
        }
    }
    if !has_cap(&state, &source.id, CAP_HASH) {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            format!(
                "The agent on {} can't send copies to other nodes. Update it.",
                source.name
            ),
        ));
    }
    if !has_cap(&state, &dest.id, CAP_HASH) || !has_cap(&state, &dest.id, CAP_FS_WRITE) {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            format!(
                "The agent on {} can't receive copies from other nodes. Update it.",
                dest.name
            ),
        ));
    }
    let job = state
        .transfer_jobs
        .create(
            &state,
            NewJob {
                kind: req.kind,
                source: node_ref(&source),
                dest: node_ref(&dest),
                dest_dir,
                sources,
                conflict: req.conflict.unwrap_or_default(),
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(job)))
}

/// Two sources that are the same path, or one inside the other, can't be
/// copied together: a move would trash the inner item's source with the
/// outer one, and a replace would trash its own first copy.
fn reject_overlapping(sources: &[String], case_insensitive: bool) -> Result<(), ApiErr> {
    let key = |s: &str| {
        if case_insensitive {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    let keys: Vec<String> = sources.iter().map(|s| key(s)).collect();
    for (i, a) in keys.iter().enumerate() {
        for (j, b) in keys.iter().enumerate() {
            if i == j {
                continue;
            }
            if a == b && i < j {
                return Err(ApiErr::invalid(format!(
                    "“{}” is listed twice.",
                    path::file_name(&sources[i])
                )));
            }
            if b.len() > a.len()
                && b.starts_with(a.as_str())
                && (a == "/" || b.as_bytes()[a.len()] == b'/')
            {
                return Err(ApiErr::invalid(format!(
                    "“{}” is inside “{}”, which is copied too.",
                    path::file_name(&sources[j]),
                    path::file_name(&sources[i])
                )));
            }
        }
    }
    Ok(())
}

async fn show(State(state): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<TransferJob>> {
    Ok(Json(state.transfer_jobs.get(&state, &id).await?))
}

async fn remove(State(state): State<Shared>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    state.transfer_jobs.delete(&state, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear(State(state): State<Shared>) -> ApiResult<StatusCode> {
    state.transfer_jobs.clear(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<TransferJob>> {
    Ok(Json(state.transfer_jobs.cancel(&state, &id).await?))
}

async fn pause(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<TransferJob>> {
    Ok(Json(state.transfer_jobs.pause(&state, &id).await?))
}

async fn resume(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<TransferJob>> {
    Ok(Json(state.transfer_jobs.resume(&state, &id).await?))
}

async fn retry(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<TransferJob>> {
    Ok(Json(state.transfer_jobs.retry(&state, &id).await?))
}

async fn resolve(
    State(state): State<Shared>,
    Path(id): Path<String>,
    ApiJson(req): ApiJson<ResolveTransferRequest>,
) -> ApiResult<Json<TransferJob>> {
    if req.answers.iter().any(|a| a.conflict == ConflictMode::Ask) {
        return Err(ApiErr::invalid(
            "an answer must be replace, keep_both or skip",
        ));
    }
    let answers: Vec<(String, ConflictMode)> = req
        .answers
        .into_iter()
        .map(|a| (a.source, a.conflict))
        .collect();
    Ok(Json(
        state.transfer_jobs.resolve(&state, &id, &answers).await?,
    ))
}
