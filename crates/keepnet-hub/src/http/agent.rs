//! Agent-facing endpoints: join, WebSocket connect and the byte transfer.

use super::extract::ApiJson;
use crate::agents::connection;
use crate::agents::transfers::{Claim, Delivery};
use crate::audit;
use crate::auth::ClientInfo;
use crate::auth::agent::{authenticate, make_credential};
use crate::error::{ApiErr, ApiResult};
use crate::nodes;
use crate::state::Shared;
use crate::util::{now_ms, random_token, sha256_hex};
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use keepnet_proto::agent::CLOSE_REPLACED;
use keepnet_proto::api::{JoinRequest, JoinResponse};
use keepnet_proto::{ErrorBody, ErrorCode, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, path, routes};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::oneshot;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::AGENT_JOIN, post(join))
        .route(routes::AGENT_CONNECT, get(connect))
        .route(routes::AGENT_TRANSFER, post(transfer))
}

/// A node name derived from a hostname that isn't taken yet: `name`,
/// `name-2`, `name-3`, ...
fn unique_node_name(conn: &Connection, hostname: &str) -> rusqlite::Result<String> {
    let base = path::slugify_node_name(hostname);
    let mut n = 1u32;
    loop {
        let candidate = if n == 1 {
            base.clone()
        } else {
            let suffix = format!("-{n}");
            let keep = 63usize.saturating_sub(suffix.len());
            let head: String = base.chars().take(keep).collect();
            format!("{}{suffix}", head.trim_end_matches('-'))
        };
        if nodes::by_name(conn, &candidate)?.is_none() {
            return Ok(candidate);
        }
        n += 1;
    }
}

async fn join(
    State(state): State<Shared>,
    client: ClientInfo,
    ApiJson(req): ApiJson<JoinRequest>,
) -> ApiResult<Json<JoinResponse>> {
    if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&req.protocol_version) {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            format!(
                "protocol version {} is not supported (hub accepts {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION})",
                req.protocol_version
            ),
        ));
    }
    let clip = |s: &str| -> String { s.chars().take(200).collect() };
    let (hostname, os, arch, version) = (
        clip(&req.hostname),
        clip(&req.os),
        clip(&req.arch),
        clip(&req.agent_version),
    );
    let token_hash = sha256_hex(req.token.trim());
    let now = now_ms();
    let ip = client.ip.clone();

    let outcome: Result<(JoinResponse, bool), ErrorBody> = state
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT node_name, reenroll_node_id FROM join_tokens \
                     WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
                    params![token_hash, now],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((wanted_name, reenroll)) = row else {
                return Ok(Err(ErrorBody::new(
                    ErrorCode::InvalidToken,
                    "the join token is unknown, already used or expired",
                )));
            };
            tx.execute(
                "UPDATE join_tokens SET used_at = ?2 WHERE token_hash = ?1",
                params![token_hash, now],
            )?;
            let secret = random_token(32);

            if let Some(node_id) = reenroll {
                let Some(node) = nodes::by_id(&tx, &node_id)? else {
                    return Ok(Err(ErrorBody::new(
                        ErrorCode::NodeNotFound,
                        "the node to re-enroll no longer exists",
                    )));
                };
                let credential = make_credential(&node_id, &secret);
                tx.execute(
                    "UPDATE nodes SET credential_hash = ?2, revoked_at = NULL, os = ?3, arch = ?4, \
                     hostname = ?5, agent_version = ?6 WHERE id = ?1",
                    params![node_id, sha256_hex(&credential), os, arch, hostname, version],
                )?;
                audit::insert(
                    &tx,
                    &format!("agent:{}", node.name),
                    "node.enrolled",
                    &node.name,
                    "ok",
                    &format!("re-enrolled from {ip}"),
                )?;
                tx.commit()?;
                return Ok(Ok((
                    JoinResponse {
                        node_id,
                        node_name: node.name,
                        credential,
                    },
                    true,
                )));
            }

            let name = match wanted_name {
                Some(n) => {
                    if nodes::by_name(&tx, &n)?.is_some() {
                        return Ok(Err(ErrorBody::new(
                            ErrorCode::Conflict,
                            format!("a node named {n} already exists"),
                        )));
                    }
                    n
                }
                None => unique_node_name(&tx, &hostname)?,
            };
            let node_id = uuid::Uuid::new_v4().to_string();
            let credential = make_credential(&node_id, &secret);
            tx.execute(
                "INSERT INTO nodes(id, name, credential_hash, os, arch, hostname, agent_version, enrolled_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![node_id, name, sha256_hex(&credential), os, arch, hostname, version, now],
            )?;
            audit::insert(
                &tx,
                &format!("agent:{name}"),
                "node.enrolled",
                &name,
                "ok",
                &format!("from {ip}, host {hostname}"),
            )?;
            tx.commit()?;
            Ok(Ok((
                JoinResponse {
                    node_id,
                    node_name: name,
                    credential,
                },
                false,
            )))
        })
        .await?;

    let (resp, reenrolled) = outcome?;
    if reenrolled {
        // The old credential is dead; let a connected agent reconnect with
        // its new config.
        state.agents.disconnect(
            &resp.node_id,
            Some(ErrorBody::new(
                ErrorCode::Conflict,
                "the node was re-enrolled",
            )),
            CLOSE_REPLACED,
            "re-enrolled",
        );
    }
    Ok(Json(resp))
}

async fn connect(
    State(state): State<Shared>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiErr> {
    let node = authenticate(&state, &headers).await?;
    Ok(ws.on_upgrade(move |socket| connection::run(state, node, socket)))
}

async fn transfer(
    State(state): State<Shared>,
    Path(transfer_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiErr> {
    let node = authenticate(&state, &headers).await?;
    let slot = match state.transfers.claim(&transfer_id, &node.id) {
        Claim::Granted(tx) => tx,
        Claim::Gone => return Ok(StatusCode::GONE.into_response()),
        Claim::WrongNode => {
            return Err(ApiErr::new(
                ErrorCode::Forbidden,
                "that transfer belongs to another node",
            ));
        }
    };
    let (done_tx, done_rx) = oneshot::channel();
    if slot
        .send(Delivery {
            body,
            done: done_tx,
        })
        .is_err()
    {
        return Ok(StatusCode::GONE.into_response());
    }
    match done_rx.await {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(_) => Ok(StatusCode::GONE.into_response()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[tokio::test]
    async fn hostnames_become_unique_node_names() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        let names = db
            .call(|c| {
                let mut out = Vec::new();
                for _ in 0..3 {
                    let n = unique_node_name(c, "My-PC.local")?;
                    c.execute(
                        "INSERT INTO nodes(id, name, credential_hash, enrolled_at) VALUES (?1, ?2, 'x', 0)",
                        params![uuid::Uuid::new_v4().to_string(), n],
                    )?;
                    out.push(n);
                }
                Ok(out)
            })
            .await
            .unwrap();
        assert_eq!(names, ["my-pc-local", "my-pc-local-2", "my-pc-local-3"]);
    }
}
