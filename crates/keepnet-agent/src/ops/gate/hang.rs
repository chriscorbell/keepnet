//! A stand-in for a lookup stuck on a dead mount, for tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Work that blocks its thread until released, counting how many are inside.
#[derive(Clone)]
pub(crate) struct Hang {
    inside: Arc<AtomicUsize>,
    release: tokio::sync::watch::Sender<bool>,
}

impl Hang {
    pub(crate) fn new() -> Hang {
        Hang {
            inside: Arc::default(),
            release: tokio::sync::watch::channel(false).0,
        }
    }

    pub(crate) fn work(&self) -> impl FnOnce() + Send + 'static {
        let inside = Arc::clone(&self.inside);
        let release = self.release.clone();
        move || {
            inside.fetch_add(1, Ordering::SeqCst);
            let rx = release.subscribe();
            while !*rx.borrow() {
                std::thread::sleep(Duration::from_millis(2));
            }
            inside.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub(crate) async fn started(&self, n: usize) {
        while self.inside.load(Ordering::SeqCst) < n {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    pub(crate) async fn release_all(&self) {
        self.release.send(true).unwrap();
        while self.inside.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}
