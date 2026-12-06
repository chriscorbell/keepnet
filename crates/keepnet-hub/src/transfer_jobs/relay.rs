//! The pipe between a source agent's upload and a destination agent's pull.
//!
//! The source's POST body (a stream of chunks) is moved by a pump task into
//! a small bounded channel, and the channel's receiving end is what the
//! destination pulls. A slow destination therefore fills the channel, the
//! pump stops reading the source, and the source agent's upload stalls: the
//! hub holds at most [`RELAY_DEPTH`] chunks (plus the one in the pump's
//! hand) per file, whatever the file size. [`RelayStats`] tracks the bytes
//! in transit, and [`Throttle`] paces the pump to the configured bandwidth.

use axum::body::Body;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Largest piece the pump forwards in one go; bigger chunks are split.
pub const RELAY_CHUNK: usize = 128 * 1024;
/// Chunks the channel holds.
pub const RELAY_DEPTH: usize = 4;

/// Bytes held in transit between a source's upload and a destination's
/// pull, across all transfers.
#[derive(Default)]
pub struct RelayStats {
    current: AtomicU64,
    peak: AtomicU64,
}

impl RelayStats {
    fn add(&self, n: u64) {
        let now = self.current.fetch_add(n, Ordering::Relaxed) + n;
        self.peak.fetch_max(now, Ordering::Relaxed);
    }

    fn sub(&self, n: u64) {
        self.current.fetch_sub(n, Ordering::Relaxed);
    }

    /// Bytes in transit right now.
    #[cfg(test)]
    pub fn current(&self) -> u64 {
        self.current.load(Ordering::Relaxed)
    }

    /// The most bytes that were ever in transit at once.
    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }
}

/// A chunk in the channel. Its bytes count as "in transit" until the
/// destination takes them (or the chunk is dropped unread).
struct Counted {
    data: Bytes,
    len: u64,
    stats: Arc<RelayStats>,
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.stats.sub(self.len);
    }
}

/// Fault hooks for the integration tests, compiled only with the
/// `test-hooks` feature (the tests enable it through a dev-dependency; a
/// normal build has none of this). Without the feature [`Faults`] is an
/// empty type and every call below does nothing.
#[derive(Default)]
pub struct Faults {
    #[cfg(feature = "test-hooks")]
    hooks: hooks::State,
}

#[cfg(feature = "test-hooks")]
pub(crate) mod hooks {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    #[derive(Default)]
    pub struct State {
        /// The destination's pull reads nothing while this is set.
        pub blocked: AtomicBool,
        /// Pipes to let through before the next one gets a flipped byte.
        pub corrupt_after: Mutex<Option<u32>>,
        /// Pipes started (files with bytes to send).
        pub started: AtomicU64,
        /// Bytes the pumps took from source uploads.
        pub taken: AtomicU64,
        /// Milliseconds an item waits just before its source is trashed.
        pub finish_pause_ms: AtomicU64,
    }
}

#[cfg(feature = "test-hooks")]
impl Faults {
    pub fn set_blocked(&self, blocked: bool) {
        self.hooks.blocked.store(blocked, Ordering::SeqCst);
    }

    pub fn corrupt_after(&self, files: u32) {
        *self.hooks.corrupt_after.lock().expect("hooks poisoned") = Some(files);
    }

    pub fn started(&self) -> u64 {
        self.hooks.started.load(Ordering::SeqCst)
    }

    pub fn taken(&self) -> u64 {
        self.hooks.taken.load(Ordering::SeqCst)
    }

    pub fn set_finish_pause_ms(&self, ms: u64) {
        self.hooks.finish_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// The last steps of an item (a move trashing its source) wait here, so
    /// a test can begin a shutdown while they are under way.
    pub async fn finish_pause(&self) {
        let ms = self.hooks.finish_pause_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }

    /// A pipe starts: is this the one to corrupt?
    fn on_start(&self) -> bool {
        self.hooks.started.fetch_add(1, Ordering::SeqCst);
        let mut left = self.hooks.corrupt_after.lock().expect("hooks poisoned");
        match *left {
            Some(0) => {
                *left = None;
                true
            }
            Some(n) => {
                *left = Some(n - 1);
                false
            }
            None => false,
        }
    }

    /// Holds the destination's reads back while they are blocked.
    async fn gate(&self) {
        while self.hooks.blocked.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn on_taken(&self, n: u64) {
        self.hooks.taken.fetch_add(n, Ordering::SeqCst);
    }
}

#[cfg(not(feature = "test-hooks"))]
impl Faults {
    fn on_start(&self) -> bool {
        false
    }

    async fn gate(&self) {}

    fn on_taken(&self, _: u64) {}

    pub async fn finish_pause(&self) {}
}

/// Paces all transfers to `rate` bytes per second together (0: unlimited).
pub struct Throttle {
    rate: u64,
    /// When the next byte may go.
    next: Mutex<Instant>,
}

impl Throttle {
    pub fn new(rate: u64) -> Self {
        Throttle {
            rate,
            next: Mutex::new(Instant::now()),
        }
    }

    /// Waits until `n` more bytes fit in the budget.
    pub async fn take(&self, n: usize) {
        if self.rate == 0 || n == 0 {
            return;
        }
        let wake = {
            let mut next = self.next.lock().expect("throttle poisoned");
            let now = Instant::now();
            let start = (*next).max(now);
            *next = start + Duration::from_secs_f64(n as f64 / self.rate as f64);
            start
        };
        tokio::time::sleep_until(wake).await;
    }
}

/// Stops its task when dropped.
pub struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One file's pipe.
pub struct Relay {
    /// Hand the source's body to the pump through this. Dropping it without
    /// sending ends the pipe (the destination's pull fails).
    pub source: oneshot::Sender<RelaySource>,
    /// The destination's pull body.
    pub body: Body,
    /// Keep it alive while the pipe is in use; dropping it stops the pump.
    pub pump: AbortOnDrop,
}

/// What the pump reads: the source agent's upload.
pub type RelaySource = Box<dyn Stream<Item = io::Result<Bytes>> + Send + Unpin>;

/// Starts a pump. `on_delivered` is called with the size of every chunk the
/// destination takes (live progress).
pub fn start(
    throttle: Arc<Throttle>,
    stats: Arc<RelayStats>,
    faults: Arc<Faults>,
    on_delivered: impl FnMut(u64) + Send + 'static,
) -> Relay {
    let (source_tx, source_rx) = oneshot::channel::<RelaySource>();
    let (tx, rx) = mpsc::channel::<io::Result<Counted>>(RELAY_DEPTH);
    let corrupt = faults.on_start();
    let pump_faults = faults.clone();
    let handle = tokio::spawn(async move {
        if let Ok(source) = source_rx.await {
            pump(source, tx, throttle, stats, pump_faults, corrupt).await;
        }
        // No source: `tx` drops and the body ends short.
    });
    let mut on_delivered = on_delivered;
    let stream = futures_util::stream::unfold((rx, faults), move |(mut rx, faults)| async move {
        faults.gate().await;
        rx.recv().await.map(|item| (item, (rx, faults)))
    })
    .map(move |item| {
        item.map(|mut c| {
            on_delivered(c.len);
            std::mem::take(&mut c.data)
        })
    });
    Relay {
        source: source_tx,
        body: Body::from_stream(stream),
        pump: AbortOnDrop(handle),
    }
}

async fn pump(
    mut source: RelaySource,
    tx: mpsc::Sender<io::Result<Counted>>,
    throttle: Arc<Throttle>,
    stats: Arc<RelayStats>,
    faults: Arc<Faults>,
    mut corrupt: bool,
) {
    while let Some(item) = source.next().await {
        match item {
            Ok(mut chunk) => {
                while !chunk.is_empty() {
                    let mut piece = chunk.split_to(chunk.len().min(RELAY_CHUNK));
                    throttle.take(piece.len()).await;
                    let len = piece.len() as u64;
                    stats.add(len);
                    faults.on_taken(len);
                    if std::mem::take(&mut corrupt) {
                        // A test hook: one wrong byte, as a bad disk would.
                        let mut bad = piece.to_vec();
                        bad[0] ^= 0xff;
                        piece = Bytes::from(bad);
                    }
                    let counted = Counted {
                        data: piece,
                        len,
                        stats: stats.clone(),
                    };
                    if tx.send(Ok(counted)).await.is_err() {
                        // The destination gave up; dropping `source` tells
                        // the source agent to stop.
                        return;
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(Err(e)).await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    type Chunks = Vec<io::Result<Bytes>>;

    /// A source of `n` chunks of `size` bytes that counts how many it has
    /// handed out.
    fn counting_source(n: usize, size: usize, polled: Arc<AtomicUsize>) -> RelaySource {
        let chunks: Chunks = (0..n).map(|_| Ok(Bytes::from(vec![7u8; size]))).collect();
        Box::new(futures_util::stream::iter(chunks).inspect(move |_| {
            polled.fetch_add(1, Ordering::SeqCst);
        }))
    }

    fn new_relay(rate: u64) -> (Relay, Arc<RelayStats>, Arc<AtomicU64>) {
        let stats = Arc::new(RelayStats::default());
        let delivered = Arc::new(AtomicU64::new(0));
        let d = delivered.clone();
        let relay = start(
            Arc::new(Throttle::new(rate)),
            stats.clone(),
            Arc::new(Faults::default()),
            move |n| {
                d.fetch_add(n, Ordering::SeqCst);
            },
        );
        (relay, stats, delivered)
    }

    #[tokio::test]
    async fn a_slow_consumer_keeps_the_producer_blocked() {
        let (relay, stats, delivered) = new_relay(0);
        let polled = Arc::new(AtomicUsize::new(0));
        relay
            .source
            .send(counting_source(200, RELAY_CHUNK, polled.clone()))
            .ok()
            .unwrap();
        let mut body = relay.body.into_data_stream();
        // Nobody is reading: the producer may run only as far as the pipe
        // allows (channel + the chunk in the pump's hand).
        tokio::time::sleep(Duration::from_millis(150)).await;
        let ahead = polled.load(Ordering::SeqCst);
        assert!(
            ahead <= RELAY_DEPTH + 2,
            "producer ran {ahead} chunks ahead"
        );
        assert!(stats.peak() <= ((RELAY_DEPTH + 2) * RELAY_CHUNK) as u64);
        // Reading one chunk lets the producer advance by about one.
        let first = body.next().await.unwrap().unwrap();
        assert_eq!(first.len(), RELAY_CHUNK);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let after = polled.load(Ordering::SeqCst);
        assert!(after <= ahead + 2, "{after} vs {ahead}");
        assert_eq!(delivered.load(Ordering::SeqCst), RELAY_CHUNK as u64);
        // Drain the rest, slowly at first: memory stays bounded throughout.
        let mut total = first.len();
        while let Some(chunk) = body.next().await {
            total += chunk.unwrap().len();
        }
        assert_eq!(total, 200 * RELAY_CHUNK);
        assert_eq!(delivered.load(Ordering::SeqCst), total as u64);
        assert_eq!(stats.current(), 0, "everything was taken");
        assert!(
            stats.peak() <= ((RELAY_DEPTH + 2) * RELAY_CHUNK) as u64,
            "peak {}",
            stats.peak()
        );
    }

    #[tokio::test]
    async fn big_chunks_are_split() {
        let (relay, stats, _d) = new_relay(0);
        let big: Chunks = vec![Ok(Bytes::from(vec![1u8; RELAY_CHUNK * 3 + 5]))];
        relay
            .source
            .send(Box::new(futures_util::stream::iter(big)))
            .ok()
            .unwrap();
        let mut body = relay.body.into_data_stream();
        let mut sizes = Vec::new();
        while let Some(c) = body.next().await {
            sizes.push(c.unwrap().len());
        }
        assert_eq!(sizes, [RELAY_CHUNK, RELAY_CHUNK, RELAY_CHUNK, 5]);
        assert!(stats.peak() <= (RELAY_CHUNK * (RELAY_DEPTH + 2)) as u64);
    }

    #[tokio::test]
    async fn source_errors_reach_the_destination() {
        let (relay, stats, _d) = new_relay(0);
        let chunks: Chunks = vec![
            Ok(Bytes::from_static(b"abc")),
            Err(io::Error::new(io::ErrorKind::TimedOut, "stalled")),
        ];
        relay
            .source
            .send(Box::new(futures_util::stream::iter(chunks)))
            .ok()
            .unwrap();
        let mut body = relay.body.into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "abc");
        assert!(body.next().await.unwrap().is_err());
        assert_eq!(stats.current(), 0);
    }

    #[tokio::test]
    async fn no_source_ends_the_body_short() {
        let (relay, _s, _d) = new_relay(0);
        drop(relay.source);
        let mut body = relay.body.into_data_stream();
        assert!(body.next().await.is_none());
    }

    #[tokio::test]
    async fn a_destination_that_gives_up_stops_the_source() {
        let (relay, stats, _d) = new_relay(0);
        let polled = Arc::new(AtomicUsize::new(0));
        relay
            .source
            .send(counting_source(1000, RELAY_CHUNK, polled.clone()))
            .ok()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(relay.body);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let stopped_at = polled.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(polled.load(Ordering::SeqCst), stopped_at, "pump stopped");
        assert!(stopped_at < 20);
        assert_eq!(stats.current(), 0, "unread chunks are not counted");
    }

    #[tokio::test]
    async fn dropping_the_pump_stops_it() {
        let (relay, _s, _d) = new_relay(0);
        let polled = Arc::new(AtomicUsize::new(0));
        relay
            .source
            .send(counting_source(1000, RELAY_CHUNK, polled.clone()))
            .ok()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(relay.pump);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let at = polled.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(polled.load(Ordering::SeqCst), at);
    }

    #[tokio::test]
    async fn throttling_paces_the_copy() {
        // 256 KiB at 1 MiB/s takes about a quarter of a second (the first
        // piece goes at once).
        let (relay, _s, _d) = new_relay(1024 * 1024);
        let polled = Arc::new(AtomicUsize::new(0));
        relay
            .source
            .send(counting_source(8, RELAY_CHUNK, polled))
            .ok()
            .unwrap();
        let started = std::time::Instant::now();
        let mut body = relay.body.into_data_stream();
        let mut total = 0;
        while let Some(c) = body.next().await {
            total += c.unwrap().len();
        }
        let took = started.elapsed();
        assert_eq!(total, 8 * RELAY_CHUNK);
        assert!(
            took >= Duration::from_millis(150),
            "finished too fast for the limit: {took:?}"
        );
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    #[tokio::test]
    async fn the_throttle_is_shared_and_zero_is_unlimited() {
        let t = Throttle::new(0);
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            t.take(1 << 20).await;
        }
        assert!(started.elapsed() < Duration::from_millis(200));

        let t = Arc::new(Throttle::new(100_000));
        let started = std::time::Instant::now();
        let a = {
            let t = t.clone();
            tokio::spawn(async move {
                for _ in 0..5 {
                    t.take(10_000).await;
                }
            })
        };
        let b = {
            let t = t.clone();
            tokio::spawn(async move {
                for _ in 0..5 {
                    t.take(10_000).await;
                }
            })
        };
        a.await.unwrap();
        b.await.unwrap();
        // 100 KB in total at 100 KB/s, the last slot starting at ~0.9 s.
        assert!(started.elapsed() >= Duration::from_millis(700));
    }
}
