//! Rendezvous between a browser-facing request that wants file bytes and the
//! agent's `POST /transfers/{id}` that carries them.
//!
//! The hub registers an expectation ([`Transfers::expect`]) *before* asking
//! the agent to read, so the POST can never arrive too early. The POST handler
//! hands its request body to the waiter and then waits for the waiter to say
//! it consumed the body; if the waiter goes away first, the POST gets 410.

use axum::body::Body;
use keepnet_proto::{ErrorBody, ErrorCode};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// How long a waiter waits for the agent's POST.
pub const TRANSFER_WAIT: Duration = Duration::from_secs(30);

/// What the POST handler gives the waiter.
pub struct Delivery {
    /// The agent's request body.
    pub body: Body,
    /// Signalled by the consumer once the whole body has been consumed.
    /// Dropping it without sending tells the POST handler "410 Gone".
    pub done: oneshot::Sender<()>,
}

struct Slot {
    node_id: String,
    tx: oneshot::Sender<Delivery>,
}

#[derive(Default, Clone)]
pub struct Transfers {
    slots: Arc<Mutex<HashMap<String, Slot>>>,
}

/// The result of an agent trying to claim a transfer id.
pub enum Claim {
    Granted(oneshot::Sender<Delivery>),
    /// Unknown, expired or already claimed.
    Gone,
    /// The id belongs to a different node.
    WrongNode,
}

impl Transfers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an expectation for `node_id` and returns its id and waiter.
    pub fn expect(&self, node_id: &str) -> (String, TransferWaiter) {
        let id = crate::util::random_token(18);
        let (tx, rx) = oneshot::channel();
        self.slots.lock().expect("transfers poisoned").insert(
            id.clone(),
            Slot {
                node_id: node_id.to_string(),
                tx,
            },
        );
        (
            id.clone(),
            TransferWaiter {
                id,
                rx: Some(rx),
                transfers: self.clone(),
            },
        )
    }

    /// Claims a transfer for `node_id` (removes it when granted).
    pub fn claim(&self, id: &str, node_id: &str) -> Claim {
        let mut slots = self.slots.lock().expect("transfers poisoned");
        match slots.get(id) {
            None => Claim::Gone,
            Some(slot) if slot.node_id != node_id => Claim::WrongNode,
            Some(_) => match slots.remove(id) {
                Some(slot) => Claim::Granted(slot.tx),
                None => Claim::Gone,
            },
        }
    }

    pub fn pending_count(&self) -> usize {
        self.slots.lock().expect("transfers poisoned").len()
    }

    fn remove(&self, id: &str) {
        self.slots.lock().expect("transfers poisoned").remove(id);
    }
}

pub struct TransferWaiter {
    id: String,
    rx: Option<oneshot::Receiver<Delivery>>,
    transfers: Transfers,
}

impl TransferWaiter {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Waits for the agent's POST to arrive.
    pub async fn wait(mut self, timeout: Duration) -> Result<Delivery, ErrorBody> {
        let rx = self.rx.take().expect("waiter used once");
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(delivery)) => Ok(delivery),
            Ok(Err(_)) => Err(ErrorBody::new(
                ErrorCode::Cancelled,
                "the transfer was cancelled",
            )),
            Err(_) => Err(ErrorBody::new(
                ErrorCode::Timeout,
                "the agent did not start sending the file in time",
            )),
        }
    }
}

impl Drop for TransferWaiter {
    fn drop(&mut self) {
        self.transfers.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn claim_delivers_to_waiter() {
        let t = Transfers::new();
        let (id, waiter) = t.expect("n1");
        let Claim::Granted(tx) = t.claim(&id, "n1") else {
            panic!("granted")
        };
        assert!(matches!(t.claim(&id, "n1"), Claim::Gone), "single use");
        let (done_tx, done_rx) = oneshot::channel();
        tx.send(Delivery {
            body: Body::from("hi"),
            done: done_tx,
        })
        .ok()
        .unwrap();
        let d = waiter.wait(Duration::from_secs(1)).await.unwrap();
        d.done.send(()).unwrap();
        done_rx.await.unwrap();
    }

    #[tokio::test]
    async fn wrong_node_cannot_claim() {
        let t = Transfers::new();
        let (id, _w) = t.expect("n1");
        assert!(matches!(t.claim(&id, "n2"), Claim::WrongNode));
        assert!(
            matches!(t.claim(&id, "n1"), Claim::Granted(_)),
            "still claimable by the owner"
        );
    }

    #[tokio::test]
    async fn timeout_and_drop_clean_up() {
        let t = Transfers::new();
        let (id, w) = t.expect("n1");
        assert_eq!(t.pending_count(), 1);
        let err = w.wait(Duration::from_millis(20)).await.err().unwrap();
        assert_eq!(err.code, ErrorCode::Timeout);
        assert_eq!(t.pending_count(), 0);
        assert!(matches!(t.claim(&id, "n1"), Claim::Gone));
    }

    #[tokio::test]
    async fn dropped_waiter_makes_delivery_fail() {
        let t = Transfers::new();
        let (id, w) = t.expect("n1");
        let Claim::Granted(tx) = t.claim(&id, "n1") else {
            panic!()
        };
        drop(w);
        let (done_tx, _done_rx) = oneshot::channel();
        assert!(
            tx.send(Delivery {
                body: Body::empty(),
                done: done_tx
            })
            .is_err()
        );
    }
}
