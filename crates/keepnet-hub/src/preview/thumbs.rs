//! Thumbnails and converted images: cache lookup, single-flight generation
//! with bounded concurrency, and dispatch to the tool for each source type.
//!
//! Concurrent requests for the same file share one generation
//! ([`SingleFlight`]). The generation runs on its own task and is cancelled
//! (its converter process killed) when every request waiting on it has gone
//! away, and a generation still queued for a free slot never starts in that
//! case. Slots are `previews.thumb_slots` (thumbnails) and
//! `previews.convert_slots` (converted images). A slot is held only while a
//! tool runs; fetching a source from its agent has its own, separate limit
//! (`previews.download_slots`), so a slow agent can't starve the CPU slots.

use super::cache::{CacheKey, CachedFile, Lookup, Variant};
use super::kind::{self, ThumbSource};
use super::tools::{Tools, source_feature};
use super::{FILE_FAILED_MESSAGE, THUMB_PX, image, pdf, source, video};
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry, path};
use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Runs one computation per key at a time, shared by everyone asking for
/// that key while it runs.
pub struct SingleFlight<K, V> {
    flights: Arc<Mutex<HashMap<K, Arc<Flight<V>>>>>,
}

impl<K, V> Default for SingleFlight<K, V> {
    fn default() -> Self {
        SingleFlight {
            flights: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[derive(Clone)]
enum State<V> {
    Running,
    Done(V),
    /// The computation panicked.
    Lost,
}

struct Flight<V> {
    /// Requests waiting. Changed only with the map locked.
    waiters: AtomicUsize,
    cancel: CancellationToken,
    state: watch::Sender<State<V>>,
}

/// A waiting request. Dropping it (the request went away) cancels the
/// computation if it was the last one.
struct Waiter<K: Hash + Eq, V> {
    flights: Arc<Mutex<HashMap<K, Arc<Flight<V>>>>>,
    key: K,
    flight: Arc<Flight<V>>,
}

impl<K: Hash + Eq, V> Drop for Waiter<K, V> {
    fn drop(&mut self) {
        let mut map = self.flights.lock().expect("single-flight map poisoned");
        if self.flight.waiters.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.flight.cancel.cancel();
            if map
                .get(&self.key)
                .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
            {
                map.remove(&self.key);
            }
        }
    }
}

impl<K, V> SingleFlight<K, V>
where
    K: Hash + Eq + Clone + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// The result of `make()` for `key`: joins a computation already running
    /// for the key, or starts one. `None` if the computation was lost
    /// (panicked). Dropping the returned future leaves the computation; it is
    /// cancelled when no waiter is left.
    pub async fn run<F, Fut>(&self, key: K, make: F) -> Option<V>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = V> + Send + 'static,
    {
        let (flight, joined) = {
            let mut map = self.flights.lock().expect("single-flight map poisoned");
            match map.get(&key) {
                Some(f) if !f.cancel.is_cancelled() => {
                    f.waiters.fetch_add(1, Ordering::SeqCst);
                    (f.clone(), true)
                }
                _ => {
                    let (state, _rx) = watch::channel(State::Running);
                    let f = Arc::new(Flight {
                        waiters: AtomicUsize::new(1),
                        cancel: CancellationToken::new(),
                        state,
                    });
                    map.insert(key.clone(), f.clone());
                    (f, false)
                }
            }
        };
        let waiter = Waiter {
            flights: self.flights.clone(),
            key: key.clone(),
            flight: flight.clone(),
        };
        let mut rx = flight.state.subscribe();
        if !joined {
            self.spawn(key, flight.clone(), make);
        }
        let done = rx.wait_for(|s| !matches!(s, State::Running)).await;
        let out = match done.as_deref() {
            Ok(State::Done(v)) => Some(v.clone()),
            _ => None,
        };
        drop(done);
        drop(waiter);
        out
    }

    fn spawn<F, Fut>(&self, key: K, flight: Arc<Flight<V>>, make: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = V> + Send + 'static,
    {
        let flights = self.flights.clone();
        tokio::spawn(async move {
            let mut work = tokio::spawn(async move { make().await });
            let outcome = tokio::select! {
                _ = flight.cancel.cancelled() => {
                    // Dropping the future kills whatever it was running.
                    work.abort();
                    return;
                }
                r = &mut work => r,
            };
            flight.state.send_replace(match outcome {
                Ok(v) => State::Done(v),
                Err(_) => State::Lost,
            });
            let mut map = flights.lock().expect("single-flight map poisoned");
            if map.get(&key).is_some_and(|f| Arc::ptr_eq(f, &flight)) {
                map.remove(&key);
            }
        });
    }

    /// Computations in flight (tests).
    pub fn in_flight(&self) -> usize {
        self.flights
            .lock()
            .expect("single-flight map poisoned")
            .len()
    }
}

/// A thumbnail or converted image and the version of the source it was made
/// from (which may differ from the version that was asked for).
#[derive(Debug, Clone)]
pub struct Derived {
    pub file: CachedFile,
    /// Size and mtime (-1: none) of the source, as the content was made from.
    pub size: u64,
    pub mtime_ms: i64,
}

impl Derived {
    fn of(file: CachedFile, key: &CacheKey) -> Derived {
        Derived {
            file,
            size: key.size,
            mtime_ms: key.mtime_ms,
        }
    }

    /// Whether this was made from the version `wanted` (`v=<size>-<mtime_ms>`
    /// from the client). Only then may the response be cached as immutable:
    /// the URL names exactly the content.
    pub fn is_version(&self, wanted: Option<(u64, i64)>) -> bool {
        wanted == Some((self.size, self.mtime_ms))
    }
}

/// The in-flight thumbnail and conversion jobs of one hub.
pub type Flights = SingleFlight<CacheKey, ApiResult<Derived>>;

/// The error for a feature this hub can't provide, with the reason from the
/// capabilities.
pub fn check_supported(tools: &Tools, src: ThumbSource) -> ApiResult<()> {
    match tools.disabled_reason(source_feature(src)) {
        Some(reason) => Err(ApiErr::new(ErrorCode::Unsupported, reason)),
        None => Ok(()),
    }
}

/// A failure as stored in the cache, so a repeat request gets the same error.
pub fn failure_json(e: &ApiErr) -> String {
    serde_json::to_string(&e.0).unwrap_or_else(|_| e.0.message.clone())
}

/// The error behind a stored failure.
pub fn failure_err(stored: &str) -> ApiErr {
    match serde_json::from_str::<ErrorBody>(stored) {
        Ok(body) => ApiErr(body),
        Err(_) => ApiErr::new(ErrorCode::Io, FILE_FAILED_MESSAGE),
    }
}

/// Failures worth remembering: the file itself can't be previewed. These are
/// a tool that ran and exited non-zero ([`FILE_FAILED_MESSAGE`]: `ToolError`
/// turns that, and only that, into this message), a file over the size
/// limit, and a file with nothing to show (no cover art). Everything else may
/// be about the moment, so it is retried: timeouts, a tool killed by a signal
/// or one that wouldn't start (image conversions report those as
/// [`super::INTERRUPTED_MESSAGE`]), a missing tool, an offline node, a failed
/// download. All remembered failures are forgotten when the hub restarts.
pub fn cacheable(e: &ApiErr) -> bool {
    match e.code() {
        ErrorCode::Unsupported => {
            source::is_too_large(e) || e.0.message == "this file has no cover art"
        }
        ErrorCode::Io => e.0.message == FILE_FAILED_MESSAGE,
        _ => false,
    }
}

/// The thumbnail or converted image for `entry`, from the cache or made now.
/// `variant` is [`Variant::Thumb`] or [`Variant::Image`].
pub async fn get_or_create(
    state: &Shared,
    node_id: &str,
    entry: &FileEntry,
    variant: Variant,
) -> ApiResult<Derived> {
    let key = CacheKey::new(node_id, &entry.path, entry.size, entry.mtime_ms, variant);
    let (st, node, e, k) = (
        state.clone(),
        node_id.to_string(),
        entry.clone(),
        key.clone(),
    );
    state
        .previews
        .flights
        .run(key, move || generate(st, node, e, k))
        .await
        .unwrap_or_else(|| Err(ApiErr::internal("a preview worker crashed")))
}

async fn generate(
    state: Shared,
    node_id: String,
    entry: FileEntry,
    key: CacheKey,
) -> ApiResult<Derived> {
    let previews = &state.previews;
    // A flight that just finished may have made it already.
    match previews.cache.get(&key).await {
        Lookup::Hit(f) => return Ok(Derived::of(f, &key)),
        Lookup::Failed(reason) => return Err(failure_err(&reason)),
        Lookup::Miss => {}
    }
    let name = path::file_name(&entry.path).to_string();
    let Some(src) = kind::thumb_source(&name) else {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "there is no preview image for this kind of file",
        ));
    };
    let tools = previews.tools().await;
    check_supported(&tools, src)?;
    let scratch = previews.cache.scratch_dir();

    // Everything but video and audio needs a local copy. Downloading has its
    // own limit; the permit is kept until a tool slot is won, so the copies
    // waiting for a slot stay few. Waiting costs nothing: if every request
    // gives up, the whole job is dropped and takes nothing.
    let download = match src {
        ThumbSource::Video | ThumbSource::Audio => None,
        _ => Some(
            previews
                .download_slots
                .acquire()
                .await
                .map_err(|_| ApiErr::internal("preview slots closed"))?,
        ),
    };
    let (local, actual) = match src {
        ThumbSource::Video | ThumbSource::Audio => (None, key.clone()),
        _ => {
            let suffix = if src == ThumbSource::Pdf {
                ".pdf".to_string()
            } else {
                image::suffix_for(&name)
            };
            match source::fetch_to_temp(
                &state,
                scratch,
                &node_id,
                &entry.path,
                &suffix,
                previews.config.max_input_bytes(),
            )
            .await
            {
                // The file may have changed since it was listed: the copy
                // is what gets previewed, so it names the cache entry.
                Ok(t) => {
                    let actual = key.with_stat(t.size, t.mtime_ms);
                    (Some(t), actual)
                }
                Err(e) => {
                    if source::is_too_large(&e) {
                        previews.cache.put_failure(&key, &failure_json(&e)).await;
                    }
                    return Err(e);
                }
            }
        }
    };
    if actual != key {
        match previews.cache.get(&actual).await {
            Lookup::Hit(f) => return Ok(Derived::of(f, &actual)),
            Lookup::Failed(reason) => return Err(failure_err(&reason)),
            Lookup::Miss => {}
        }
    }

    let slots = match key.variant {
        Variant::Image => &previews.convert_slots,
        _ => &previews.thumb_slots,
    };
    let _slot = slots
        .acquire()
        .await
        .map_err(|_| ApiErr::internal("preview slots closed"))?;
    drop(download);

    let out = tempfile::Builder::new()
        .prefix("out-")
        .suffix(".webp")
        .tempfile_in(scratch)
        .map_err(ApiErr::internal)?
        .into_temp_path();

    let cfg = &previews.config;
    let made: ApiResult<&'static str> = match (src, &local) {
        (ThumbSource::Video | ThumbSource::Audio, _) => {
            video::poster(&state, &tools, &node_id, &entry, THUMB_PX, &out).await
        }
        (ThumbSource::Pdf, Some(t)) => pdf::thumbnail(cfg, &tools, &t.path, THUMB_PX, &out).await,
        (_, Some(t)) if key.variant == Variant::Image => {
            image::convert(cfg, &tools.image, src, &t.path, &out).await
        }
        (_, Some(t)) => image::thumbnail(cfg, &tools.image, src, &t.path, &out).await,
        (_, None) => Err(ApiErr::internal("no local copy of the file")),
    };
    match made {
        Ok(mime) => {
            let file = previews
                .cache
                .put(&actual, &out, mime)
                .await
                .map_err(ApiErr::internal)?;
            Ok(Derived::of(file, &actual))
        }
        Err(e) => {
            if cacheable(&e) {
                previews.cache.put_failure(&actual, &failure_json(&e)).await;
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use tokio::sync::Semaphore;

    struct Flag(Arc<AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    async fn settle<F: Fn() -> bool>(what: &str, f: F) {
        for _ in 0..200 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn concurrent_requests_share_one_computation() {
        let sf: Arc<SingleFlight<&'static str, u32>> = Arc::new(SingleFlight::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let (sf, runs, gate) = (sf.clone(), runs.clone(), gate.clone());
            tasks.push(tokio::spawn(async move {
                sf.run("k", move || async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    gate.notified().await;
                    42
                })
                .await
            }));
        }
        settle("all waiters to join", || {
            sf.flights
                .lock()
                .unwrap()
                .get("k")
                .is_some_and(|f| f.waiters.load(Ordering::SeqCst) == 5)
        })
        .await;
        gate.notify_one();
        for t in tasks {
            assert_eq!(t.await.unwrap(), Some(42));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(sf.in_flight(), 0);
        // Afterwards a new request computes again.
        let again = sf.run("k", || async { 7 }).await;
        assert_eq!(again, Some(7));
    }

    #[tokio::test]
    async fn cancelled_when_every_waiter_is_gone() {
        let sf: Arc<SingleFlight<&'static str, u32>> = Arc::new(SingleFlight::default());
        let dropped = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let make = |dropped: Arc<AtomicBool>, started: Arc<AtomicBool>| {
            move || async move {
                let _flag = Flag(dropped);
                started.store(true, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(3600)).await;
                1
            }
        };
        let a = tokio::spawn({
            let (sf, d, s) = (sf.clone(), dropped.clone(), started.clone());
            async move { sf.run("k", make(d, s)).await }
        });
        settle("the job to start", || started.load(Ordering::SeqCst)).await;
        let b = tokio::spawn({
            let (sf, d, s) = (sf.clone(), dropped.clone(), started.clone());
            async move { sf.run("k", make(d, s)).await }
        });
        settle("the second waiter", || {
            sf.flights
                .lock()
                .unwrap()
                .get("k")
                .is_some_and(|f| f.waiters.load(Ordering::SeqCst) == 2)
        })
        .await;

        // One waiter leaving doesn't stop the job.
        a.abort();
        let _ = a.await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!dropped.load(Ordering::SeqCst), "still has a waiter");
        assert_eq!(sf.in_flight(), 1);

        // The last one leaving does.
        b.abort();
        let _ = b.await;
        settle("the job to be dropped", || dropped.load(Ordering::SeqCst)).await;
        assert_eq!(sf.in_flight(), 0);

        // And the key is free again.
        assert_eq!(sf.run("k", || async { 9 }).await, Some(9));
    }

    #[tokio::test]
    async fn a_job_waiting_for_a_slot_never_starts_if_everyone_leaves() {
        let sf: Arc<SingleFlight<&'static str, u32>> = Arc::new(SingleFlight::default());
        let slots = Arc::new(Semaphore::new(1));
        let busy = slots.clone().acquire_owned().await.unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let waiter = tokio::spawn({
            let (sf, slots, started) = (sf.clone(), slots.clone(), started.clone());
            async move {
                sf.run("k", move || async move {
                    let _slot = slots.acquire().await.unwrap();
                    started.store(true, Ordering::SeqCst);
                    1
                })
                .await
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        waiter.abort();
        let _ = waiter.await;
        drop(busy);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !started.load(Ordering::SeqCst),
            "the queued job must not run"
        );
        assert_eq!(slots.available_permits(), 1, "and holds no slot");
    }

    #[tokio::test]
    async fn a_panicking_job_is_reported_as_lost() {
        let sf: SingleFlight<&'static str, u32> = SingleFlight::default();
        let r = sf
            .run("k", || async {
                panic!("boom");
                #[allow(unreachable_code)]
                1
            })
            .await;
        assert_eq!(r, None);
        assert_eq!(sf.in_flight(), 0);
    }

    #[test]
    fn failures_round_trip_through_the_cache_text() {
        let e = source::too_large(5 * 1024 * 1024);
        let back = failure_err(&failure_json(&e));
        assert_eq!(back.0.code, ErrorCode::Unsupported);
        assert_eq!(back.0.message, e.0.message);
        assert_eq!(failure_err("garbage").0.code, ErrorCode::Io);
        assert_eq!(failure_err("garbage").0.message, FILE_FAILED_MESSAGE);
    }

    #[test]
    fn only_failures_of_the_file_itself_are_remembered() {
        use super::super::INTERRUPTED_MESSAGE;
        use super::super::process::ToolError;
        let from_tool = |e: ToolError| ApiErr::from(e);
        // A tool that ran and exited non-zero: the file is the problem.
        assert!(cacheable(&from_tool(ToolError::Failed {
            tool: "vips".into(),
            status: "exit status: 1".into(),
            stderr: "not an image".into(),
        })));
        assert!(cacheable(&source::too_large(1 << 20)));
        assert!(cacheable(&ApiErr::new(
            ErrorCode::Unsupported,
            "this file has no cover art"
        )));
        // Anything that may be about the moment is retried.
        assert!(!cacheable(&from_tool(ToolError::Timeout {
            tool: "vips".into(),
            secs: 30
        })));
        assert!(!cacheable(&from_tool(ToolError::Missing("vips".into()))));
        assert!(!cacheable(&ApiErr::new(ErrorCode::Io, INTERRUPTED_MESSAGE)));
        assert!(!cacheable(&ApiErr::new(
            ErrorCode::Unsupported,
            "this hub doesn't have ffmpeg"
        )));
        for code in [
            ErrorCode::NodeOffline,
            ErrorCode::Timeout,
            ErrorCode::Internal,
            ErrorCode::NotFound,
            ErrorCode::RateLimited,
        ] {
            assert!(
                !cacheable(&ApiErr::new(code, FILE_FAILED_MESSAGE)),
                "{code:?}"
            );
        }
    }

    #[test]
    fn immutable_only_for_the_version_the_content_was_made_from() {
        let key = CacheKey::new("n", "/a.jpg", 100, Some(5_000), Variant::Thumb);
        let file = CachedFile::for_test(&key);
        let made = Derived::of(file, &key);
        assert!(made.is_version(Some((100, 5_000))));
        // The agent reported another version than the content came from.
        assert!(!made.is_version(Some((100, 5_001))));
        assert!(!made.is_version(Some((101, 5_000))));
        assert!(!made.is_version(None));
        let none = CacheKey::new("n", "/a.jpg", 100, None, Variant::Thumb);
        assert!(Derived::of(CachedFile::for_test(&none), &none).is_version(Some((100, -1))));
    }

    #[test]
    fn unsupported_feature_message_comes_from_the_capabilities() {
        let tools = Tools::none();
        let err = check_supported(&tools, ThumbSource::Heic).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unsupported);
        assert!(err.0.message.contains("libheif"));
    }
}
