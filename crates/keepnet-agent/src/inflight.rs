//! Tracks the requests currently being served, so `Cancel{id}` can abort one
//! (including an upload in progress) and a closing connection can abort all.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::task::AbortHandle;

/// One running request: a token unique to this spawn (so a finished task
/// can't remove a later task's entry for the same id) and its abort handle,
/// which is `None` for the moment between reserving the id and spawning.
struct Entry {
    token: u64,
    handle: Option<AbortHandle>,
}

type Map = Arc<Mutex<HashMap<u64, Entry>>>;

/// The set of in-flight request tasks of one connection. Dropping it aborts
/// every task still running.
#[derive(Default)]
pub struct Inflight {
    tasks: Map,
    next_token: AtomicU64,
}

/// A request id that is already being served.
#[derive(Debug, PartialEq, Eq)]
pub struct DuplicateId;

/// Removes a finished task's entry, whichever way the task ends.
struct Done {
    id: u64,
    token: u64,
    tasks: Map,
}

impl Drop for Done {
    fn drop(&mut self) {
        if let Ok(mut map) = self.tasks.lock()
            && map.get(&self.id).is_some_and(|e| e.token == self.token)
        {
            map.remove(&self.id);
        }
    }
}

impl Inflight {
    /// Runs `fut` as the task for request `id`. Ids are unique per connection:
    /// if `id` is already running, `fut` is dropped unstarted, the running task
    /// is left alone and `Err(DuplicateId)` is returned.
    pub fn spawn<F>(&self, id: u64, fut: F) -> Result<(), DuplicateId>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        // Reserve the id first, so two spawns of one id can't both pass the
        // check. The lock is not held across `tokio::spawn`: while the
        // runtime shuts down, spawn drops the task (and its `Done`, which
        // takes this lock) on the spot.
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = self.tasks.lock().expect("inflight lock");
            if map.contains_key(&id) {
                return Err(DuplicateId);
            }
            map.insert(
                id,
                Entry {
                    token,
                    handle: None,
                },
            );
        }
        let done = Done {
            id,
            token,
            tasks: self.tasks.clone(),
        };
        let handle = tokio::spawn(async move {
            let _done = done;
            fut.await;
        })
        .abort_handle();
        let mut handle = Some(handle);
        if let Some(e) = self.tasks.lock().expect("inflight lock").get_mut(&id)
            && e.token == token
        {
            e.handle = handle.take();
        }
        // Not recorded: already finished, or cancelled before it was spawned.
        // Aborted outside the lock, like everywhere else.
        if let Some(h) = handle {
            h.abort();
        }
        Ok(())
    }

    /// Aborts request `id` if it is still running. Returns whether it was.
    pub fn cancel(&self, id: u64) -> bool {
        let entry = self.tasks.lock().expect("inflight lock").remove(&id);
        match entry {
            Some(e) => {
                // Without a handle the task isn't spawned yet; `spawn` aborts
                // it when it finds the entry gone.
                if let Some(h) = e.handle {
                    h.abort();
                }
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
            .filter_map(|(_, e)| e.handle)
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
        inflight
            .spawn(1, async move {
                let _ = tx.send(());
            })
            .unwrap();
        rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(inflight.is_empty());
    }

    #[tokio::test]
    async fn cancel_aborts_only_that_request() {
        let inflight = Inflight::default();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = SetOnDrop(dropped.clone());
        inflight
            .spawn(7, async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            })
            .unwrap();
        inflight.spawn(8, std::future::pending()).unwrap();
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
            inflight
                .spawn(1, async move {
                    let _flag = flag;
                    std::future::pending::<()>().await;
                })
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(dropped.load(Ordering::SeqCst));
    }

    /// Once a runtime has shut down, `tokio::spawn` drops a new task on the
    /// spot, on the calling thread; that must not deadlock on the in-flight
    /// map (it used to, which hung runtime shutdown forever).
    #[test]
    fn spawning_after_the_runtime_shut_down_does_not_deadlock() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap();
        let handle = rt.handle().clone();
        // Waits for the worker to close the runtime's task list. (Shutting
        // down in the background doesn't: until the worker gets to it, a new
        // task is still accepted and dropped later, on the worker.)
        rt.shutdown_timeout(Duration::from_secs(10));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ctx = handle.enter();
            let inflight = Inflight::default();
            let dropped = Arc::new(AtomicBool::new(false));
            let flag = SetOnDrop(dropped.clone());
            let r = inflight.spawn(1, async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            });
            let _ = tx.send((r, dropped.load(Ordering::SeqCst), inflight.len()));
        });
        let (r, dropped, len) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("Inflight::spawn deadlocked after runtime shutdown");
        assert_eq!(r, Ok(()));
        assert!(dropped, "the task was dropped unstarted, inside spawn");
        assert_eq!(len, 0, "its entry is gone");
    }

    /// The same while shutdown is still under way: the task is dropped either
    /// inside `spawn` or a little later on the worker, and either way its
    /// entry goes with it.
    #[test]
    fn spawning_while_the_runtime_shuts_down_does_not_deadlock() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap();
        let handle = rt.handle().clone();
        rt.shutdown_background();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ctx = handle.enter();
            let inflight = Inflight::default();
            let dropped = Arc::new(AtomicBool::new(false));
            let flag = SetOnDrop(dropped.clone());
            let r = inflight.spawn(1, async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !(dropped.load(Ordering::SeqCst) && inflight.is_empty())
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = tx.send((r, dropped.load(Ordering::SeqCst), inflight.len()));
        });
        let (r, dropped, len) = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("Inflight::spawn deadlocked during runtime shutdown");
        assert_eq!(r, Ok(()));
        assert!(dropped, "the task was dropped unstarted");
        assert_eq!(len, 0, "its entry is gone");
    }

    #[tokio::test]
    async fn cancelled_then_reused_ids_keep_the_new_task() {
        let inflight = Inflight::default();
        let (release, wait) = oneshot::channel::<()>();
        inflight
            .spawn(3, async move {
                let _ = wait.await;
            })
            .unwrap();
        // Cancel removes the entry at once; the old task ends a bit later.
        assert!(inflight.cancel(3));
        inflight.spawn(3, std::future::pending()).unwrap();
        drop(release);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(inflight.len(), 1, "the old task's end leaves the new entry");
        assert!(inflight.cancel(3));
    }

    #[tokio::test]
    async fn duplicate_ids_are_rejected_and_leave_the_first_alone() {
        let inflight = Inflight::default();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = SetOnDrop(dropped.clone());
        inflight
            .spawn(5, async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            })
            .unwrap();
        let second_ran = Arc::new(AtomicBool::new(false));
        let ran = second_ran.clone();
        let dup = inflight.spawn(5, async move {
            ran.store(true, Ordering::SeqCst);
        });
        assert_eq!(dup, Err(DuplicateId));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!second_ran.load(Ordering::SeqCst));
        assert!(!dropped.load(Ordering::SeqCst), "the first task survives");
        assert_eq!(inflight.len(), 1);
        // The first is still cancellable by its id.
        assert!(inflight.cancel(5));
    }
}
