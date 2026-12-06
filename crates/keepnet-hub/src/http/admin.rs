//! Enrollment tokens, node management and the audit log.

use super::extract::{ApiJson, ApiQuery};
use crate::audit;
use crate::auth::AuthUser;
use crate::db::is_unique_violation;
use crate::error::{ApiErr, ApiResult};
use crate::nodes::{self, NodeRow};
use crate::state::Shared;
use crate::util::{now_ms, random_token, sha256_hex};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use keepnet_proto::agent::CLOSE_REVOKED;
use keepnet_proto::api::{
    AuditList, CreateJoinTokenRequest, JoinTokenResponse, NodeSummary, RenameNodeRequest,
};
use keepnet_proto::{ErrorBody, ErrorCode, path, routes};
use rusqlite::{TransactionBehavior, params};
use serde::Deserialize;

/// Join tokens live one hour and work once.
pub const JOIN_TOKEN_TTL_MS: i64 = 3600 * 1000;
pub const JOIN_TOKEN_PREFIX: &str = "kjt_";

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::ADMIN_JOIN_TOKENS, post(create_join_token))
        .route(routes::ADMIN_NODE, patch(rename_node).delete(delete_node))
        .route(routes::ADMIN_NODE_REVOKE, post(revoke_node))
        .route(routes::ADMIN_AUDIT, get(audit_list))
}

/// The command a user runs on the machine to enroll it.
pub fn join_command(public_base: &str, insecure_loopback_http: bool, token: &str) -> String {
    let mut cmd = format!("keepnet-agent join {public_base} --token {token}");
    if insecure_loopback_http {
        cmd.push_str(" --allow-insecure-http");
    }
    cmd
}

async fn create_join_token(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    ApiJson(req): ApiJson<CreateJoinTokenRequest>,
) -> ApiResult<Json<JoinTokenResponse>> {
    let node_name = req
        .node_name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    if let Some(n) = &node_name {
        path::validate_node_name(n).map_err(|e| ApiErr::invalid(e.to_string()))?;
    }
    if node_name.is_some() && req.reenroll_node_id.is_some() {
        return Err(ApiErr::invalid(
            "give either node_name or reenroll_node_id, not both",
        ));
    }
    let reenroll = req.reenroll_node_id.clone();
    let token = format!("{JOIN_TOKEN_PREFIX}{}", random_token(32));
    let hash = sha256_hex(&token);
    let now = now_ms();
    let expires = now + JOIN_TOKEN_TTL_MS;
    let (name, re) = (node_name.clone(), reenroll.clone());
    let outcome: Result<String, ErrorBody> = state
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let target = if let Some(id) = &re {
                match nodes::by_id(&tx, id)? {
                    Some(n) => n.name,
                    None => {
                        return Ok(Err(ErrorBody::new(ErrorCode::NodeNotFound, "no such node to re-enroll")));
                    }
                }
            } else if let Some(n) = &name {
                if nodes::by_name(&tx, n)?.is_some() {
                    return Ok(Err(ErrorBody::new(
                        ErrorCode::Conflict,
                        format!("a node named {n} already exists"),
                    )));
                }
                n.clone()
            } else {
                String::new()
            };
            tx.execute(
                "INSERT INTO join_tokens(token_hash, created_at, expires_at, node_name, reenroll_node_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![hash, now, expires, name, re],
            )?;
            audit::insert(
                &tx,
                "owner",
                if re.is_some() { "node.reenroll_token" } else { "node.join_token" },
                &target,
                "ok",
                "",
            )?;
            tx.commit()?;
            Ok(Ok(target))
        })
        .await?;
    outcome?;
    Ok(Json(JoinTokenResponse {
        join_command: join_command(
            state.config.public_base(),
            state.config.public_url_is_loopback_http(),
            &token,
        ),
        token,
        expires_at_ms: expires,
    }))
}

async fn summary_for(state: &Shared, id: &str) -> ApiResult<NodeSummary> {
    let id = id.to_string();
    let row: NodeRow = state
        .db
        .call({
            let id = id.clone();
            move |c| nodes::by_id(c, &id)
        })
        .await?
        .ok_or_else(|| ApiErr::new(ErrorCode::NodeNotFound, "no such node"))?;
    Ok(crate::http::nodes::live_summary(state, &row, now_ms()))
}

async fn rename_node(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    Path(id): Path<String>,
    ApiJson(req): ApiJson<RenameNodeRequest>,
) -> ApiResult<Json<NodeSummary>> {
    let new_name = req.name.trim().to_string();
    path::validate_node_name(&new_name).map_err(|e| ApiErr::invalid(e.to_string()))?;
    let (nid, name) = (id.clone(), new_name.clone());
    let outcome: Result<String, ErrorBody> = state
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(old) = nodes::by_id(&tx, &nid)? else {
                return Ok(Err(ErrorBody::new(ErrorCode::NodeNotFound, "no such node")));
            };
            match tx.execute(
                "UPDATE nodes SET name = ?2 WHERE id = ?1",
                params![nid, name],
            ) {
                Ok(_) => {}
                Err(e) if is_unique_violation(&e) => {
                    return Ok(Err(ErrorBody::new(
                        ErrorCode::Conflict,
                        format!("a node named {name} already exists"),
                    )));
                }
                Err(e) => return Err(e),
            }
            audit::insert(
                &tx,
                "owner",
                "node.renamed",
                &name,
                "ok",
                &format!("was {}", old.name),
            )?;
            tx.commit()?;
            Ok(Ok(old.name))
        })
        .await?;
    outcome?;
    Ok(Json(summary_for(&state, &id).await?))
}

async fn revoke_node(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<NodeSummary>> {
    let (nid, now) = (id.clone(), now_ms());
    let outcome: Result<String, ErrorBody> = state
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(n) = nodes::by_id(&tx, &nid)? else {
                return Ok(Err(ErrorBody::new(ErrorCode::NodeNotFound, "no such node")));
            };
            tx.execute(
                "UPDATE nodes SET revoked_at = COALESCE(revoked_at, ?2) WHERE id = ?1",
                params![nid, now],
            )?;
            audit::insert(&tx, "owner", "node.revoked", &n.name, "ok", "")?;
            tx.commit()?;
            Ok(Ok(n.name))
        })
        .await?;
    outcome?;
    state.agents.disconnect(
        &id,
        Some(ErrorBody::new(
            ErrorCode::Forbidden,
            "this agent's credential was revoked",
        )),
        CLOSE_REVOKED,
        "revoked",
    );
    Ok(Json(summary_for(&state, &id).await?))
}

async fn delete_node(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let nid = id.clone();
    let outcome: Result<String, ErrorBody> = state
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(n) = nodes::by_id(&tx, &nid)? else {
                return Ok(Err(ErrorBody::new(ErrorCode::NodeNotFound, "no such node")));
            };
            tx.execute("DELETE FROM nodes WHERE id = ?1", [&nid])?;
            audit::insert(&tx, "owner", "node.deleted", &n.name, "ok", "")?;
            tx.commit()?;
            Ok(Ok(n.name))
        })
        .await?;
    outcome?;
    state.agents.disconnect(
        &id,
        Some(ErrorBody::new(
            ErrorCode::Forbidden,
            "this node was removed from the hub",
        )),
        CLOSE_REVOKED,
        "removed",
    );
    // The node's index goes too, in the background: a big index is removed
    // in chunks so other writes keep flowing, and the request needn't wait.
    // (Anything left by an interrupted removal is purged at the next start
    // of an index-capable agent.) Fence first: batches that are still queued
    // for the node must not recreate its index while (or after) it is removed.
    state.index_sync.node_deleted(&id);
    let state2 = state.clone();
    tokio::spawn(async move {
        if let Err(e) =
            crate::index::ingest::remove_node(&state2.index, &state2.index_counts, &id).await
        {
            tracing::warn!("removing a deleted node's index failed: {e}");
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<u32>,
    before: Option<i64>,
}

async fn audit_list(
    State(state): State<Shared>,
    AuthUser(_user): AuthUser,
    ApiQuery(q): ApiQuery<AuditQuery>,
) -> ApiResult<Json<AuditList>> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let before = q.before;
    let entries = state
        .db
        .call(move |c| audit::list(c, limit, before))
        .await?;
    Ok(Json(AuditList { entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_command_shapes() {
        assert_eq!(
            join_command("https://hub.example.lan", false, "kjt_abc"),
            "keepnet-agent join https://hub.example.lan --token kjt_abc"
        );
        assert_eq!(
            join_command("http://127.0.0.1:7340", true, "kjt_abc"),
            "keepnet-agent join http://127.0.0.1:7340 --token kjt_abc --allow-insecure-http"
        );
    }
}
