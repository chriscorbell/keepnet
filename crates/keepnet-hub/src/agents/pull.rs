//! Bytes the hub holds for an agent to fetch. The reverse of
//! [`super::transfers`]: for uploads and quick edits the hub has the bytes
//! (a browser request body, or a buffer) and the agent `GET`s them from
//! `routes::AGENT_PULL` by transfer id.
//!
//! The hub registers the offer *before* asking the agent to write, so the
//! agent's `GET` can never arrive too early. Nothing is buffered here: the
//! offered [`Body`] is handed to the agent's response and streams straight
//! from the browser's request.

use super::transfers::TRANSFER_WAIT;
use axum::body::Body;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::watch;

struct Slot {
    node_id: String,
    body: Body,
    length: u64,
    claimed: watch::Sender<bool>,
    expires: Instant,
}

/// Registry of offered bodies, keyed by transfer id.
#[derive(Default, Clone)]
pub struct Pulls {
    slots: Arc<Mutex<HashMap<String, Slot>>>,
}

/// What a granted claim hands to the pull handler.
pub struct Offered {
    pub body: Body,
    /// Exactly this many bytes, announced as the response's `Content-Length`.
    pub length: u64,
}

/// The result of an agent trying to claim a transfer id.
pub enum PullClaim {
    Granted(Offered),
    /// Unknown, expired or already claimed.
    Gone,
    /// The id belongs to a different node.
    WrongNode,
}

impl Pulls {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `body` (`length` bytes) for `node_id` to fetch and returns
    /// its transfer id and a ticket. Dropping the ticket withdraws an
    /// unclaimed offer.
    pub fn offer(&self, node_id: &str, body: Body, length: u64) -> (String, PullTicket) {
        self.offer_for(node_id, body, length, TRANSFER_WAIT)
    }

    /// Like [`Pulls::offer`], but the offer stays claimable for `ttl`
    /// instead of [`TRANSFER_WAIT`]. Copies between nodes use a long one: a
    /// destination that resumes rehashes what it already has before it
    /// pulls, which takes a while for a big file. The ticket still withdraws
    /// the offer as soon as it is dropped.
    pub fn offer_for(
        &self,
        node_id: &str,
        body: Body,
        length: u64,
        ttl: std::time::Duration,
    ) -> (String, PullTicket) {
        let id = crate::util::random_token(18);
        let (claimed, rx) = watch::channel(false);
        let now = Instant::now();
        let mut slots = self.slots.lock().expect("pulls poisoned");
        slots.retain(|_, s| s.expires > now);
        slots.insert(
            id.clone(),
            Slot {
                node_id: node_id.to_string(),
                body,
                length,
                claimed,
                expires: now + ttl,
            },
        );
        drop(slots);
        (
            id.clone(),
            PullTicket {
                id,
                claimed: rx,
                pulls: self.clone(),
            },
        )
    }

    /// Claims an offer for `node_id`: the body is handed over once.
    pub fn claim(&self, id: &str, node_id: &str) -> PullClaim {
        let mut slots = self.slots.lock().expect("pulls poisoned");
        match slots.get(id) {
            None => return PullClaim::Gone,
            Some(slot) if slot.node_id != node_id => return PullClaim::WrongNode,
            Some(slot) if slot.expires <= Instant::now() => {
                slots.remove(id);
                return PullClaim::Gone;
            }
            Some(_) => {}
        }
        match slots.remove(id) {
            Some(slot) => {
                let _ = slot.claimed.send(true);
                PullClaim::Granted(Offered {
                    body: slot.body,
                    length: slot.length,
                })
            }
            None => PullClaim::Gone,
        }
    }

    pub fn pending_count(&self) -> usize {
        self.slots.lock().expect("pulls poisoned").len()
    }

    fn remove(&self, id: &str) {
        self.slots.lock().expect("pulls poisoned").remove(id);
    }
}

/// Held by the handler that made the offer. Tells it whether the agent has
/// claimed the bytes, and withdraws the offer when dropped.
pub struct PullTicket {
    id: String,
    claimed: watch::Receiver<bool>,
    pulls: Pulls,
}

impl PullTicket {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// True once the agent has fetched (started to fetch) the bytes.
    pub fn is_claimed(&self) -> bool {
        *self.claimed.borrow()
    }

    /// Waits until the agent claims the bytes. Pends forever if the offer is
    /// withdrawn first, so race it against something else.
    pub async fn claimed(&mut self) {
        let _ = self.claimed.wait_for(|c| *c).await;
    }
}

impl Drop for PullTicket {
    fn drop(&mut self) {
        self.pulls.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn claim_hands_the_body_over_once() {
        let p = Pulls::new();
        let (id, ticket) = p.offer("n1", Body::from("hello"), 5);
        assert!(!ticket.is_claimed());
        let PullClaim::Granted(o) = p.claim(&id, "n1") else {
            panic!("granted")
        };
        assert_eq!(o.length, 5);
        let bytes = axum::body::to_bytes(o.body, 100).await.unwrap();
        assert_eq!(&bytes[..], b"hello");
        assert!(ticket.is_claimed());
        assert!(matches!(p.claim(&id, "n1"), PullClaim::Gone), "single use");
    }

    #[tokio::test]
    async fn ticket_wakes_when_claimed() {
        let p = Pulls::new();
        let (id, mut ticket) = p.offer("n1", Body::empty(), 0);
        let p2 = p.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = p2.claim(&id, "n1");
        });
        tokio::time::timeout(Duration::from_secs(2), ticket.claimed())
            .await
            .expect("claimed in time");
    }

    #[tokio::test]
    async fn wrong_node_cannot_claim() {
        let p = Pulls::new();
        let (id, _t) = p.offer("n1", Body::empty(), 0);
        assert!(matches!(p.claim(&id, "n2"), PullClaim::WrongNode));
        assert!(
            matches!(p.claim(&id, "n1"), PullClaim::Granted(_)),
            "still claimable by the owner"
        );
    }

    #[tokio::test]
    async fn dropping_the_ticket_withdraws_the_offer() {
        let p = Pulls::new();
        let (id, ticket) = p.offer("n1", Body::empty(), 0);
        assert_eq!(p.pending_count(), 1);
        drop(ticket);
        assert_eq!(p.pending_count(), 0);
        assert!(matches!(p.claim(&id, "n1"), PullClaim::Gone));
    }

    #[tokio::test]
    async fn a_long_offer_outlives_the_default_wait() {
        let p = Pulls::new();
        let (id, ticket) = p.offer_for("n1", Body::empty(), 0, Duration::from_secs(600));
        let expires = p.slots.lock().unwrap().get(&id).unwrap().expires;
        assert!(expires > Instant::now() + TRANSFER_WAIT * 2);
        // The ticket still withdraws it.
        drop(ticket);
        assert_eq!(p.pending_count(), 0);
        // The ordinary offer keeps the ordinary wait.
        let (id, _t) = p.offer("n1", Body::empty(), 0);
        let expires = p.slots.lock().unwrap().get(&id).unwrap().expires;
        assert!(expires <= Instant::now() + TRANSFER_WAIT);
    }

    #[tokio::test]
    async fn expired_offers_are_gone() {
        let p = Pulls::new();
        let (id, _t) = p.offer("n1", Body::empty(), 0);
        p.slots.lock().unwrap().get_mut(&id).unwrap().expires = Instant::now();
        assert!(matches!(p.claim(&id, "n1"), PullClaim::Gone));
        assert_eq!(p.pending_count(), 0);
    }
}
