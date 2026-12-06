//! `/api/v1/index` endpoints (M2): indexer status, settings and rescans.
//!
//! Every route sits behind the API guard (session and, for mutations, the
//! CSRF header). Settings changes and rescans go in the audit log.

use super::extract::ApiJson;
use crate::audit;
use crate::auth::AuthUser;
use crate::error::{ApiErr, ApiResult};
use crate::index::{ingest, settings};
use crate::nodes::{self, NodeRow};
use crate::state::Shared;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use keepnet_proto::agent::index::{CAP_INDEX, IndexRequest, IndexResponse};
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::api::{
    IndexSettingsView, IndexStatusList, NodeIndexSettings, NodeIndexStatus, UpdateIgnoreRequest,
    UpdateNetworkMountsRequest,
};
use keepnet_proto::{ErrorCode, ignore, routes};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::INDEX_STATUS, get(status))
        .route(routes::INDEX_SETTINGS, get(get_settings))
        .route(routes::INDEX_IGNORE, put(put_ignore))
        .route(routes::INDEX_NODE_NETWORK_MOUNTS, put(put_network_mounts))
        .route(routes::INDEX_NODE_RESCAN, post(rescan))
}

async fn status(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
) -> ApiResult<Json<IndexStatusList>> {
    let (rows, node_rows) = state
        .db
        .call(|c| Ok((nodes::all(c)?, settings::all_node_rows(c)?)))
        .await?;
    let updates = ingest::last_updates(&state.index).await?;
    let online = state.agents.online_ids();
    let mut out = Vec::with_capacity(rows.len());
    for n in rows {
        let extra = node_rows.get(&n.id);
        let live_support = state
            .agents
            .get(&n.id)
            .is_some_and(|h| h.hello.capabilities.iter().any(|c| c.as_str() == CAP_INDEX));
        let entries = if updates.contains_key(&n.id) {
            ingest::entry_count(&state.index, &state.index_counts, &n.id).await?
        } else {
            0
        };
        out.push(NodeIndexStatus {
            node_id: n.id.clone(),
            node: n.name.clone(),
            online: online.contains(&n.id),
            supported: live_support || extra.is_some_and(|e| e.supported),
            entries,
            last_update_ms: updates.get(&n.id).copied(),
            agent: extra.and_then(|e| e.status.clone()),
        });
    }
    Ok(Json(IndexStatusList { nodes: out }))
}

async fn settings_view(state: &Shared) -> ApiResult<IndexSettingsView> {
    let (ignore, rows, node_rows) = state
        .db
        .call(|c| {
            Ok((
                settings::ignore_list(c)?,
                nodes::all(c)?,
                settings::all_node_rows(c)?,
            ))
        })
        .await?;
    let nodes = rows
        .into_iter()
        .map(|n| {
            let (reported, opted) = match node_rows.get(&n.id) {
                Some(e) => (
                    e.status
                        .as_ref()
                        .map(|s| s.network_mounts.clone())
                        .unwrap_or_default(),
                    e.network_mounts.clone(),
                ),
                None => (Vec::new(), Vec::new()),
            };
            NodeIndexSettings {
                node_id: n.id,
                node: n.name,
                network_mounts: settings::merge_mounts(&reported, &opted),
            }
        })
        .collect();
    Ok(IndexSettingsView {
        ignore,
        default_ignore: settings::default_ignore(),
        nodes,
    })
}

async fn get_settings(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
) -> ApiResult<Json<IndexSettingsView>> {
    Ok(Json(settings_view(&state).await?))
}

async fn put_ignore(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    ApiJson(req): ApiJson<UpdateIgnoreRequest>,
) -> ApiResult<Json<IndexSettingsView>> {
    ignore::validate_list(&req.ignore).map_err(ApiErr::invalid)?;
    let list = req.ignore;
    let detail = format!("{} pattern(s)", list.len());
    state
        .db
        .call(move |c| settings::set_ignore_list(c, &list))
        .await?;
    audit::record(
        &state.db,
        "owner",
        "index.settings_changed",
        "ignore",
        "ok",
        &detail,
    )
    .await;
    // Every connected agent rescans what the new list affects.
    state.index_sync.settings_changed_all();
    Ok(Json(settings_view(&state).await?))
}

async fn node_by_id(state: &Shared, id: &str) -> ApiResult<NodeRow> {
    let id = id.to_string();
    state
        .db
        .call(move |c| nodes::by_id(c, &id))
        .await?
        .ok_or_else(|| ApiErr::new(ErrorCode::NodeNotFound, "no such node"))
}

async fn put_network_mounts(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    Path(id): Path<String>,
    ApiJson(req): ApiJson<UpdateNetworkMountsRequest>,
) -> ApiResult<Json<IndexSettingsView>> {
    let node = node_by_id(&state, &id).await?;
    let mounts = settings::validate_mounts(&req.enabled).map_err(ApiErr::invalid)?;
    let (nid, list) = (node.id.clone(), mounts.clone());
    state
        .db
        .call(move |c| settings::set_network_mounts(c, &nid, &list))
        .await?;
    audit::record(
        &state.db,
        "owner",
        "index.settings_changed",
        &node.name,
        "ok",
        &format!("network mounts: {}", mounts.join(", ")),
    )
    .await;
    state.index_sync.settings_changed(&node.id);
    Ok(Json(settings_view(&state).await?))
}

async fn rescan(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let node = node_by_id(&state, &id).await?;
    let Some(handle) = state.agents.get(&node.id) else {
        return Err(ApiErr::new(
            ErrorCode::NodeOffline,
            format!("{} is offline", node.name),
        ));
    };
    if !handle
        .hello
        .capabilities
        .iter()
        .any(|c| c.as_str() == CAP_INDEX)
    {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            format!("the agent on {} doesn't support indexing", node.name),
        ));
    }
    let outcome = match handle.request_stream(AgentRequest::Index(IndexRequest::FullRescan)) {
        Ok(s) => s.single().await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(AgentResponse::Index(IndexResponse::Ack)) => {
            audit::record(&state.db, "owner", "index.rescan", &node.name, "ok", "").await;
            Ok(StatusCode::NO_CONTENT)
        }
        Ok(other) => {
            tracing::warn!(node = %node.name, "unexpected answer to a rescan request: {other:?}");
            Err(ApiErr::new(
                ErrorCode::Internal,
                "the agent gave an unexpected answer",
            ))
        }
        Err(e) => {
            let code = serde_json::to_value(e.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "error".into());
            audit::record(&state.db, "owner", "index.rescan", &node.name, &code, "").await;
            Err(e.into())
        }
    }
}
