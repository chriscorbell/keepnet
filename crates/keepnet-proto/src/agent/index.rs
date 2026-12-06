//! The `index` capability: walking, watching, change batches and
//! reconciliation (M2).
//!
//! # Data flow
//!
//! Everything that changes the hub's index travels agent -> hub as
//! [`AgentEvent::IndexBatch`](super::AgentEvent::IndexBatch) events: one
//! ordered stream of [`IndexChange`]s per agent process, numbered by `seq`
//! within an `epoch`. The hub applies each batch in one transaction, stores
//! `(epoch, seq)` as the node's change cursor in the same transaction, and
//! answers [`HubMessage::IndexAck`](super::HubMessage::IndexAck). The agent
//! keeps at most [`INDEX_WINDOW`] batches unacknowledged, which throttles a
//! walk to the hub's pace and bounds memory on both sides.
//!
//! Hub -> agent requests control the indexer:
//!
//! 1. After the welcome, the hub sends [`IndexRequest::Start`] with the
//!    node's settings and its cursor. The agent answers
//!    [`IndexResponse::Started`] with the sync mode it chose
//!    ([`IndexSyncMode`]).
//! 2. In [`IndexSyncMode::Journal`] the agent resends its retained batches
//!    after the cursor. In [`IndexSyncMode::Full`] it walks everything. In
//!    [`IndexSyncMode::Reconcile`] the hub runs the per-folder mtime
//!    comparison: it asks for [`IndexRequest::DirStamps`] (every indexed
//!    folder with its mtime, streamed), compares each stamp with the
//!    `dir_mtime_ms` of the last listing it applied for that folder, and asks
//!    for fresh listings of the folders that differ or are unknown with
//!    [`IndexRequest::Rescan`]. The listings arrive as ordinary change
//!    batches.
//! 3. [`IndexRequest::Settings`] pushes changed settings while connected.
//!
//! The agent also pushes [`AgentEvent::IndexStatus`](super::AgentEvent::IndexStatus)
//! when its phase or counters change (at most every few seconds).

use crate::fs::EntryKind;
use serde::{Deserialize, Serialize};

/// Capability string for every operation in this module.
pub const CAP_INDEX: &str = "index";

/// Most change batches an agent keeps unacknowledged.
pub const INDEX_WINDOW: usize = 8;
/// Most changes (counting each listed entry) in one [`IndexBatch`].
pub const INDEX_BATCH_MAX_CHANGES: usize = 2000;
/// Most entries in one [`IndexChange::Listing`] part.
pub const LISTING_PART_ENTRIES: usize = 2000;
/// Most stamps in one [`IndexResponse::DirStamps`] chunk.
pub const DIR_STAMPS_CHUNK: usize = 2000;
/// Most folders in one [`IndexRequest::Rescan`].
pub const RESCAN_MAX_DIRS: usize = 500;
/// While producing [`IndexResponse::DirStamps`], the agent sends a chunk at
/// least this often (possibly empty, with `more: true`) so the hub's
/// per-frame timeout doesn't fire on a slow walk.
pub const DIR_STAMPS_KEEPALIVE_SECS: u64 = 10;

/// Where the hub's copy of a node's index stands: the last batch it applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexCursor {
    pub epoch: String,
    pub seq: u64,
}

/// Index settings the hub owns and pushes to the agent. The agent caches the
/// last ones it received so it can index before the hub is reachable.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IndexSettings {
    /// Ignore patterns (see [`crate::ignore`]). Matching entries are neither
    /// indexed nor searchable; browsing them still works.
    pub ignore: Vec<String>,
    /// Network mounts (wire paths of mount points) the owner opted in to.
    /// Every other network mount is left out of the index.
    #[serde(default)]
    pub network_mounts: Vec<String>,
}

/// Hub -> agent index requests. Wrapped in
/// [`AgentRequest::Index`](super::AgentRequest::Index).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "index_op", rename_all = "snake_case")]
pub enum IndexRequest {
    /// Sent once per connection, right after the welcome. `cursor` is `None`
    /// when the hub has no index for this node. Answered with
    /// [`IndexResponse::Started`].
    Start {
        settings: IndexSettings,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<IndexCursor>,
    },
    /// New settings while connected. Answered with [`IndexResponse::Ack`].
    /// The agent rescans what the change affects.
    Settings { settings: IndexSettings },
    /// Every folder in the index scope with its current mtime, streamed as
    /// [`IndexResponse::DirStamps`] chunks (`more: true` on all but the last).
    /// Respects the scope and ignore rules exactly like a full walk.
    DirStamps,
    /// Send fresh [`IndexChange::Listing`]s for these folders (and, with
    /// `recursive`, every folder below them) through the change stream.
    /// Answered with [`IndexResponse::Ack`] once queued, not when done.
    Rescan {
        dirs: Vec<String>,
        #[serde(default)]
        recursive: bool,
    },
    /// Start a full rescan now (the owner asked for it). Answered with
    /// [`IndexResponse::Ack`].
    FullRescan,
}

/// How the agent will bring the hub's index up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum IndexSyncMode {
    /// The agent resends its retained batches after the hub's cursor.
    Journal,
    /// The agent walks the whole scope; listings replace what the hub has.
    Full,
    /// The cursor is too old or unknown: the hub compares per-folder mtimes
    /// ([`IndexRequest::DirStamps`]) and asks for what changed.
    Reconcile,
    /// Indexing is turned off in the agent's config.
    Disabled,
}

/// Agent -> hub answers to [`IndexRequest`]s. Wrapped in
/// [`AgentResponse::Index`](super::AgentResponse::Index).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "index_kind", rename_all = "snake_case")]
pub enum IndexResponse {
    Started {
        /// The agent's current epoch (random, new for every agent process).
        epoch: String,
        mode: IndexSyncMode,
    },
    Ack,
    DirStamps {
        stamps: Vec<DirStamp>,
    },
}

/// A folder and its mtime when the agent looked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirStamp {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ms: Option<i64>,
}

/// One entry as the index stores it. The full path is the containing
/// folder's path joined with `name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub name: String,
    pub kind: EntryKind,
    /// Bytes (0 for folders).
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ms: Option<i64>,
    /// A symbolic link (never followed by the indexer). `kind` is the
    /// target's kind, like in listings.
    #[serde(default, skip_serializing_if = "is_false")]
    pub symlink: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One change to a node's index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum IndexChange {
    /// The complete set of `dir`'s direct children (after ignore rules), in
    /// parts of at most [`LISTING_PART_ENTRIES`]. Parts of one listing are
    /// contiguous in the change stream and numbered from 0; `last` marks the
    /// final part. When the last part is applied, children the hub has that
    /// the listing didn't name are removed with their subtrees, and the hub
    /// records `dir_mtime_ms` (the folder's mtime, read before listing it)
    /// for reconciliation. A hub that sees a part > 0 without having seen
    /// part 0 (it restarted mid-listing) applies the entries but removes
    /// nothing and records no mtime.
    Listing {
        dir: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dir_mtime_ms: Option<i64>,
        part: u32,
        last: bool,
        entries: Vec<IndexEntry>,
    },
    /// Add or update one entry in folder `parent`.
    Upsert { parent: String, entry: IndexEntry },
    /// Remove `path` and everything below it.
    Remove { path: String },
    /// Remove everything below `dir` but keep `dir` itself, and forget its
    /// listing mtime. Used for folders the index no longer descends into: an
    /// excluded mount point, or a root dropped from the scope.
    Clear { dir: String },
}

impl IndexChange {
    /// How much this change counts toward [`INDEX_BATCH_MAX_CHANGES`].
    pub fn weight(&self) -> usize {
        match self {
            IndexChange::Listing { entries, .. } => entries.len().max(1),
            _ => 1,
        }
    }
}

/// A numbered group of changes, applied atomically by the hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexBatch {
    pub epoch: String,
    /// 1, 2, 3, ... within an epoch.
    pub seq: u64,
    pub changes: Vec<IndexChange>,
}

/// What the indexer is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum IndexPhase {
    /// Waiting for the hub's start request.
    #[default]
    Starting,
    /// Walking the whole scope (initial index or full rescan).
    Walking,
    /// Sending folder stamps or requested listings after a reconnect.
    Reconciling,
    /// Up to date; watching for changes.
    Watching,
    /// Turned off in the agent config.
    Disabled,
    /// A phase from a newer peer.
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

/// Why part of the filesystem is outside the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    /// proc, sysfs, tmpfs, cgroup, ...
    Pseudo,
    /// A container overlay layer.
    Overlay,
    /// A network mount the owner hasn't opted in to.
    Network,
    /// Outside the roots set in the agent config.
    Config,
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

/// A mount point the index doesn't descend into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ExcludedMount {
    pub mount_point: String,
    pub fs_type: String,
    pub reason: ExclusionReason,
}

/// A network filesystem the agent can see; it is indexed only when the owner
/// opted in ([`IndexSettings::network_mounts`]). Indexed network mounts are
/// rescanned on a schedule instead of watched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NetworkMount {
    pub mount_point: String,
    pub fs_type: String,
    pub enabled: bool,
}

/// Walk progress while [`IndexPhase::Walking`] or [`IndexPhase::Reconciling`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WalkProgress {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub dirs: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub entries: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub started_ms: i64,
}

/// The agent's own view of its indexer, pushed as
/// [`AgentEvent::IndexStatus`](super::AgentEvent::IndexStatus).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AgentIndexStatus {
    pub phase: IndexPhase,
    /// Wire paths the walk starts from.
    #[serde(default)]
    pub roots: Vec<String>,
    #[serde(default)]
    pub excluded: Vec<ExcludedMount>,
    #[serde(default)]
    pub network_mounts: Vec<NetworkMount>,
    /// Folders with a live change watch.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub watched_dirs: u64,
    /// Folders covered by scheduled rescans instead (watch limit reached,
    /// network mounts, watch errors).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub unwatched_dirs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub last_full_scan_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub next_rescan_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub walk: Option<WalkProgress>,
    /// Problems worth showing, e.g. "inotify watch limit reached
    /// (max_user_watches = 8192): 1,200 folders use scheduled rescans".
    #[serde(default)]
    pub errors: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        AgentEvent, AgentMessage, AgentRequest, AgentResponse, HubMessage, RequestFrame,
        ResponseFrame, ResponseResult,
    };

    #[test]
    fn index_messages_round_trip_and_wire_shape() {
        let req = HubMessage::Request(RequestFrame {
            id: 3,
            request: AgentRequest::Index(IndexRequest::Start {
                settings: IndexSettings {
                    ignore: vec!["node_modules/".into()],
                    network_mounts: vec![],
                },
                cursor: Some(IndexCursor {
                    epoch: "e1".into(),
                    seq: 9,
                }),
            }),
        });
        let s = serde_json::to_string(&req).unwrap();
        assert_eq!(
            s,
            r#"{"type":"request","id":3,"request":{"op":"index","index_op":"start","settings":{"ignore":["node_modules/"],"network_mounts":[]},"cursor":{"epoch":"e1","seq":9}}}"#
        );
        assert_eq!(serde_json::from_str::<HubMessage>(&s).unwrap(), req);

        let ack = HubMessage::IndexAck { seq: 9 };
        let s = serde_json::to_string(&ack).unwrap();
        assert_eq!(s, r#"{"type":"index_ack","seq":9}"#);
        assert_eq!(serde_json::from_str::<HubMessage>(&s).unwrap(), ack);

        let batch = AgentMessage::Event(AgentEvent::IndexBatch(IndexBatch {
            epoch: "e1".into(),
            seq: 10,
            changes: vec![
                IndexChange::Listing {
                    dir: "/srv/data".into(),
                    dir_mtime_ms: Some(5),
                    part: 0,
                    last: true,
                    entries: vec![IndexEntry {
                        name: "a.txt".into(),
                        kind: EntryKind::File,
                        size: 3,
                        mtime_ms: Some(4),
                        symlink: false,
                        hidden: false,
                    }],
                },
                IndexChange::Remove {
                    path: "/srv/data/old".into(),
                },
                IndexChange::Clear {
                    dir: "/mnt/share".into(),
                },
            ],
        }));
        let s = serde_json::to_string(&batch).unwrap();
        assert!(s.starts_with(r#"{"type":"event","event":"index_batch","epoch":"e1","seq":10,"#));
        assert_eq!(serde_json::from_str::<AgentMessage>(&s).unwrap(), batch);

        let resp = AgentMessage::Response(ResponseFrame {
            id: 3,
            more: false,
            result: ResponseResult::Ok(AgentResponse::Index(IndexResponse::Started {
                epoch: "e2".into(),
                mode: IndexSyncMode::Reconcile,
            })),
        });
        let s = serde_json::to_string(&resp).unwrap();
        assert_eq!(serde_json::from_str::<AgentMessage>(&s).unwrap(), resp);

        let status = AgentMessage::Event(AgentEvent::IndexStatus {
            status: AgentIndexStatus {
                phase: IndexPhase::Watching,
                ..Default::default()
            },
        });
        let s = serde_json::to_string(&status).unwrap();
        assert_eq!(serde_json::from_str::<AgentMessage>(&s).unwrap(), status);
    }

    #[test]
    fn capability_of_index_requests() {
        let r = AgentRequest::Index(IndexRequest::DirStamps);
        assert_eq!(r.capability(), CAP_INDEX);
    }

    #[test]
    fn weights() {
        let l = IndexChange::Listing {
            dir: "/".into(),
            dir_mtime_ms: None,
            part: 0,
            last: true,
            entries: vec![],
        };
        assert_eq!(l.weight(), 1);
        assert_eq!(IndexChange::Remove { path: "/x".into() }.weight(), 1);
    }
}
