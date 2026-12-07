//! The agent <-> hub control protocol.
//!
//! The agent dials [`crate::routes::AGENT_CONNECT`] with its credential and
//! keeps one WebSocket open. Each text frame is one JSON message:
//! [`AgentMessage`] from agent to hub, [`HubMessage`] from hub to agent.
//!
//! 1. Agent sends [`AgentMessage::Hello`]; hub answers [`HubMessage::Welcome`]
//!    (or closes with an [`HubMessage::Goodbye`] first).
//! 2. Hub sends [`HubMessage::Request`]s with ids unique per connection; the
//!    agent answers each with one or more [`AgentMessage::Response`]s. A
//!    response with `more: true` is a partial chunk (for example a slice of a
//!    large folder listing); the last one has `more: false`. An error ends the
//!    request.
//! 3. File bytes never go over the WebSocket. For [`AgentRequest::ReadRange`]
//!    the agent answers [`AgentResponse::ReadStarted`] and then POSTs the bytes
//!    to [`crate::routes::AGENT_TRANSFER`] with the given transfer id.
//! 4. Either side uses WebSocket ping/pong for liveness. The hub pings every
//!    [`HEARTBEAT_SECS`]; a connection silent for [`IDLE_TIMEOUT_SECS`] is dead.
//! 5. Agent pushes unsolicited [`AgentEvent`]s: volume changes, and (with the
//!    `index` capability) change batches and indexer status; see [`index`].
//!
//! The hub sends only operations listed in the agent's
//! [`Hello::capabilities`]. An agent answers an unknown operation with
//! [`ErrorCode::Unsupported`](crate::ErrorCode::Unsupported).

mod fs_ops;
pub mod hash;
pub mod index;
pub mod partials;
pub mod write;

pub use fs_ops::*;
pub use hash::CAP_HASH;
pub use index::CAP_INDEX;
pub use partials::CAP_PARTIALS;
pub use write::CAP_FS_WRITE;

use crate::error::ErrorBody;
use serde::{Deserialize, Serialize};

/// Hub pings the agent this often.
pub const HEARTBEAT_SECS: u64 = 20;
/// A connection with no traffic (including pongs) for this long is dead.
pub const IDLE_TIMEOUT_SECS: u64 = 60;

/// Capability: list, stat, read ranges, volumes (protocol v1 baseline).
pub const CAP_FS_READ: &str = "fs.read";

/// Capability: [`AgentRequest::Details`] (creation time, owner, permissions
/// and a folder's item count). The hub answers without them for an agent
/// that doesn't advertise it.
pub const CAP_DETAILS: &str = "fs.details";
// Capability "index" (walk, watch, change batches, reconcile): see
// [`index::CAP_INDEX`].
// Capability "fs.write" (uploads, edits, mkdir, rename, copy/move in the
// node, trash): see [`write::CAP_FS_WRITE`].
// Capability "partials" (sweeping stale partial files): see
// [`partials::CAP_PARTIALS`].
// Capability "hash" (M5: BLAKE3, the source side of copies between nodes,
// and with "fs.write" the receiving side): see [`hash::CAP_HASH`].

/// WebSocket close code: the agent credential was revoked or is unknown.
pub const CLOSE_REVOKED: u16 = 4001;
/// WebSocket close code: incompatible protocol version.
pub const CLOSE_INCOMPATIBLE: u16 = 4002;
/// WebSocket close code: another connection for the same node replaced this.
pub const CLOSE_REPLACED: u16 = 4003;

/// Agent -> hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMessage {
    Hello(Hello),
    Response(ResponseFrame),
    Event(AgentEvent),
}

/// Hub -> agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubMessage {
    Welcome(Welcome),
    Request(RequestFrame),
    /// Stop work on a request (e.g. the browser went away). The agent may
    /// still send a final response, which the hub ignores.
    Cancel {
        id: u64,
    },
    /// The hub is about to close the connection, and why.
    Goodbye(ErrorBody),
    /// The hub applied every [`index::IndexBatch`] up to and including `seq`
    /// (`index` capability).
    IndexAck {
        seq: u64,
    },
}

/// First message from the agent after connecting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    /// Semver of the agent binary.
    pub agent_version: String,
    /// `linux`, `macos`, `windows`, ... (Rust's `std::env::consts::OS`).
    pub os: String,
    /// `x86_64`, `aarch64`, ... (Rust's `std::env::consts::ARCH`).
    pub arch: String,
    pub hostname: String,
    /// Operations the agent supports, e.g. [`CAP_FS_READ`].
    pub capabilities: Vec<String>,
    /// Wire paths the agent refuses to write under (its `read_only_paths`
    /// config). Informational: the hub and UI use it to disable actions and
    /// say why; the agent enforces it regardless.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_paths: Vec<String>,
    /// Wire path of the agent user's home folder, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_path: Option<String>,
    /// Wire path of the folder the UI opens the node at (the config's
    /// `start_path`), when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_path: Option<String>,
    /// Shortcuts for the sidebar: home, the well-known user folders that
    /// exist, and the config's `places`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<crate::fs::Place>,
}

/// Hub's reply to [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol_version: u32,
    pub node_id: String,
    pub node_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub id: u64,
    pub request: AgentRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub id: u64,
    /// True when more frames for this id follow.
    #[serde(default)]
    pub more: bool,
    pub result: ResponseResult,
}

/// `{"ok": ...}` or `{"err": {"code": ..., "message": ...}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseResult {
    Ok(AgentResponse),
    Err(ErrorBody),
}

impl From<Result<AgentResponse, ErrorBody>> for ResponseResult {
    fn from(r: Result<AgentResponse, ErrorBody>) -> Self {
        match r {
            Ok(v) => ResponseResult::Ok(v),
            Err(e) => ResponseResult::Err(e),
        }
    }
}

impl From<ResponseResult> for Result<AgentResponse, ErrorBody> {
    fn from(r: ResponseResult) -> Self {
        match r {
            ResponseResult::Ok(v) => Ok(v),
            ResponseResult::Err(e) => Err(e),
        }
    }
}

/// Unsolicited agent -> hub notifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Volumes changed (mount/unmount) or free space moved noticeably.
    Volumes { volumes: Vec<crate::fs::Volume> },
    /// Changes to the node's index (`index` capability).
    IndexBatch(index::IndexBatch),
    /// The indexer's state changed (`index` capability).
    IndexStatus { status: index::AgentIndexStatus },
    /// The node's places changed since the hello (Full Disk Access granted or
    /// taken away, a volume mounted or unmounted). Same fields and meaning as
    /// in [`Hello`]; replaces what the hello (or an earlier `Places`) said.
    Places {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        home_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_path: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        places: Vec<crate::fs::Place>,
    },
}

/// Peeks at a raw frame's `type` and `id` so a peer can answer or skip a
/// message it can't fully decode (forward compatibility).
pub fn peek_type_and_id(text: &str) -> (Option<String>, Option<u64>) {
    #[derive(Deserialize)]
    struct Peek {
        #[serde(rename = "type")]
        ty: Option<String>,
        id: Option<u64>,
    }
    match serde_json::from_str::<Peek>(text) {
        Ok(p) => (p.ty, p.id),
        Err(_) => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorCode, FileEntry, fs::EntryKind};

    fn round_trip_agent(m: AgentMessage) {
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<AgentMessage>(&s).unwrap(), m, "{s}");
    }
    fn round_trip_hub(m: HubMessage) {
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<HubMessage>(&s).unwrap(), m, "{s}");
    }

    #[test]
    fn messages_round_trip() {
        round_trip_agent(AgentMessage::Hello(Hello {
            protocol_version: crate::PROTOCOL_VERSION,
            agent_version: "0.1.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            hostname: "node-a".into(),
            capabilities: vec![CAP_FS_READ.into()],
            read_only_paths: vec![],
            home_path: None,
            start_path: None,
            places: vec![],
        }));
        round_trip_hub(HubMessage::Welcome(Welcome {
            protocol_version: 1,
            node_id: "n1".into(),
            node_name: "node-a".into(),
        }));
        round_trip_hub(HubMessage::Request(RequestFrame {
            id: 7,
            request: AgentRequest::ReadRange {
                transfer_id: "t1".into(),
                path: "/srv/data/a.mp4".into(),
                offset: 100,
                length: Some(50),
            },
        }));
        round_trip_hub(HubMessage::Request(RequestFrame {
            id: 8,
            request: AgentRequest::ListDir { path: "/".into() },
        }));
        round_trip_hub(HubMessage::Cancel { id: 7 });
        round_trip_hub(HubMessage::Goodbye(ErrorBody::new(
            ErrorCode::Forbidden,
            "revoked",
        )));
        round_trip_agent(AgentMessage::Response(ResponseFrame {
            id: 8,
            more: true,
            result: ResponseResult::Ok(AgentResponse::DirChunk {
                entries: vec![FileEntry::new("a", "/a", EntryKind::Dir, 0)],
            }),
        }));
        round_trip_agent(AgentMessage::Response(ResponseFrame {
            id: 9,
            more: false,
            result: ResponseResult::Err(ErrorBody::new(ErrorCode::NotFound, "gone")),
        }));
        round_trip_agent(AgentMessage::Event(AgentEvent::Volumes { volumes: vec![] }));
        round_trip_agent(AgentMessage::Event(AgentEvent::Places {
            home_path: Some("/home/alice".into()),
            start_path: None,
            places: vec![crate::fs::Place {
                name: "Home".into(),
                path: "/home/alice".into(),
                kind: crate::fs::PlaceKind::Home,
            }],
        }));
        round_trip_agent(AgentMessage::Event(AgentEvent::Places {
            home_path: None,
            start_path: None,
            places: vec![],
        }));
    }

    #[test]
    fn places_event_wire_shape() {
        let m = AgentMessage::Event(AgentEvent::Places {
            home_path: Some("/home/alice".into()),
            start_path: None,
            places: vec![],
        });
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"type":"event","event":"places","home_path":"/home/alice"}"#
        );
        // Every field is optional on the way in.
        let bare: AgentMessage =
            serde_json::from_str(r#"{"type":"event","event":"places"}"#).unwrap();
        assert_eq!(
            bare,
            AgentMessage::Event(AgentEvent::Places {
                home_path: None,
                start_path: None,
                places: vec![],
            })
        );
    }

    #[test]
    fn wire_shape_is_stable() {
        let m = HubMessage::Request(RequestFrame {
            id: 1,
            request: AgentRequest::Stat { path: "/x".into() },
        });
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"type":"request","id":1,"request":{"op":"stat","path":"/x"}}"#
        );
        let r = AgentMessage::Response(ResponseFrame {
            id: 1,
            more: false,
            result: ResponseResult::Err(ErrorBody::new(ErrorCode::NotFound, "no")),
        });
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"type":"response","id":1,"more":false,"result":{"err":{"code":"not_found","message":"no"}}}"#
        );
    }

    #[test]
    fn unknown_messages_can_be_peeked() {
        let text = r#"{"type":"request","id":5,"request":{"op":"teleport","path":"/"}}"#;
        assert!(serde_json::from_str::<HubMessage>(text).is_err());
        assert_eq!(peek_type_and_id(text), (Some("request".into()), Some(5)));
        // Unknown optional fields are ignored.
        let text = r#"{"type":"cancel","id":3,"reason":"later field"}"#;
        assert_eq!(
            serde_json::from_str::<HubMessage>(text).unwrap(),
            HubMessage::Cancel { id: 3 }
        );
    }
}
