//! Bytes the hub holds for an agent to fetch (owner: H1). The reverse of
//! [`super::transfers`]: for uploads and quick edits the hub has the bytes
//! (a browser request body, or a buffer) and the agent `GET`s them from
//! `routes::AGENT_PULL` by transfer id.

/// Registry of offered bodies, keyed by transfer id (owner: H1).
#[derive(Default, Clone)]
pub struct Pulls {}

impl Pulls {
    pub fn new() -> Self {
        Self::default()
    }
}
