//! Operations the hub asks an agent to perform, and their results.
//!
//! Grouped by area. New areas (index, writes, hashing) add variants here,
//! gated by a capability string in [`super::Hello::capabilities`].

use super::hash::{HashRequest, HashResponse, TreeEntry};
use super::index::{IndexRequest, IndexResponse};
use super::partials::{PartialsRequest, PartialsResponse};
use super::write::{WriteRequest, WriteResponse};
use crate::fs::{EntryDetails, FileEntry, Volume};
use serde::{Deserialize, Serialize};

/// A request from hub to agent. Paths are canonical wire paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AgentRequest {
    // --- fs.read ---------------------------------------------------------
    /// List a folder. Answered with one or more [`AgentResponse::DirChunk`]s
    /// (`more: true` on all but the last). Order is unspecified.
    ListDir { path: String },
    /// Stat one path, following symlinks (`is_symlink` still reports the
    /// link). Answered with [`AgentResponse::Entry`].
    Stat { path: String },
    /// Report mounted volumes. Answered with [`AgentResponse::Volumes`].
    Volumes,
    /// Stat one path like [`AgentRequest::Stat`], plus what the Details pane
    /// shows (creation time, owner, permissions, a folder's item count).
    /// Answered with [`AgentResponse::Details`]. Needs [`super::CAP_DETAILS`].
    Details { path: String },
    /// Read `length` bytes (to EOF when `None`) from `offset` of a regular
    /// file. The agent answers [`AgentResponse::ReadStarted`] once the file is
    /// open, then POSTs exactly the bytes to the transfer URL for
    /// `transfer_id`. If the file is shorter than requested, it sends what
    /// exists; the hub detects the short body.
    ReadRange {
        transfer_id: String,
        path: String,
        offset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        length: Option<u64>,
    },

    // --- index -----------------------------------------------------------
    /// An indexer request; see [`super::index`].
    Index(IndexRequest),

    // --- fs.write --------------------------------------------------------
    /// A file change; see [`super::write`].
    Write(WriteRequest),

    // --- hash (M5) ---------------------------------------------------------
    /// BLAKE3 of a file, or the hashed source read of a copy; see
    /// [`super::hash`].
    Hash(HashRequest),
    /// Everything below `path` for a copy between nodes: answered with
    /// [`AgentResponse::Tree`] frames (`more: true` on all but the last, at
    /// most [`super::hash::TREE_CHUNK_ENTRIES`] entries each, an empty
    /// keepalive frame at least every 15 s while the walk is silent).
    /// Pre-order: the item itself first (`rel: ""`), every folder before
    /// its children. Symlinks are never followed, `path` itself included:
    /// a link is reported (`is_symlink`, kind `other`) without children,
    /// because links aren't copied between nodes. A folder that can't be
    /// listed is reported with `error` and the walk goes on; a `path` that
    /// doesn't exist fails the request (`not_found`).
    Tree { path: String },

    // --- partials ----------------------------------------------------------
    /// Sweep stale `.keepnet-partial-*` files; see [`super::partials`].
    Partials(PartialsRequest),
}

impl AgentRequest {
    /// The capability an agent must advertise for this request.
    pub fn capability(&self) -> &'static str {
        match self {
            AgentRequest::ListDir { .. }
            | AgentRequest::Stat { .. }
            | AgentRequest::Volumes
            | AgentRequest::ReadRange { .. } => super::CAP_FS_READ,
            AgentRequest::Index(_) => super::index::CAP_INDEX,
            AgentRequest::Write(_) => super::write::CAP_FS_WRITE,
            AgentRequest::Hash(_) | AgentRequest::Tree { .. } => super::hash::CAP_HASH,
            AgentRequest::Partials(_) => super::partials::CAP_PARTIALS,
            AgentRequest::Details { .. } => super::CAP_DETAILS,
        }
    }
}

/// A successful result from agent to hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentResponse {
    /// A slice of a folder listing.
    DirChunk {
        entries: Vec<FileEntry>,
    },
    /// The stat result.
    Entry {
        entry: FileEntry,
    },
    Volumes {
        volumes: Vec<Volume>,
    },
    /// The file is open and the upload to the transfer URL is starting.
    /// `size` is the whole file's size; `length` is how many bytes will be
    /// sent.
    ReadStarted {
        size: u64,
        length: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
    },
    /// An answer to [`AgentRequest::Index`].
    Index(IndexResponse),
    /// An answer to [`AgentRequest::Write`] (or a progress frame).
    Write(WriteResponse),
    /// An answer to [`AgentRequest::Hash`] (or a progress frame).
    Hash(HashResponse),
    /// A slice of an [`AgentRequest::Tree`] walk.
    Tree {
        entries: Vec<TreeEntry>,
    },
    /// An answer to [`AgentRequest::Partials`].
    Partials(PartialsResponse),
    /// An answer to [`AgentRequest::Details`].
    Details {
        entry: FileEntry,
        details: EntryDetails,
    },
}

/// Max entries per [`AgentResponse::DirChunk`] frame.
pub const DIR_CHUNK_ENTRIES: usize = 2000;
