//! One agent WebSocket connection: handshake, registration, heartbeat,
//! response dispatch and periodic volume refresh.

use super::registry::{AgentHandle, Outbound};
use crate::auth::agent::NodeAuth;
use crate::nodes;
use crate::state::Shared;
use crate::util::now_ms;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use keepnet_proto::agent::{
    AgentEvent, AgentMessage, AgentRequest, AgentResponse, CLOSE_INCOMPATIBLE, CLOSE_REPLACED,
    CLOSE_REVOKED, HEARTBEAT_SECS, Hello, HubMessage, IDLE_TIMEOUT_SECS, Welcome, peek_type_and_id,
};
use keepnet_proto::{ErrorBody, ErrorCode, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use rusqlite::OptionalExtension;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// How long a new connection has to say hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const VOLUME_REFRESH: Duration = Duration::from_secs(5 * 60);
const LAST_SEEN_EVERY: Duration = Duration::from_secs(60);

type WsStream = SplitStream<WebSocket>;

async fn read_hello(stream: &mut WsStream) -> Option<Hello> {
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(t) => {
                return match serde_json::from_str::<AgentMessage>(&t) {
                    Ok(AgentMessage::Hello(h)) => Some(h),
                    _ => None,
                };
            }
            Message::Close(_) => return None,
            _ => continue,
        }
    }
    None
}

/// Runs the connection until it ends. `node` was already authenticated.
pub async fn run(state: Shared, node: NodeAuth, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();

    let hello = match tokio::time::timeout(HELLO_TIMEOUT, read_hello(&mut stream)).await {
        Ok(Some(h)) => h,
        _ => {
            tracing::debug!(node = %node.name, "no valid hello from agent");
            let _ = sink
                .send(Message::Close(Some(CloseFrame {
                    code: 1002,
                    reason: "expected hello".into(),
                })))
                .await;
            return;
        }
    };

    if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&hello.protocol_version) {
        let msg = format!(
            "protocol version {} is not supported (hub accepts {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION})",
            hello.protocol_version
        );
        tracing::warn!(node = %node.name, "{msg}");
        if let Ok(text) = serde_json::to_string(&HubMessage::Goodbye(ErrorBody::new(
            ErrorCode::Unsupported,
            msg,
        ))) {
            let _ = sink.send(Message::Text(text.into())).await;
        }
        let _ = sink
            .send(Message::Close(Some(CloseFrame {
                code: CLOSE_INCOMPATIBLE,
                reason: "incompatible protocol version".into(),
            })))
            .await;
        return;
    }

    // Record what the agent told us; matches nothing if the node was deleted
    // or revoked since the connection was authenticated.
    // The folder shortcuts always overwrite the stored ones: an older agent
    // that sends none clears what an earlier version of it sent.
    let (id, h) = (node.id.clone(), hello.clone());
    let places = nodes::StoredPlaces::from_hello(&h);
    let places_json = places.places_json();
    let known = state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE nodes SET os = ?2, arch = ?3, hostname = ?4, agent_version = ?5, last_seen_at = ?6, \
                 home_path = ?7, start_path = ?8, places_json = ?9 \
                 WHERE id = ?1 AND revoked_at IS NULL",
                rusqlite::params![
                    id,
                    h.os,
                    h.arch,
                    h.hostname,
                    h.agent_version,
                    now_ms(),
                    places.home_path,
                    places.start_path,
                    places_json
                ],
            )
        })
        .await;
    match known {
        Ok(n) if n > 0 => {}
        Ok(_) => {
            send_revoked(&mut sink).await;
            return;
        }
        Err(e) => {
            tracing::warn!(node = %node.name, "recording hello failed: {e}");
            let _ = sink
                .send(Message::Close(Some(CloseFrame {
                    code: 1011,
                    reason: "internal error".into(),
                })))
                .await;
            return;
        }
    }

    let welcome = HubMessage::Welcome(Welcome {
        protocol_version: PROTOCOL_VERSION,
        node_id: node.id.clone(),
        node_name: node.name.clone(),
    });
    let Ok(text) = serde_json::to_string(&welcome) else {
        return;
    };
    if sink.send(Message::Text(text.into())).await.is_err() {
        return;
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<Outbound>();
    let conn_id = state.agents.next_conn_id();
    let out_tx = tx.clone();
    let handle = AgentHandle::new(node.id.clone(), node.name.clone(), conn_id, hello, tx);
    if let Some(old) = state.agents.register(handle.clone()) {
        tracing::info!(node = %node.name, "agent reconnected; closing the older connection");
        old.close(
            Some(ErrorBody::new(
                ErrorCode::Conflict,
                "replaced by a newer connection from the same node",
            )),
            CLOSE_REPLACED,
            "replaced",
        );
    }

    // A revoke that landed between the update above and registering would
    // have found nothing to disconnect; look again now that we are
    // registered (any later revoke will find and close this connection).
    let id = node.id.clone();
    let still_valid = state
        .db
        .call(move |c| {
            c.query_row(
                "SELECT revoked_at IS NULL FROM nodes WHERE id = ?1",
                [&id],
                |r| r.get::<_, bool>(0),
            )
            .optional()
        })
        .await;
    match still_valid {
        Ok(Some(true)) => {}
        Ok(_) => {
            state.agents.unregister(&node.id, conn_id);
            handle.close_pending();
            handle.cancel.cancel();
            send_revoked(&mut sink).await;
            return;
        }
        Err(e) => {
            // A transient database error is not a revocation: close with
            // 1011 so the agent reconnects with normal backoff.
            tracing::warn!(node = %node.name, "re-checking the node failed: {e}");
            state.agents.unregister(&node.id, conn_id);
            handle.close_pending();
            handle.cancel.cancel();
            let _ = sink
                .send(Message::Close(Some(CloseFrame {
                    code: 1011,
                    reason: "internal error".into(),
                })))
                .await;
            return;
        }
    }
    tracing::info!(node = %node.name, conn = conn_id, "agent connected");

    // Writer: the only task that touches the sink.
    let writer_handle = handle.clone();
    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
        ping.tick().await;
        loop {
            tokio::select! {
                out = rx.recv() => match out {
                    Some(Outbound::Text(t)) => {
                        if sink.send(Message::Text(t.into())).await.is_err() { break; }
                    }
                    Some(Outbound::Close { code, reason }) => {
                        let _ = sink
                            .send(Message::Close(Some(CloseFrame { code, reason: reason.into() })))
                            .await;
                        break;
                    }
                    None => break,
                },
                _ = ping.tick() => {
                    if sink.send(Message::Ping(bytes::Bytes::new())).await.is_err() { break; }
                }
                _ = writer_handle.cancel.cancelled() => break,
            }
        }
        writer_handle.cancel.cancel();
    });

    // Index sync (agents with the `index` capability): applies change
    // batches in order and runs the start/reconcile handshake. It never
    // touches the connection beyond queueing acks and requests.
    let sync = crate::index::sync::start(&state, &handle, out_tx);

    // Periodic volume refresh and last-seen updates.
    let maint = tokio::spawn(maintenance(state.clone(), handle.clone()));

    // Abandoned uploads whose partial files couldn't be removed while the
    // node was away are retried now that it is back. Then the agent is told
    // which upload and copy ids are still live, so it can remove the partial
    // files whose job is gone for good (see `partials`); that list is read
    // after the cleanup above had its say.
    if crate::fileops::node_writable(&state, &node.id) {
        let (state, node_id) = (state.clone(), node.id.clone());
        tokio::spawn(async move {
            crate::http::upload::cleanup_node(&state, &node_id).await;
            if let Err(e) = super::partials::sweep_node(&state, &node_id).await {
                tracing::debug!(node = %node_id, "sweeping stale partial files failed: {e}");
            }
        });
    }

    let idle = Duration::from_secs(IDLE_TIMEOUT_SECS);
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = handle.cancel.cancelled() => break,
            msg = tokio::time::timeout(idle, stream.next()) => match msg {
                Err(_) => {
                    tracing::warn!(node = %node.name, "agent silent for {IDLE_TIMEOUT_SECS}s; dropping");
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => {
                    tracing::debug!(node = %node.name, "websocket error: {e}");
                    break;
                }
                Ok(Some(Ok(Message::Close(_)))) => break,
                Ok(Some(Ok(Message::Text(t)))) => on_text(&state, &handle, sync.as_ref(), &t),
                Ok(Some(Ok(_))) => {} // ping/pong/binary: traffic is all we need
            }
        }
    }

    state.agents.unregister(&node.id, conn_id);
    state.index_sync.unregister(&node.id, conn_id);
    handle.close_pending();
    handle.cancel.cancel();
    let _ = writer.await;
    maint.abort();
    // Read (and discard) what the agent still sends until it answers our close
    // frame, briefly: dropping a socket with unread data resets it, and the
    // reset can destroy the goodbye and close frame we just sent before the
    // agent reads them, losing the reason it was disconnected.
    if !state.shutdown.is_cancelled() {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while let Some(Ok(m)) = stream.next().await {
                if matches!(m, Message::Close(_)) {
                    break;
                }
            }
        })
        .await;
    }
    let id = node.id.clone();
    let _ = state
        .db
        .call(move |c| nodes::touch_last_seen(c, &id, now_ms()))
        .await;
    tracing::info!(node = %node.name, conn = conn_id, "agent disconnected");
}

/// Tells the agent its credential no longer works and closes with 4001.
async fn send_revoked(sink: &mut SplitSink<WebSocket, Message>) {
    if let Ok(text) = serde_json::to_string(&HubMessage::Goodbye(ErrorBody::new(
        ErrorCode::Forbidden,
        "this agent's credential was revoked or the node was removed",
    ))) {
        let _ = sink.send(Message::Text(text.into())).await;
    }
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code: CLOSE_REVOKED,
            reason: "revoked".into(),
        })))
        .await;
}

/// Whether `handle` is still the node's registered connection (not one a
/// newer connection of the same agent replaced).
fn is_current(state: &Shared, handle: &AgentHandle) -> bool {
    state
        .agents
        .get(&handle.node_id)
        .is_some_and(|h| h.conn_id == handle.conn_id)
}

fn on_text(
    state: &Shared,
    handle: &Arc<AgentHandle>,
    sync: Option<&crate::index::sync::SyncHandle>,
    text: &str,
) {
    match serde_json::from_str::<AgentMessage>(text) {
        Ok(AgentMessage::Response(frame)) => handle.dispatch(frame),
        Ok(AgentMessage::Event(AgentEvent::Volumes { volumes })) => {
            let (state, id) = (state.clone(), handle.node_id.clone());
            tokio::spawn(async move {
                let _ = state
                    .db
                    .call(move |c| nodes::set_volumes(c, &id, &volumes))
                    .await;
            });
        }
        Ok(AgentMessage::Event(AgentEvent::Places {
            home_path,
            start_path,
            places,
        })) => {
            // Cleaned like the hello's; replaces what it (or an earlier event)
            // said. Only the places columns change.
            let stored =
                nodes::StoredPlaces::clean(home_path.as_deref(), start_path.as_deref(), &places);
            let (state, handle) = (state.clone(), handle.clone());
            tokio::spawn(async move {
                // A connection the agent already replaced must not overwrite
                // what the new one's hello stored.
                if !is_current(&state, &handle) {
                    return;
                }
                let id = handle.node_id.clone();
                let _ = state
                    .db
                    .call(move |c| nodes::set_places(c, &id, &stored))
                    .await;
            });
        }
        // Handled by crate::index::sync, only for agents that advertised `index`.
        Ok(AgentMessage::Event(AgentEvent::IndexBatch(batch))) => match sync {
            Some(s) => s.batch(batch),
            None => tracing::debug!("ignoring an index batch from an agent without `index`"),
        },
        Ok(AgentMessage::Event(AgentEvent::IndexStatus { status })) => {
            if let Some(s) = sync {
                s.status(status);
            }
        }
        Ok(AgentMessage::Hello(_)) => tracing::debug!("ignoring a repeated hello"),
        Err(_) => {
            let (ty, id) = peek_type_and_id(text);
            tracing::debug!(
                ?ty,
                ?id,
                "ignoring an agent message this hub doesn't understand"
            );
        }
    }
}

async fn maintenance(state: Shared, handle: Arc<AgentHandle>) {
    let mut volumes = tokio::time::interval(VOLUME_REFRESH);
    let mut seen = tokio::time::interval(LAST_SEEN_EVERY);
    seen.tick().await;
    loop {
        tokio::select! {
            _ = handle.cancel.cancelled() => return,
            _ = volumes.tick() => refresh_volumes(&state, &handle).await,
            _ = seen.tick() => {
                let id = handle.node_id.clone();
                let _ = state.db.call(move |c| nodes::touch_last_seen(c, &id, now_ms())).await;
            }
        }
    }
}

async fn refresh_volumes(state: &Shared, handle: &Arc<AgentHandle>) {
    let result = match handle.request_stream(AgentRequest::Volumes) {
        Ok(s) => s.single().await,
        Err(e) => Err(e),
    };
    match result {
        Ok(AgentResponse::Volumes { volumes }) => {
            let id = handle.node_id.clone();
            let _ = state
                .db
                .call(move |c| nodes::set_volumes(c, &id, &volumes))
                .await;
        }
        Ok(other) => tracing::debug!("unexpected volumes response: {other:?}"),
        Err(e) => tracing::debug!(node = %handle.node_name, "could not refresh volumes: {e}"),
    }
}
