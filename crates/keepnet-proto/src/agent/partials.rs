//! The `partials` capability: sweeping stale `.keepnet-partial-*` files and
//! folders.
//!
//! Uploads and copies between nodes build their data in a hidden partial next
//! to the target, and keep it across agent restarts so the work can resume.
//! The hub removes the partials it knows about (cancel, abandoned sessions,
//! `transfer_cleanup`). What it can't know about is a partial whose job is
//! gone for good: the hub's rows were lost (a restored database, a node
//! re-enrolled under a new id), or the agent crashed halfway through an abort.
//! The agent journals every partial it creates (see the agent's
//! `ops::write::partials`), and the hub tells it, once per connection, which
//! upload and receive ids are still live on this node.
//!
//! [`PartialsRequest::Sweep`] makes the agent remove the journaled upload and
//! receive partials whose id is **not** in the lists, that are older than the
//! agent's grace period (the agent's own constant, never the hub's), and that
//! no request on this agent is working on right now. It never touches a
//! partial it has no journal entry for, so partials made by older agents are
//! left alone, and an agent never sweeps by id unless a hub sent it the lists:
//! an older hub, which never sends this request, gets no sweep.
//!
//! The hub must send the complete list: an id missing from it is an id the
//! agent may delete. The hub builds the list after everything it could still
//! be creating is visible in its database, and sends nothing (skipping the
//! sweep) when the list would exceed [`MAX_LIVE_IDS`].

use serde::{Deserialize, Serialize};

/// Capability string for [`PartialsRequest`].
pub const CAP_PARTIALS: &str = "partials";

/// The most ids (uploads and receives together) one sweep carries. The hub
/// skips the sweep rather than send an incomplete list.
pub const MAX_LIVE_IDS: usize = 20_000;

/// Hub -> agent (`{"op":"partials","partials_op":"sweep",...}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "partials_op", rename_all = "snake_case")]
pub enum PartialsRequest {
    /// Remove journaled partials that no job owns any more. Answered with
    /// [`PartialsResponse::Swept`].
    Sweep {
        /// Every upload id the hub still has a session for on this node.
        #[serde(default)]
        live_uploads: Vec<String>,
        /// Every receive id of a job on this node (as the destination) that
        /// isn't done or cancelled, and of the stages the hub is itself
        /// waiting to clean up.
        #[serde(default)]
        live_receives: Vec<String>,
    },
}

/// Agent -> hub answers to [`PartialsRequest`]
/// (`{"kind":"partials","partials_kind":"swept",...}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "partials_kind", rename_all = "snake_case")]
pub enum PartialsResponse {
    /// Still working (`more: true`), sent at least every
    /// [`super::write::WRITE_KEEPALIVE_SECS`] / 2 seconds so the hub's
    /// per-frame timeout doesn't fire while a big stage is removed.
    Progress,
    /// The result (`more: false`).
    Swept {
        /// Upload partials removed.
        removed_uploads: u32,
        /// Receive stages (files or folders) removed.
        removed_receives: u32,
        /// Journal entries dropped because the partial was already gone or is
        /// no longer what was journaled (another kind of entry at that path).
        forgotten: u32,
        /// Partials left in place: too young, in use, read-only, or one that
        /// couldn't be removed.
        kept: u32,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AgentRequest, AgentResponse};

    #[test]
    fn wire_shapes() {
        let r = AgentRequest::Partials(PartialsRequest::Sweep {
            live_uploads: vec!["u1".into()],
            live_receives: vec![],
        });
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"op":"partials","partials_op":"sweep","live_uploads":["u1"],"live_receives":[]}"#
        );
        assert_eq!(r.capability(), CAP_PARTIALS);
        let back: AgentRequest = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
        let a = AgentResponse::Partials(PartialsResponse::Swept {
            removed_uploads: 1,
            removed_receives: 2,
            forgotten: 3,
            kept: 4,
        });
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            r#"{"kind":"partials","partials_kind":"swept","removed_uploads":1,"removed_receives":2,"forgotten":3,"kept":4}"#
        );
        assert_eq!(
            serde_json::to_string(&AgentResponse::Partials(PartialsResponse::Progress)).unwrap(),
            r#"{"kind":"partials","partials_kind":"progress"}"#
        );
    }
}
