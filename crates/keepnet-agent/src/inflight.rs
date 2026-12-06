//! Tracks the requests currently being served, so `Cancel{id}` can abort one
//! (including an upload in progress) and a closing connection can abort all.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::task::AbortHandle;

type Map = Arc<Mutex<HashMap<u64, AbortHandle>>>;

/// The set of in-flight request tasks of one connection. Dropping it aborts
/// every task still running.
#[derive(Default)]
pub struct Inflight {
    tasks: Map,
}

/// Removes a finished task's entry, whichever way the task ends.
struct Done {
    id: u64,
    tasks: Map,
}

impl Drop for Done {
    fn drop(&mut self) {
        if let Ok(mut map) = self.tasks.lock() {
            map.remove(&self.id);
        }
    }
}

impl Inflight {
    /// Runs `fut` as the task for request `id`. Ids are unique per connection.
    pub fn spawn<F>(&self, id: u64, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let done = Done {
            id,
            tasks: self.tasks.clone(),
        };
        // Hold the lock across spawn + insert so a task that finishes at once
        // can't remove its entry before it exists.
        let mut map = self.tasks.lock().expect("inflight lock");
        let handle = tokio::spawn(async move {
            let _done = done;
            fut.await;
        });
        map.insert(id, handle.abort_handle());
    }

    /// Aborts request `id` if it is still running. Returns whether it was.
    pub fn cancel(&self, id: u64) -> bool {
        let handle = self.tasks.lock().expect("inflight lock").remove(&id);
        match handle {
            Some(h) => {
                h.abort();
                true
            }
            None => false,
        }
    }

    /// Number of tasks still running.
    pub fn len(&self) -> usize {
        self.tasks.lock().expect("inflight lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn abort_all(&self) {
        let handles: Vec<_> = self
            .tasks
            .lock()
            .expect("inflight lock")
            .drain()
            .map(|(_, h)| h)
            .collect();
        for h in handles {
            h.abort();
        }
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        self.abort_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::sync::oneshot;

    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn finished_tasks_are_forgotten() {
        let inflight = Inflight::default();
        let (tx, rx) = oneshot::channel();
        inflight.spawn(1, async move {
            let _ = tx.send(());
        });
        rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(inflight.is_empty());
    }

    #[tokio::test]
    async fn cancel_aborts_only_that_request() {
        let inflight = Inflight::default();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = SetOnDrop(dropped.clone());
        inflight.spawn(7, async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        inflight.spawn(8, std::future::pending());
        assert_eq!(inflight.len(), 2);
        assert!(inflight.cancel(7));
        assert!(!inflight.cancel(7));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            dropped.load(Ordering::SeqCst),
            "the request's future was dropped"
        );
        assert_eq!(inflight.len(), 1);
    }

    #[tokio::test]
    async fn dropping_aborts_everything() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = SetOnDrop(dropped.clone());
        {
            let inflight = Inflight::default();
            inflight.spawn(1, async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            });
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(dropped.load(Ordering::SeqCst));
    }
}
