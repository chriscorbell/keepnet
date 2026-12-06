//! Telling an agent which partial files are still wanted.
//!
//! An agent journals every `.keepnet-partial-*` it makes (see the agent's
//! `ops::write::partials`). Whenever a node connects, and then hourly, the
//! hub sends the ids it still considers live on that node and the agent
//! removes the journaled partials whose id is missing (and that are old
//! enough). The list must be complete, because an id that is missing is an
//! id the agent may delete:
//!
//! - every `uploads` row of the node (a session keeps its partial until it is
//!   finished or cancelled; an interrupted upload resumes from it);
//! - every `receive_id` of a transfer job whose destination is the node and
//!   whose state isn't `done` or `cancelled`: queued, running, paused,
//!   waiting, needing an answer and *failed* jobs all still own their stages
//!   (a failed job's retry continues from the partial data);
//! - every `transfer_cleanup` row of the node: the hub removes those stages
//!   itself and the agent must not race it.
//!
//! The ids are read in one database call, after everything the hub might be
//! creating is committed: a session or job that is created after the read has
//! a partial that is younger than the agent's grace period. This module only
//! reads the transfer tables.

use crate::state::AppState;
use keepnet_proto::agent::partials::{
    CAP_PARTIALS, MAX_LIVE_IDS, PartialsRequest, PartialsResponse,
};
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::{ErrorBody, ErrorCode};

/// What the hub considers live on one node.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LiveIds {
    pub uploads: Vec<String>,
    pub receives: Vec<String>,
}

impl LiveIds {
    pub fn len(&self) -> usize {
        self.uploads.len() + self.receives.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The ids still live on `node_id`, read in one database call.
pub async fn live_ids(state: &AppState, node_id: &str) -> Result<LiveIds, ErrorBody> {
    let node_id = node_id.to_string();
    state
        .db
        .call(move |c| {
            let uploads = c
                .prepare("SELECT id FROM uploads WHERE node_id = ?1")?
                .query_map([&node_id], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut receives = c
                .prepare(
                    "SELECT i.receive_id FROM transfer_items i \
                     JOIN transfer_jobs j ON j.id = i.job_id \
                     WHERE j.dest_node_id = ?1 AND j.state NOT IN ('done', 'cancelled')",
                )?
                .query_map([&node_id], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            receives.extend(
                c.prepare("SELECT receive_id FROM transfer_cleanup WHERE node_id = ?1")?
                    .query_map([&node_id], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?,
            );
            Ok(LiveIds { uploads, receives })
        })
        .await
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, format!("reading the live ids: {e}")))
}

/// What an agent reported removing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Swept {
    pub removed_uploads: u32,
    pub removed_receives: u32,
    pub forgotten: u32,
    pub kept: u32,
}

/// Whether the node's agent can be asked to sweep.
pub fn can_sweep(state: &AppState, node_id: &str) -> bool {
    state
        .agents
        .get(node_id)
        .is_some_and(|h| h.hello.capabilities.iter().any(|c| c == CAP_PARTIALS))
}

/// Asks the node's agent to sweep, with the ids that are live right now.
/// `Ok(None)`: the agent can't (no capability) or the list was too long to
/// send completely, so nothing was asked. Logs what was removed.
pub async fn sweep_node(state: &AppState, node_id: &str) -> Result<Option<Swept>, ErrorBody> {
    if !can_sweep(state, node_id) {
        return Ok(None);
    }
    let live = live_ids(state, node_id).await?;
    if live.len() > MAX_LIVE_IDS {
        tracing::warn!(
            node = node_id,
            "too many live uploads and copies ({}) to list for a partial-file sweep; skipping it",
            live.len()
        );
        return Ok(None);
    }
    let request = AgentRequest::Partials(PartialsRequest::Sweep {
        live_uploads: live.uploads,
        live_receives: live.receives,
    });
    let mut stream = state.agents.stream(node_id, request)?;
    loop {
        let (response, more) = stream.next().await?;
        match response {
            AgentResponse::Partials(PartialsResponse::Progress) if more => continue,
            AgentResponse::Partials(PartialsResponse::Swept {
                removed_uploads,
                removed_receives,
                forgotten,
                kept,
            }) => {
                let swept = Swept {
                    removed_uploads,
                    removed_receives,
                    forgotten,
                    kept,
                };
                if removed_uploads + removed_receives > 0 {
                    tracing::info!(
                        node = node_id,
                        "the agent removed {removed_uploads} stale upload partials and {removed_receives} stale copy stages \
                         ({forgotten} journal entries dropped, {kept} kept)"
                    );
                } else {
                    tracing::debug!(
                        node = node_id,
                        "partial-file sweep: nothing to remove ({forgotten} journal entries dropped, {kept} kept)"
                    );
                }
                return Ok(Some(swept));
            }
            other => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("unexpected answer to a partial-file sweep: {other:?}"),
                ));
            }
        }
    }
}

/// [`sweep_node`] for every node that is online, logging failures. The nodes
/// are swept at the same time: one that doesn't answer holds up only itself
/// (until its frame timeout), not the nodes after it.
pub async fn sweep_online(state: &AppState) {
    let sweeps = state
        .agents
        .online_ids()
        .into_iter()
        .map(|node_id| async move {
            if let Err(e) = sweep_node(state, &node_id).await {
                tracing::warn!(node = %node_id, "sweeping stale partial files failed: {e}");
            }
        });
    futures_util::future::join_all(sweeps).await;
}
