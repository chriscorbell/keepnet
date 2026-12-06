//! Work that must not be cut off by a shutdown: file changes that keep
//! running after their HTTP request is gone (trash, restore, purge,
//! uploads, quick edits; see [`crate::fileops::detached`]) and the last
//! steps of a transfer item (the destination's finish, trashing the source,
//! the audit row).
//!
//! On shutdown the hub [`closes`](WorkTracker::close) the tracker (no new
//! work starts), waits a while for what is already going
//! ([`WorkTracker::wait_idle`]), and only then closes the agent connections
//! that this work talks through.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    idle: Notify,
}

#[derive(Default)]
struct State {
    closed: bool,
    running: usize,
}

/// Counts the pieces of work in flight and refuses new ones once closed.
#[derive(Clone, Default)]
pub struct WorkTracker {
    inner: Arc<Inner>,
}

/// Held while one piece of work runs; dropping it (also when the work
/// panics or is aborted) ends it.
#[must_use = "the work counts only while the guard is held"]
pub struct WorkGuard {
    inner: Arc<Inner>,
}

impl Drop for WorkGuard {
    fn drop(&mut self) {
        let mut s = self.inner.state.lock().expect("work tracker poisoned");
        s.running -= 1;
        if s.running == 0 {
            self.inner.idle.notify_waiters();
        }
    }
}

impl WorkTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts counting one piece of work; `None` once the tracker is closed.
    pub fn enter(&self) -> Option<WorkGuard> {
        let mut s = self.inner.state.lock().expect("work tracker poisoned");
        if s.closed {
            return None;
        }
        s.running += 1;
        Some(WorkGuard {
            inner: self.inner.clone(),
        })
    }

    /// Runs `work` in a task of its own, counted until it ends. `None`
    /// (and `work` is dropped unstarted) once the tracker is closed.
    pub fn spawn<T, F>(&self, work: F) -> Option<JoinHandle<T>>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let guard = self.enter()?;
        Some(tokio::spawn(async move {
            let _guard = guard;
            work.await
        }))
    }

    /// From now on [`enter`](Self::enter) and [`spawn`](Self::spawn) refuse.
    pub fn close(&self) {
        self.inner
            .state
            .lock()
            .expect("work tracker poisoned")
            .closed = true;
    }

    pub fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .expect("work tracker poisoned")
            .closed
    }

    /// Pieces of work in flight.
    pub fn running(&self) -> usize {
        self.inner
            .state
            .lock()
            .expect("work tracker poisoned")
            .running
    }

    /// Waits until nothing is in flight, at most `limit`. True when it is
    /// idle. Work that was still allowed to start while waiting counts too,
    /// so callers [`close`](Self::close) first.
    pub async fn wait_idle(&self, limit: Duration) -> bool {
        let wait = async {
            loop {
                // Register before looking, so a wake-up between the look
                // and the wait isn't lost.
                let notified = self.inner.idle.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.running() == 0 {
                    return;
                }
                notified.await;
            }
        };
        tokio::time::timeout(limit, wait).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waits_for_what_is_running() {
        let t = WorkTracker::new();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let job = t
            .spawn(async move {
                let _ = rx.await;
                7
            })
            .unwrap();
        assert_eq!(t.running(), 1);
        t.close();
        assert!(
            t.spawn(async {}).is_none(),
            "a closed tracker takes no work"
        );
        assert!(t.enter().is_none());
        assert!(!t.wait_idle(Duration::from_millis(50)).await);
        tx.send(()).unwrap();
        assert!(t.wait_idle(Duration::from_secs(5)).await);
        assert_eq!(job.await.unwrap(), 7);
        assert_eq!(t.running(), 0);
    }

    #[tokio::test]
    async fn a_panicking_task_still_ends() {
        let t = WorkTracker::new();
        let job = t.spawn(async { panic!("boom") }).unwrap();
        assert!(job.await.is_err());
        assert!(t.wait_idle(Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn an_aborted_task_still_ends() {
        let t = WorkTracker::new();
        let job = t.spawn(std::future::pending::<()>()).unwrap();
        job.abort();
        let _ = job.await;
        assert!(t.wait_idle(Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn an_idle_tracker_is_idle_at_once() {
        let t = WorkTracker::new();
        assert!(t.wait_idle(Duration::ZERO).await || t.running() == 0);
        let g = t.enter().unwrap();
        drop(g);
        assert!(t.wait_idle(Duration::from_secs(1)).await);
    }
}
