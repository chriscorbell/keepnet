//! Concurrency limits: how many files stream at once overall and per node.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

struct Waiter {
    id: u64,
    source: String,
    dest: String,
    grant: oneshot::Sender<()>,
}

#[derive(Default)]
struct Inner {
    active: usize,
    per_node: HashMap<String, usize>,
    waiters: VecDeque<Waiter>,
    next_id: u64,
}

/// Grants stream slots in arrival order: a stream needs one slot overall
/// and one on each of its two nodes.
pub struct Slots {
    max_active: usize,
    per_node: usize,
    inner: Mutex<Inner>,
}

/// A held slot; released when dropped.
pub struct SlotGuard {
    slots: Arc<Slots>,
    source: String,
    dest: String,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.slots.release(&self.source, &self.dest);
    }
}

impl Slots {
    pub fn new(max_active: usize, per_node: usize) -> Arc<Slots> {
        Arc::new(Slots {
            max_active: max_active.max(1),
            per_node: per_node.max(1),
            inner: Mutex::new(Inner::default()),
        })
    }

    fn fits(&self, inner: &Inner, source: &str, dest: &str) -> bool {
        inner.active < self.max_active
            && inner.per_node.get(source).copied().unwrap_or(0) < self.per_node
            && inner.per_node.get(dest).copied().unwrap_or(0) < self.per_node
    }

    fn take(inner: &mut Inner, source: &str, dest: &str) {
        inner.active += 1;
        *inner.per_node.entry(source.to_string()).or_default() += 1;
        *inner.per_node.entry(dest.to_string()).or_default() += 1;
    }

    fn give_back(inner: &mut Inner, source: &str, dest: &str) {
        inner.active = inner.active.saturating_sub(1);
        for node in [source, dest] {
            if let Some(n) = inner.per_node.get_mut(node) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    inner.per_node.remove(node);
                }
            }
        }
    }

    /// Hands out slots to waiters, oldest first, as far as the limits allow.
    fn grant(&self, inner: &mut Inner) {
        let mut i = 0;
        while i < inner.waiters.len() {
            let fits = {
                let w = &inner.waiters[i];
                self.fits(inner, &w.source, &w.dest)
            };
            if !fits {
                i += 1;
                continue;
            }
            let Some(w) = inner.waiters.remove(i) else {
                break;
            };
            Self::take(inner, &w.source, &w.dest);
            if w.grant.send(()).is_err() {
                // The waiter went away at the same moment.
                Self::give_back(inner, &w.source, &w.dest);
            }
        }
    }

    fn release(&self, source: &str, dest: &str) {
        let mut inner = self.inner.lock().expect("slots poisoned");
        Self::give_back(&mut inner, source, dest);
        self.grant(&mut inner);
    }

    /// A slot if one is free right now and nobody is queued ahead.
    pub fn try_acquire(self: &Arc<Self>, source: &str, dest: &str) -> Option<SlotGuard> {
        let mut inner = self.inner.lock().expect("slots poisoned");
        if inner.waiters.is_empty() && self.fits(&inner, source, dest) {
            Self::take(&mut inner, source, dest);
            return Some(SlotGuard {
                slots: self.clone(),
                source: source.to_string(),
                dest: dest.to_string(),
            });
        }
        None
    }

    /// Waits for a slot. Dropping the future gives up the place in line.
    pub async fn acquire(self: &Arc<Self>, source: &str, dest: &str) -> SlotGuard {
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut inner = self.inner.lock().expect("slots poisoned");
            inner.next_id += 1;
            let id = inner.next_id;
            inner.waiters.push_back(Waiter {
                id,
                source: source.to_string(),
                dest: dest.to_string(),
                grant: tx,
            });
            self.grant(&mut inner);
            id
        };
        let mut leave = Leave {
            slots: self.clone(),
            id,
            source: source.to_string(),
            dest: dest.to_string(),
            armed: true,
        };
        // The sender lives in the queue or was consumed by `grant`; it is
        // never dropped unsent while we wait.
        let _ = rx.await;
        leave.armed = false;
        SlotGuard {
            slots: self.clone(),
            source: source.to_string(),
            dest: dest.to_string(),
        }
    }

    /// (streams running, streams waiting), for tests.
    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize) {
        let inner = self.inner.lock().expect("slots poisoned");
        (inner.active, inner.waiters.len())
    }
}

/// Undoes a wait that was abandoned (the future was dropped): leaves the
/// line, or gives back a slot that was granted at that very moment.
struct Leave {
    slots: Arc<Slots>,
    id: u64,
    source: String,
    dest: String,
    armed: bool,
}

impl Drop for Leave {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut inner = self.slots.inner.lock().expect("slots poisoned");
        if let Some(pos) = inner.waiters.iter().position(|w| w.id == self.id) {
            inner.waiters.remove(pos);
        } else {
            Slots::give_back(&mut inner, &self.source, &self.dest);
        }
        // Others may fit now that this one no longer blocks the line.
        self.slots.grant(&mut inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    #[tokio::test]
    async fn the_global_limit_holds() {
        let s = Slots::new(2, 10);
        let a = s.acquire("a", "b").await;
        let _b = s.acquire("c", "d").await;
        assert!(s.try_acquire("e", "f").is_none());
        let s2 = s.clone();
        let waiter = tokio::spawn(async move { s2.acquire("e", "f").await });
        settle().await;
        assert_eq!(s.counts(), (2, 1));
        drop(a);
        let _c = waiter.await.unwrap();
        assert_eq!(s.counts(), (2, 0));
    }

    #[tokio::test]
    async fn the_per_node_limit_holds_for_both_ends() {
        let s = Slots::new(10, 1);
        let a = s.acquire("a", "b").await;
        // Same source, same destination, or the busy node on the other end.
        assert!(s.try_acquire("a", "c").is_none());
        assert!(s.try_acquire("c", "b").is_none());
        assert!(s.try_acquire("b", "c").is_none());
        // Unrelated nodes are not held up.
        let _other = s.try_acquire("c", "d").expect("free nodes stream");
        drop(a);
        assert!(s.try_acquire("a", "b").is_some());
    }

    #[tokio::test]
    async fn waiters_are_served_in_order_but_do_not_block_others() {
        let s = Slots::new(10, 1);
        let held = s.acquire("a", "b").await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for (i, (src, dst)) in [("a", "c"), ("a", "d"), ("x", "y")].into_iter().enumerate() {
            let s = s.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                let g = s.acquire(src, dst).await;
                tx.send(i).unwrap();
                tokio::time::sleep(Duration::from_millis(40)).await;
                drop(g);
            });
            settle().await;
        }
        // The unrelated stream goes straight away; the two behind "a" wait.
        assert_eq!(rx.recv().await, Some(2));
        drop(held);
        assert_eq!(rx.recv().await, Some(0));
        assert_eq!(rx.recv().await, Some(1));
    }

    #[tokio::test]
    async fn giving_up_leaves_the_line() {
        let s = Slots::new(1, 1);
        let held = s.acquire("a", "b").await;
        let s2 = s.clone();
        let waiter = tokio::spawn(async move { s2.acquire("c", "d").await });
        settle().await;
        assert_eq!(s.counts(), (1, 1));
        waiter.abort();
        let _ = waiter.await;
        settle().await;
        assert_eq!(s.counts(), (1, 0));
        drop(held);
        assert_eq!(s.counts(), (0, 0));
        assert!(s.try_acquire("c", "d").is_some());
    }

    #[tokio::test]
    async fn counts_return_to_zero() {
        let s = Slots::new(3, 2);
        let guards: Vec<_> = futures_util::future::join_all([
            s.acquire("a", "b"),
            s.acquire("a", "c"),
            s.acquire("d", "e"),
        ])
        .await;
        assert_eq!(s.counts(), (3, 0));
        drop(guards);
        assert_eq!(s.counts(), (0, 0));
        assert!(s.inner.lock().unwrap().per_node.is_empty());
    }
}
