//! The on-disk preview cache: thumbnails, converted images and Office PDFs.
//!
//! Files live under `<data_dir>/previews/` (sharded by the first two hex
//! digits of the key digest), indexed in the `preview_cache` table
//! (migrations/0003_previews.sql) for size accounting and LRU eviction under
//! `preview_cache_mb`. A failed conversion is remembered too (a negative
//! entry with no file) so a corrupt file isn't retried on every scroll.
//!
//! # Consistency
//!
//! A file and its row must never disagree for long, whatever gets cancelled:
//!
//! - Every change that pairs a file with its row (installing a file, evicting,
//!   dropping a stale row, the startup sweep) holds one lock, so an eviction
//!   can't unlink the file a concurrent `put` of the same key just installed.
//! - [`Cache::put`] does its work on a detached task: a caller that goes away
//!   between the rename and the insert can't leave a file without a row, and
//!   eviction started by a `put` always runs to the end.
//! - A failure never replaces a row that has a file.
//! - A background sweep at startup removes whatever is left over anyway (a
//!   crash, a hand-edited directory): files without a row, rows without a file.
//!
//! # Cost
//!
//! The cache keeps a running total of file bytes (loaded from the database at
//! startup), so a `put` under the limit touches no table. Over the limit it
//! evicts in pages (`ORDER BY used_ms LIMIT n`). Expired failures are swept at
//! most once an hour. Recency is tracked in memory and written to the
//! database in batches, so a hit costs one indexed read and no write.
//!
//! A hit holds the file open ([`CachedFile::read`]), so a response can't be
//! lost to an eviction that lands a moment after the lookup.
//!
//! # Failures
//!
//! Failures are only worth remembering when the file is the problem (the
//! caller decides). They are forgotten when the hub restarts, so installing a
//! missing tool or raising a size limit takes effect without waiting a day.

use super::hls::HlsProfile;
use crate::db::{Db, DbError};
use crate::util::{now_ms, sha256_hex};
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a failure is remembered.
pub const NEGATIVE_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// Eviction frees space down to this share of the limit.
const EVICT_TO_PERCENT: u64 = 90;
/// Pending recency updates are written when this many pile up...
const TOUCH_BATCH: usize = 256;
/// ...or when the last write is this old.
const TOUCH_INTERVAL: Duration = Duration::from_secs(60);
/// Expired failures are deleted at most this often.
const EXPIRY_SWEEP_MS: i64 = 60 * 60 * 1000;
/// Rows read per query when evicting or sweeping.
const PAGE: i64 = 200;

/// What kind of derived file an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Variant {
    /// A thumbnail, longest edge `THUMB_PX`.
    Thumb,
    /// A full image converted to WebP for display.
    Image,
    /// An Office document converted to PDF.
    OfficePdf,
    /// The init segment (`ftyp` + `moov`) of a video's or audio file's HLS
    /// stream, for one encoder profile.
    HlsInit(HlsProfile),
    /// One media segment of an HLS stream: profile and segment index.
    HlsSegment(HlsProfile, u32),
}

impl Variant {
    /// The value of the `variant` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Variant::Thumb => "thumb",
            Variant::Image => "image",
            Variant::OfficePdf => "office-pdf",
            Variant::HlsInit(_) => "hls-init",
            Variant::HlsSegment(..) => "hls-seg",
        }
    }

    /// What goes into [`CacheKey::digest`]. The first three are exactly their
    /// [`as_str`](Variant::as_str), so entries made before HLS existed stay
    /// valid.
    fn digest_label(self) -> String {
        match self {
            Variant::HlsInit(p) => format!("hls-init:{}", p.as_str()),
            Variant::HlsSegment(p, n) => format!("hls-seg:{}:{n}", p.as_str()),
            other => other.as_str().to_string(),
        }
    }
}

/// Identifies a derived file: the source's node, path, size and mtime, plus
/// the variant. A changed file has a new key, so stale entries are never
/// served; they age out through LRU eviction.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub node_id: String,
    pub path: String,
    pub size: u64,
    /// -1 when the agent reported no mtime.
    pub mtime_ms: i64,
    pub variant: Variant,
}

impl CacheKey {
    pub fn new(
        node_id: &str,
        path: &str,
        size: u64,
        mtime_ms: Option<i64>,
        variant: Variant,
    ) -> Self {
        CacheKey {
            node_id: node_id.to_string(),
            path: path.to_string(),
            size,
            mtime_ms: mtime_ms.unwrap_or(-1),
            variant,
        }
    }

    /// The same file and variant at a different size and mtime.
    pub fn with_stat(&self, size: u64, mtime_ms: Option<i64>) -> Self {
        CacheKey {
            size,
            mtime_ms: mtime_ms.unwrap_or(-1),
            ..self.clone()
        }
    }

    /// Lower-case hex SHA-256 over every field; the entry's file name.
    pub fn digest(&self) -> String {
        // NUL can't appear in a node id or a path, so the fields can't run
        // into each other.
        sha256_hex(&format!(
            "{}\0{}\0{}\0{}\0{}",
            self.node_id,
            self.path,
            self.size,
            self.mtime_ms,
            self.variant.digest_label()
        ))
    }
}

/// A cached file, ready to serve. It holds the file open when it came from
/// [`Cache::get`] or [`Cache::put`], so eviction can't take it away from a
/// response that is about to be sent; read it with [`CachedFile::read`].
#[derive(Debug, Clone)]
pub struct CachedFile {
    pub path: PathBuf,
    pub mime: String,
    pub bytes: u64,
    file: Option<Arc<std::fs::File>>,
}

impl PartialEq for CachedFile {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.mime == other.mime && self.bytes == other.bytes
    }
}

impl Eq for CachedFile {}

impl CachedFile {
    #[cfg(test)]
    pub(crate) fn for_test(key: &CacheKey) -> CachedFile {
        CachedFile {
            path: PathBuf::from(format!("/nowhere/{}.webp", key.digest())),
            mime: "image/webp".into(),
            bytes: 1,
            file: None,
        }
    }

    /// The file's whole content, from the handle taken at lookup time (so it
    /// reads even if the file has been evicted since).
    pub async fn read(&self) -> io::Result<Vec<u8>> {
        match &self.file {
            Some(file) => {
                let file = file.clone();
                tokio::task::spawn_blocking(move || read_all(&file))
                    .await
                    .map_err(io::Error::other)?
            }
            None => tokio::fs::read(&self.path).await,
        }
    }
}

#[cfg(unix)]
fn read_all(file: &std::fs::File) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    let len = file.metadata()?.len() as usize;
    let mut buf = vec![0u8; len];
    let mut at = 0;
    while at < len {
        let n = file.read_at(&mut buf[at..], at as u64)?;
        if n == 0 {
            break;
        }
        at += n;
    }
    buf.truncate(at);
    Ok(buf)
}

#[cfg(not(unix))]
fn read_all(file: &std::fs::File) -> io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(0))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Hit(CachedFile),
    /// An earlier attempt failed, with the reason it gave.
    Failed(String),
    Miss,
}

struct Touches {
    pending: HashMap<String, i64>,
    flushed_at: Instant,
}

/// One row of the index.
struct Row {
    mime: Option<String>,
    bytes: i64,
    failure: Option<String>,
    created_ms: i64,
}

struct Inner {
    root: PathBuf,
    scratch: PathBuf,
    db: Db,
    limit_bytes: u64,
    /// Strictly increasing millisecond clock, so recency order is exact even
    /// when several entries are touched within one millisecond.
    clock: AtomicI64,
    touches: Mutex<Touches>,
    /// Serializes everything that pairs a file with its row.
    commit: tokio::sync::Mutex<()>,
    /// Bytes of stored files; -1 until known. Changed under `commit`.
    total: AtomicI64,
    /// When this cache started: failures older than that are from an earlier
    /// run and are ignored.
    started_ms: AtomicI64,
    /// The next time expired failures may be swept.
    next_expiry_ms: AtomicI64,
    /// True once the startup sweep has finished (or wasn't started).
    settled: tokio::sync::watch::Sender<bool>,
}

/// The cache. Cheap to share by reference; `put` and the startup sweep run on
/// their own tasks.
pub struct Cache {
    inner: Arc<Inner>,
}

/// File extension for a MIME type.
fn extension_for(mime: &str) -> &'static str {
    match mime {
        "image/webp" => "webp",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "application/pdf" => "pdf",
        "video/mp4" => "mp4",
        "audio/mp4" => "m4a",
        _ => "bin",
    }
}

fn is_known_extension(ext: &str) -> bool {
    matches!(ext, "webp" | "jpg" | "png" | "pdf" | "mp4" | "m4a" | "bin")
}

/// A file found in a shard directory.
struct StoredFile {
    stem: String,
    ext: String,
    path: PathBuf,
}

impl Cache {
    /// Creates `root` (and its scratch directory) if needed. Leftover
    /// scratch files from a previous run are removed. When called inside a
    /// tokio runtime, a background task then forgets failures from earlier
    /// runs and reconciles the files with the index; without a runtime (a
    /// plain unit test) call [`Cache::reconcile`] when you want that.
    pub fn new(root: PathBuf, db: Db, limit_bytes: u64) -> Cache {
        let scratch = root.join("tmp");
        if let Err(e) = std::fs::create_dir_all(&scratch) {
            tracing::error!("can't create the preview cache at {}: {e}", root.display());
        }
        if let Ok(entries) = std::fs::read_dir(&scratch) {
            for entry in entries.flatten() {
                let p = entry.path();
                let _ = if p.is_dir() {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
            }
        }
        let inner = Arc::new(Inner {
            root,
            scratch,
            db,
            limit_bytes,
            clock: AtomicI64::new(0),
            touches: Mutex::new(Touches {
                pending: HashMap::new(),
                flushed_at: Instant::now(),
            }),
            commit: tokio::sync::Mutex::new(()),
            total: AtomicI64::new(-1),
            started_ms: AtomicI64::new(now_ms()),
            next_expiry_ms: AtomicI64::new(0),
            settled: tokio::sync::watch::Sender::new(false),
        });
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let inner = inner.clone();
            handle.spawn(async move {
                inner.clone().startup().await;
                inner.settled.send_replace(true);
            });
        } else {
            inner.settled.send_replace(true);
        }
        Cache { inner }
    }

    /// Waits until the startup sweep has finished (tests use this to avoid
    /// racing it).
    pub async fn settled(&self) {
        let mut rx = self.inner.settled.subscribe();
        let _ = rx.wait_for(|done| *done).await;
    }

    /// A directory for temporary files on the same filesystem as the cache,
    /// so finished files can be renamed into place.
    pub fn scratch_dir(&self) -> &Path {
        &self.inner.scratch
    }

    /// Looks a key up. A hit marks the entry as recently used and holds the
    /// file open.
    pub async fn get(&self, key: &CacheKey) -> Lookup {
        self.inner.get(key).await
    }

    /// Moves `file` (in `scratch_dir`) into the cache under `key` and
    /// evicts least-recently-used entries if the cache is over its limit.
    /// The work runs on its own task, so dropping this future never leaves a
    /// file without its row.
    pub async fn put(
        &self,
        key: &CacheKey,
        file: &Path,
        mime: &str,
    ) -> std::io::Result<CachedFile> {
        let inner = self.inner.clone();
        let (key, file, mime) = (key.clone(), file.to_path_buf(), mime.to_string());
        tokio::spawn(async move { inner.commit(key, file, mime).await })
            .await
            .map_err(io::Error::other)?
    }

    /// Remembers that making `key` failed. Never replaces a stored file.
    pub async fn put_failure(&self, key: &CacheKey, reason: &str) {
        self.inner.put_failure(key, reason).await;
    }

    /// Total bytes and entries (files and failures) in the index.
    pub async fn stats(&self) -> (u64, u64) {
        self.inner
            .db
            .call(|c| {
                c.query_row(
                    "SELECT COALESCE(SUM(bytes), 0), COUNT(*) FROM preview_cache",
                    [],
                    |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
                )
            })
            .await
            .unwrap_or((0, 0))
    }

    /// The running total of stored file bytes the cache is evicting against.
    pub async fn used_bytes(&self) -> u64 {
        let _guard = self.inner.commit.lock().await;
        self.inner.total_locked().await.max(0) as u64
    }

    /// Removes files that have no row and rows whose file is gone; returns
    /// how many of each. Also loads the running total. Runs at startup in the
    /// background.
    pub async fn reconcile(&self) -> (usize, usize) {
        self.inner.reconcile().await
    }
}

impl Inner {
    fn tick(&self) -> i64 {
        let now = now_ms();
        let mut prev = self.clock.load(Ordering::Relaxed);
        loop {
            let next = now.max(prev + 1);
            match self
                .clock
                .compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }

    fn file_path(&self, digest: &str, mime: &str) -> PathBuf {
        self.root
            .join(&digest[..2])
            .join(format!("{digest}.{}", extension_for(mime)))
    }

    async fn startup(self: Arc<Self>) {
        let started = self.started_ms.load(Ordering::Relaxed);
        let _ = self
            .db
            .call(move |c| {
                c.execute(
                    "DELETE FROM preview_cache WHERE mime IS NULL AND created_ms < ?1",
                    [started],
                )
            })
            .await;
        let (files, rows) = self.reconcile().await;
        if files > 0 || rows > 0 {
            tracing::info!(
                "preview cache: removed {files} stray file(s) and {rows} row(s) without a file"
            );
        }
    }

    async fn row(&self, digest: &str) -> Result<Option<Row>, DbError> {
        let d = digest.to_string();
        self.db
            .call(move |c| {
                c.query_row(
                    "SELECT mime, bytes, failure, created_ms FROM preview_cache WHERE key = ?1",
                    [d],
                    |r| {
                        Ok(Row {
                            mime: r.get(0)?,
                            bytes: r.get(1)?,
                            failure: r.get(2)?,
                            created_ms: r.get(3)?,
                        })
                    },
                )
                .optional()
            })
            .await
    }

    async fn get(&self, key: &CacheKey) -> Lookup {
        let digest = key.digest();
        let row = match self.row(&digest).await {
            Ok(Some(r)) => r,
            Ok(None) => return Lookup::Miss,
            Err(e) => {
                tracing::warn!("preview cache lookup failed: {e}");
                return Lookup::Miss;
            }
        };
        match row {
            Row {
                mime: Some(mime),
                bytes,
                ..
            } => {
                let path = self.file_path(&digest, &mime);
                // Opening (not just checking) the file keeps it readable
                // even if it is evicted before the response is built.
                match tokio::fs::File::open(&path).await {
                    Ok(file) => {
                        let file = Arc::new(file.into_std().await);
                        self.touch(&digest).await;
                        Lookup::Hit(CachedFile {
                            path,
                            mime,
                            bytes: bytes.max(0) as u64,
                            file: Some(file),
                        })
                    }
                    Err(_) => {
                        // Gone (evicted a moment ago, or cleaned up by
                        // hand): the caller regenerates it.
                        self.forget_missing(&digest, &path).await;
                        Lookup::Miss
                    }
                }
            }
            Row {
                mime: None,
                failure: Some(failure),
                created_ms,
                ..
            } => {
                let earlier_run = created_ms < self.started_ms.load(Ordering::Relaxed);
                if earlier_run || now_ms() - created_ms > NEGATIVE_TTL_MS {
                    let d = digest.clone();
                    let _ = self
                        .db
                        .call(move |c| {
                            c.execute(
                                "DELETE FROM preview_cache WHERE key = ?1 AND mime IS NULL",
                                [d],
                            )
                        })
                        .await;
                    Lookup::Miss
                } else {
                    Lookup::Failed(failure)
                }
            }
            Row { .. } => Lookup::Miss,
        }
    }

    /// Drops the row of an entry whose file is gone, unless the file has
    /// reappeared meanwhile (a concurrent `put`).
    async fn forget_missing(&self, digest: &str, path: &Path) {
        let _guard = self.commit.lock().await;
        if tokio::fs::metadata(path).await.is_ok() {
            return;
        }
        let _ = self.delete_file_row(digest).await;
    }

    /// Deletes the row of a stored file and takes its bytes off the total.
    /// The caller holds `commit`. Returns whether a row was deleted.
    async fn delete_file_row(&self, digest: &str) -> Result<bool, DbError> {
        let d = digest.to_string();
        let bytes = self
            .db
            .call(move |c| {
                let tx = c.transaction()?;
                let bytes: Option<i64> = tx
                    .query_row(
                        "SELECT bytes FROM preview_cache WHERE key = ?1 AND mime IS NOT NULL",
                        [&d],
                        |r| r.get(0),
                    )
                    .optional()?;
                if bytes.is_some() {
                    tx.execute("DELETE FROM preview_cache WHERE key = ?1", [&d])?;
                }
                tx.commit()?;
                Ok(bytes)
            })
            .await?;
        if let Some(bytes) = bytes {
            self.adjust_total(-bytes);
        }
        Ok(bytes.is_some())
    }

    /// Changes the running total, if it is known. The caller holds `commit`.
    fn adjust_total(&self, delta: i64) {
        let t = self.total.load(Ordering::Relaxed);
        if t >= 0 {
            self.total.store((t + delta).max(0), Ordering::Relaxed);
        }
    }

    /// The running total, loading it from the database first if needed. The
    /// caller holds `commit`.
    async fn total_locked(&self) -> i64 {
        let t = self.total.load(Ordering::Relaxed);
        if t >= 0 {
            return t;
        }
        match self.sum_bytes().await {
            Ok(sum) => {
                self.total.store(sum, Ordering::Relaxed);
                sum
            }
            Err(e) => {
                tracing::warn!("couldn't total the preview cache: {e}");
                0
            }
        }
    }

    async fn sum_bytes(&self) -> Result<i64, DbError> {
        self.db
            .call(|c| {
                c.query_row(
                    "SELECT COALESCE(SUM(bytes), 0) FROM preview_cache WHERE mime IS NOT NULL",
                    [],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
    }

    /// Records a use. The database is written in batches.
    async fn touch(&self, digest: &str) {
        let now = self.tick();
        let batch = {
            let mut t = self.touches.lock().expect("preview touches poisoned");
            t.pending.insert(digest.to_string(), now);
            if t.pending.len() >= TOUCH_BATCH || t.flushed_at.elapsed() >= TOUCH_INTERVAL {
                t.flushed_at = Instant::now();
                Some(std::mem::take(&mut t.pending))
            } else {
                None
            }
        };
        if let Some(batch) = batch {
            self.write_touches(batch).await;
        }
    }

    async fn flush_touches(&self) {
        let batch = {
            let mut t = self.touches.lock().expect("preview touches poisoned");
            t.flushed_at = Instant::now();
            std::mem::take(&mut t.pending)
        };
        self.write_touches(batch).await;
    }

    async fn write_touches(&self, batch: HashMap<String, i64>) {
        if batch.is_empty() {
            return;
        }
        let result = self
            .db
            .call(move |c| {
                let tx = c.transaction()?;
                {
                    let mut st = tx.prepare(
                        "UPDATE preview_cache SET used_ms = MAX(used_ms, ?2) WHERE key = ?1",
                    )?;
                    for (key, at) in &batch {
                        st.execute(params![key, at])?;
                    }
                }
                tx.commit()
            })
            .await;
        if let Err(e) = result {
            tracing::warn!("couldn't record preview cache use: {e}");
        }
    }

    /// Installs `file` as the entry for `key`. Runs on a detached task (see
    /// [`Cache::put`]) under the commit lock.
    async fn commit(&self, key: CacheKey, file: PathBuf, mime: String) -> io::Result<CachedFile> {
        let digest = key.digest();
        let dest = self.file_path(&digest, &mime);
        let _guard = self.commit.lock().await;
        let old = self.row(&digest).await.map_err(io::Error::other)?;
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let bytes = tokio::fs::metadata(&file).await?.len();
        tokio::fs::rename(&file, &dest).await?;

        match self.record(&key, &digest, &dest, &mime, bytes).await {
            Ok(handle) => {
                // A file stored under another extension (the same key, a
                // different MIME type) would otherwise be orphaned.
                let old_file = old.as_ref().and_then(|r| r.mime.as_deref());
                if let Some(old_mime) = old_file {
                    let old_path = self.file_path(&digest, old_mime);
                    if old_path != dest {
                        let _ = tokio::fs::remove_file(old_path).await;
                    }
                }
                let old_bytes = old
                    .as_ref()
                    .filter(|r| r.mime.is_some())
                    .map_or(0, |r| r.bytes);
                self.adjust_total(bytes as i64 - old_bytes);
                self.maybe_expire().await;
                self.evict_locked(&digest).await;
                Ok(CachedFile {
                    path: dest,
                    mime,
                    bytes,
                    file: Some(handle),
                })
            }
            Err(e) => {
                // No row for the file, so no file (and a row that was there
                // before may now describe content that is gone).
                let _ = tokio::fs::remove_file(&dest).await;
                let _ = self.delete_file_row(&digest).await;
                self.total.store(-1, Ordering::Relaxed);
                Err(e)
            }
        }
    }

    /// Opens the installed file and writes its row.
    async fn record(
        &self,
        key: &CacheKey,
        digest: &str,
        dest: &Path,
        mime: &str,
        bytes: u64,
    ) -> io::Result<Arc<std::fs::File>> {
        let handle = Arc::new(tokio::fs::File::open(dest).await?.into_std().await);
        let now = self.tick();
        let (d, node, path, variant, mime) = (
            digest.to_string(),
            key.node_id.clone(),
            key.path.clone(),
            key.variant.as_str(),
            mime.to_string(),
        );
        self.db
            .call(move |c| {
                c.execute(
                    "INSERT OR REPLACE INTO preview_cache \
                     (key, node_id, path, variant, mime, bytes, failure, created_ms, used_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?7)",
                    params![d, node, path, variant, mime, bytes as i64, now],
                )
            })
            .await
            .map_err(io::Error::other)?;
        Ok(handle)
    }

    async fn put_failure(&self, key: &CacheKey, reason: &str) {
        let now = self.tick();
        let (d, node, path, variant, reason) = (
            key.digest(),
            key.node_id.clone(),
            key.path.clone(),
            key.variant.as_str(),
            reason.to_string(),
        );
        // A row that has a file stays as it is: a file beats a failure.
        let result = self
            .db
            .call(move |c| {
                c.execute(
                    "INSERT INTO preview_cache \
                     (key, node_id, path, variant, mime, bytes, failure, created_ms, used_ms) \
                     VALUES (?1, ?2, ?3, ?4, NULL, 0, ?5, ?6, ?7) \
                     ON CONFLICT(key) DO UPDATE SET failure = excluded.failure, \
                     created_ms = excluded.created_ms, used_ms = excluded.used_ms \
                     WHERE preview_cache.mime IS NULL",
                    params![d, node, path, variant, reason, now_ms(), now],
                )
            })
            .await;
        if let Err(e) = result {
            tracing::warn!("couldn't record a preview failure: {e}");
        }
        self.maybe_expire().await;
    }

    /// Deletes expired failures, at most once an hour.
    async fn maybe_expire(&self) {
        let now = now_ms();
        let next = self.next_expiry_ms.load(Ordering::Relaxed);
        if now < next
            || self
                .next_expiry_ms
                .compare_exchange(
                    next,
                    now + EXPIRY_SWEEP_MS,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_err()
        {
            return;
        }
        let _ = self
            .db
            .call(move |c| {
                c.execute(
                    "DELETE FROM preview_cache WHERE mime IS NULL AND created_ms < ?1",
                    [now - NEGATIVE_TTL_MS],
                )
            })
            .await;
    }

    /// When the cache is over its limit, deletes the least recently used
    /// files down to 90% of it, a page at a time. The entry just written
    /// (`keep`) is never evicted. The caller holds `commit`, so the files
    /// removed here can't be ones a concurrent `put` just installed.
    async fn evict_locked(&self, keep: &str) {
        let limit = self.limit_bytes.min(i64::MAX as u64) as i64;
        let mut total = self.total_locked().await;
        if total <= limit {
            return;
        }
        self.flush_touches().await;
        let target =
            (limit / 100 * EVICT_TO_PERCENT as i64) + (limit % 100 * EVICT_TO_PERCENT as i64 / 100);
        while total > target {
            let keep = keep.to_string();
            let page = self
                .db
                .call(move |c| {
                    let tx = c.transaction()?;
                    let rows: Vec<(String, String, i64)> = {
                        let mut st = tx.prepare(
                            "SELECT key, mime, bytes FROM preview_cache \
                             WHERE mime IS NOT NULL AND key != ?1 \
                             ORDER BY used_ms ASC, created_ms ASC, rowid ASC LIMIT ?2",
                        )?;
                        st.query_map(params![keep, PAGE], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                        })?
                        .collect::<rusqlite::Result<_>>()?
                    };
                    let mut left = total;
                    let mut victims = Vec::new();
                    for (key, mime, bytes) in rows {
                        if left <= target {
                            break;
                        }
                        tx.execute("DELETE FROM preview_cache WHERE key = ?1", [&key])?;
                        left -= bytes.max(0);
                        victims.push((key, mime));
                    }
                    tx.commit()?;
                    Ok((victims, left))
                })
                .await;
            match page {
                Ok((victims, left)) => {
                    let done = victims.is_empty();
                    for (key, mime) in victims {
                        let _ = tokio::fs::remove_file(self.file_path(&key, &mime)).await;
                    }
                    total = left;
                    self.total.store(total, Ordering::Relaxed);
                    if done {
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!("preview cache eviction failed: {e}");
                    self.total.store(-1, Ordering::Relaxed);
                    break;
                }
            }
        }
    }

    // --- reconciliation ------------------------------------------------------

    async fn reconcile(&self) -> (usize, usize) {
        let mut files_removed = 0;
        let mut rows_removed = 0;

        // Files without a row (or under the wrong extension for their row).
        let root = self.root.clone();
        let shards = tokio::task::spawn_blocking(move || list_shards(&root))
            .await
            .unwrap_or_default();
        for shard in shards {
            let files = tokio::task::spawn_blocking(move || list_stored_files(&shard))
                .await
                .unwrap_or_default();
            for chunk in files.chunks(400) {
                let keys: Vec<String> = chunk.iter().map(|f| f.stem.clone()).collect();
                let Ok(known) = self.known_files(keys).await else {
                    continue;
                };
                for f in chunk {
                    let belongs = |mime: &String| extension_for(mime) == f.ext;
                    if known.get(&f.stem).is_some_and(belongs) {
                        continue;
                    }
                    // Look again under the lock: a `put` may have installed
                    // the file after the listing.
                    let _guard = self.commit.lock().await;
                    let row = self.row(&f.stem).await;
                    let belongs_now = matches!(
                        &row,
                        Ok(Some(Row { mime: Some(m), .. })) if extension_for(m) == f.ext
                    );
                    if row.is_ok() && !belongs_now && std::fs::remove_file(&f.path).is_ok() {
                        files_removed += 1;
                    }
                }
            }
        }

        // Rows without a file.
        let mut after = 0i64;
        loop {
            let page = self
                .db
                .call(move |c| {
                    let mut st = c.prepare(
                        "SELECT rowid, key, mime FROM preview_cache \
                         WHERE mime IS NOT NULL AND rowid > ?1 ORDER BY rowid LIMIT ?2",
                    )?;
                    st.query_map(params![after, PAGE * 2], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                })
                .await;
            let Ok(page) = page else { break };
            let Some(last) = page.last() else { break };
            after = last.0;
            for (_, key, mime) in page {
                let path = self.file_path(&key, &mime);
                if tokio::fs::metadata(&path).await.is_ok() {
                    continue;
                }
                let _guard = self.commit.lock().await;
                if tokio::fs::metadata(&path).await.is_err()
                    && self.delete_file_row(&key).await.unwrap_or(false)
                {
                    rows_removed += 1;
                }
            }
        }

        // The running total.
        let _guard = self.commit.lock().await;
        match self.sum_bytes().await {
            Ok(sum) => self.total.store(sum, Ordering::Relaxed),
            Err(e) => tracing::warn!("couldn't total the preview cache: {e}"),
        }
        (files_removed, rows_removed)
    }

    /// The MIME types stored for these keys.
    async fn known_files(&self, keys: Vec<String>) -> Result<HashMap<String, String>, DbError> {
        self.db
            .call(move |c| {
                let marks = vec!["?"; keys.len()].join(",");
                let sql = format!(
                    "SELECT key, mime FROM preview_cache WHERE mime IS NOT NULL AND key IN ({marks})"
                );
                let mut st = c.prepare(&sql)?;
                st.query_map(rusqlite::params_from_iter(keys.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()
            })
            .await
    }

    #[cfg(test)]
    fn pretend_started_at(&self, ms: i64) {
        self.started_ms.store(ms, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn allow_expiry_sweep(&self) {
        self.next_expiry_ms.store(0, Ordering::Relaxed);
    }
}

/// The two-hex-digit shard directories under `root`.
fn list_shards(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.len() == 2
                && name.chars().all(|c| c.is_ascii_hexdigit())
                && e.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|e| e.path())
        .collect()
}

/// The cache files (`<64 hex digits>.<known extension>`) in a shard
/// directory. Anything else in there is left alone.
fn list_stored_files(shard: &Path) -> Vec<StoredFile> {
    let Ok(entries) = std::fs::read_dir(shard) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().into_string().ok()?;
            let (stem, ext) = name.rsplit_once('.')?;
            let ok = stem.len() == 64
                && stem
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                && is_known_extension(ext)
                && e.file_type().is_ok_and(|t| t.is_file());
            ok.then(|| StoredFile {
                stem: stem.to_string(),
                ext: ext.to_string(),
                path,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        db: Db,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("hub.db")).unwrap();
        let root = dir.path().join("previews");
        Fixture {
            _dir: dir,
            root,
            db,
        }
    }

    fn key(path: &str) -> CacheKey {
        CacheKey::new("node-1", path, 100, Some(5_000), Variant::Thumb)
    }

    async fn add(cache: &Cache, k: &CacheKey, len: usize) -> CachedFile {
        let tmp = cache
            .scratch_dir()
            .join(format!("t-{}", crate::util::random_token(6)));
        std::fs::write(&tmp, vec![7u8; len]).unwrap();
        cache.put(k, &tmp, "image/webp").await.unwrap()
    }

    #[test]
    fn digest_depends_on_every_field() {
        let base = key("/a.jpg");
        let d = base.digest();
        assert_eq!(d.len(), 64);
        assert!(
            d.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(d, key("/a.jpg").digest());
        let mut other = base.clone();
        other.node_id = "node-2".into();
        assert_ne!(d, other.digest());
        assert_ne!(d, key("/b.jpg").digest());
        assert_ne!(d, base.with_stat(101, Some(5_000)).digest());
        assert_ne!(d, base.with_stat(100, Some(5_001)).digest());
        assert_ne!(d, base.with_stat(100, None).digest());
        let mut v = base.clone();
        v.variant = Variant::Image;
        assert_ne!(d, v.digest());
        // Fields can't be shifted into each other.
        let a = CacheKey::new("n", "/x", 1, Some(2), Variant::Thumb);
        let b = CacheKey::new("n/", "x", 1, Some(2), Variant::Thumb);
        assert_ne!(a.digest(), b.digest());
    }

    #[test]
    fn hls_variants_have_their_own_digests_and_old_ones_are_unchanged() {
        let d = |v: Variant| CacheKey::new("n", "/a.mkv", 5, Some(6), v).digest();
        // The input of the digest for the older variants is what it always was.
        for (v, label) in [
            (Variant::Thumb, "thumb"),
            (Variant::Image, "image"),
            (Variant::OfficePdf, "office-pdf"),
        ] {
            assert_eq!(v.as_str(), label);
            assert_eq!(
                d(v),
                sha256_hex(&format!("n\0/a.mkv\0{}\0{}\0{label}", 5, 6))
            );
        }
        assert_eq!(
            d(Variant::HlsInit(HlsProfile::Software)),
            sha256_hex(&format!("n\0/a.mkv\0{}\0{}\0hls-init:sw", 5, 6))
        );
        assert_eq!(
            d(Variant::HlsSegment(HlsProfile::Vaapi, 12)),
            sha256_hex(&format!("n\0/a.mkv\0{}\0{}\0hls-seg:vaapi:12", 5, 6))
        );
        let all = [
            d(Variant::HlsInit(HlsProfile::Software)),
            d(Variant::HlsInit(HlsProfile::Audio)),
            d(Variant::HlsSegment(HlsProfile::Software, 0)),
            d(Variant::HlsSegment(HlsProfile::Software, 1)),
            d(Variant::HlsSegment(HlsProfile::Audio, 1)),
            d(Variant::Thumb),
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(Variant::HlsInit(HlsProfile::Qsv).as_str(), "hls-init");
        assert_eq!(Variant::HlsSegment(HlsProfile::Qsv, 3).as_str(), "hls-seg");
        assert_eq!(extension_for("video/mp4"), "mp4");
        assert_eq!(extension_for("audio/mp4"), "m4a");
        assert!(is_known_extension("mp4") && is_known_extension("m4a"));
    }

    #[tokio::test]
    async fn put_get_and_survive_restart() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let k = key("/a.jpg");
        assert_eq!(cache.get(&k).await, Lookup::Miss);
        let put = add(&cache, &k, 1000).await;
        assert_eq!(put.bytes, 1000);
        assert_eq!(put.mime, "image/webp");
        assert!(put.path.starts_with(&f.root));
        assert!(put.path.to_string_lossy().ends_with(".webp"));
        match cache.get(&k).await {
            Lookup::Hit(h) => assert_eq!(h, put),
            other => panic!("expected a hit, got {other:?}"),
        }
        // A changed file (new size or mtime) is a different entry.
        assert_eq!(
            cache.get(&k.with_stat(101, Some(5_000))).await,
            Lookup::Miss
        );
        assert_eq!(
            cache.get(&k.with_stat(100, Some(5_001))).await,
            Lookup::Miss
        );

        // A new Cache over the same directory and database still has it.
        drop(cache);
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        assert!(matches!(cache.get(&k).await, Lookup::Hit(_)));

        // A row whose file vanished is a miss and is forgotten.
        std::fs::remove_file(&put.path).unwrap();
        assert_eq!(cache.get(&k).await, Lookup::Miss);
        assert_eq!(cache.stats().await, (0, 0));
    }

    #[tokio::test]
    async fn scratch_is_wiped_at_startup() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let stale = cache.scratch_dir().join("left-over.tmp");
        std::fs::write(&stale, b"x").unwrap();
        std::fs::create_dir_all(cache.scratch_dir().join("lo-profile")).unwrap();
        std::fs::write(cache.scratch_dir().join("lo-profile/x"), b"y").unwrap();
        drop(cache);
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        assert!(cache.scratch_dir().is_dir());
        assert_eq!(std::fs::read_dir(cache.scratch_dir()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn lru_eviction_order_and_size_accounting() {
        let f = fixture();
        // 1000-byte limit; eviction frees down to 900.
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1000);
        cache.settled().await;
        let (a, b, c, d) = (key("/a"), key("/b"), key("/c"), key("/d"));
        let pa = add(&cache, &a, 300).await;
        let pb = add(&cache, &b, 300).await;
        let pc = add(&cache, &c, 300).await;
        assert_eq!(cache.stats().await, (900, 3));
        // Use `a`, so `b` is now the least recently used.
        assert!(matches!(cache.get(&a).await, Lookup::Hit(_)));
        // 1200 bytes > 1000: evict from the oldest until at most 900 remain.
        let pd = add(&cache, &d, 300).await;
        assert_eq!(
            cache.get(&b).await,
            Lookup::Miss,
            "b was least recently used"
        );
        assert!(!pb.path.exists());
        assert!(matches!(cache.get(&a).await, Lookup::Hit(_)));
        assert!(matches!(cache.get(&c).await, Lookup::Hit(_)));
        assert!(matches!(cache.get(&d).await, Lookup::Hit(_)));
        assert!(pa.path.exists() && pc.path.exists() && pd.path.exists());
        assert_eq!(cache.stats().await, (900, 3));

        // a, c and d were just read, in that order, so a is the oldest now.
        let e = key("/e");
        add(&cache, &e, 400).await;
        // 1300 bytes: evict a (300) -> 1000, still > 900 -> evict c -> 700.
        assert_eq!(cache.get(&a).await, Lookup::Miss);
        assert_eq!(cache.get(&c).await, Lookup::Miss);
        assert!(matches!(cache.get(&d).await, Lookup::Hit(_)));
        assert!(matches!(cache.get(&e).await, Lookup::Hit(_)));
        assert_eq!(cache.stats().await, (700, 2));
        let on_disk: u64 = walk(&f.root)
            .into_iter()
            .filter(|p| !p.starts_with(cache.scratch_dir()))
            .map(|p| std::fs::metadata(p).unwrap().len())
            .sum();
        assert_eq!(on_disk, 700, "files on disk match the index");
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[tokio::test]
    async fn the_newest_entry_is_never_evicted() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 100);
        cache.settled().await;
        let a = key("/big");
        add(&cache, &a, 500).await;
        assert!(matches!(cache.get(&a).await, Lookup::Hit(_)));
    }

    #[tokio::test]
    async fn negative_entries_expire_after_a_day() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let k = key("/broken.heic");
        cache.put_failure(&k, "couldn't decode").await;
        // (The ages below predate this cache's start, which would count as
        // an earlier run's failure.)
        cache.inner.pretend_started_at(0);
        assert_eq!(
            cache.get(&k).await,
            Lookup::Failed("couldn't decode".into())
        );
        // A different version of the file isn't affected.
        assert_eq!(
            cache.get(&k.with_stat(101, Some(5_000))).await,
            Lookup::Miss
        );

        // Age it just under and just over the limit.
        let d = k.digest();
        let set_age = |ms: i64| {
            let d = d.clone();
            let db = f.db.clone();
            async move {
                db.call(move |c| {
                    c.execute(
                        "UPDATE preview_cache SET created_ms = ?2 WHERE key = ?1",
                        params![d, now_ms() - ms],
                    )
                })
                .await
                .unwrap();
            }
        };
        set_age(NEGATIVE_TTL_MS - 60_000).await;
        assert!(matches!(cache.get(&k).await, Lookup::Failed(_)));
        set_age(NEGATIVE_TTL_MS + 60_000).await;
        assert_eq!(cache.get(&k).await, Lookup::Miss);
        assert_eq!(cache.stats().await, (0, 0), "the expired row is gone");

        // A success replaces a remembered failure.
        cache.put_failure(&k, "again").await;
        add(&cache, &k, 10).await;
        assert!(matches!(cache.get(&k).await, Lookup::Hit(_)));
    }

    #[tokio::test]
    async fn expired_failures_are_swept_on_eviction() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let old = key("/old.heic");
        cache.put_failure(&old, "bad").await;
        let d = old.digest();
        f.db.call(move |c| {
            c.execute(
                "UPDATE preview_cache SET created_ms = 0 WHERE key = ?1",
                [d],
            )
        })
        .await
        .unwrap();
        cache.inner.allow_expiry_sweep();
        add(&cache, &key("/new.jpg"), 10).await;
        assert_eq!(cache.stats().await.1, 1);
    }

    fn stray_path(cache: &Cache, name: &str) -> PathBuf {
        let digest = key(name).digest();
        cache.inner.file_path(&digest, "image/webp")
    }

    async fn wait_until<F: Fn() -> bool>(what: &str, f: F) {
        for _ in 0..300 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Every stored file has a row of the right size and the other way round,
    /// and the running total is the sum.
    async fn assert_consistent(cache: &Cache, root: &Path) {
        assert_eq!(cache.reconcile().await, (0, 0), "no strays either way");
        let on_disk: u64 = walk(root)
            .into_iter()
            .filter(|p| !p.starts_with(cache.scratch_dir()))
            .map(|p| std::fs::metadata(p).unwrap().len())
            .sum();
        let (indexed, _) = cache.stats().await;
        assert_eq!(on_disk, indexed, "files on disk match the index");
        assert_eq!(cache.used_bytes().await, indexed, "the running total");
    }

    #[tokio::test]
    async fn a_failure_never_replaces_a_stored_file() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let k = key("/a.jpg");
        let put = add(&cache, &k, 50).await;
        cache.put_failure(&k, "a later, unrelated failure").await;
        match cache.get(&k).await {
            Lookup::Hit(h) => assert_eq!(h, put),
            other => panic!("expected the file, got {other:?}"),
        }
        assert_eq!(cache.stats().await, (50, 1));
        assert_consistent(&cache, &f.root).await;

        // A newer failure does replace an older one.
        let other = key("/b.jpg");
        cache.put_failure(&other, "first").await;
        cache.put_failure(&other, "second").await;
        assert_eq!(cache.get(&other).await, Lookup::Failed("second".into()));
    }

    #[tokio::test]
    async fn a_different_extension_for_the_same_key_leaves_no_orphan() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let k = key("/clip.mp4");
        let first = add(&cache, &k, 100).await;
        assert!(first.path.to_string_lossy().ends_with(".webp"));
        let tmp = cache.scratch_dir().join("second");
        std::fs::write(&tmp, vec![1u8; 40]).unwrap();
        let second = cache.put(&k, &tmp, "image/jpeg").await.unwrap();
        assert!(second.path.to_string_lossy().ends_with(".jpg"));
        assert!(!first.path.exists(), "the old file is removed");
        match cache.get(&k).await {
            Lookup::Hit(h) => assert_eq!((h.mime.as_str(), h.bytes), ("image/jpeg", 40)),
            other => panic!("{other:?}"),
        }
        assert_eq!(cache.stats().await, (40, 1));
        assert_consistent(&cache, &f.root).await;
    }

    #[tokio::test]
    async fn a_hit_can_still_be_read_after_its_file_is_evicted() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 500);
        cache.settled().await;
        let a = key("/a");
        add(&cache, &a, 300).await;
        let Lookup::Hit(hit) = cache.get(&a).await else {
            panic!("a hit")
        };
        // Pushing the cache over its limit evicts `a`.
        add(&cache, &key("/b"), 300).await;
        assert!(!hit.path.exists(), "evicted");
        assert_eq!(cache.get(&a).await, Lookup::Miss);
        assert_eq!(hit.read().await.unwrap(), vec![7u8; 300]);
    }

    #[tokio::test]
    async fn reconcile_removes_strays_in_both_directions() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let kept = key("/kept");
        let kept_put = add(&cache, &kept, 10).await;
        let gone = key("/gone");
        let gone_put = add(&cache, &gone, 10).await;
        std::fs::remove_file(&gone_put.path).unwrap(); // a row with no file
        let stray = stray_path(&cache, "/stray"); // a file with no row
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(&stray, b"stray").unwrap();
        let junk = stray.with_file_name("not-a-cache-file.txt");
        std::fs::write(&junk, b"mine").unwrap();
        // A file under the wrong extension for its row is a stray too.
        let wrong = kept_put.path.with_extension("jpg");
        std::fs::write(&wrong, b"wrong").unwrap();

        assert_eq!(cache.reconcile().await, (2, 1));
        assert!(!stray.exists() && !wrong.exists());
        assert!(junk.exists(), "files that aren't ours are left alone");
        assert!(kept_put.path.exists());
        assert_eq!(cache.get(&gone).await, Lookup::Miss);
        assert_eq!(cache.stats().await, (10, 1));
        assert_eq!(cache.used_bytes().await, 10);
        assert_eq!(cache.reconcile().await, (0, 0));
    }

    #[tokio::test]
    async fn the_startup_sweep_runs_in_the_background() {
        let f = fixture();
        {
            let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
            cache.settled().await;
            add(&cache, &key("/kept"), 10).await;
            cache
                .put_failure(&key("/bad.heic"), "couldn't decode")
                .await;
            let stray = stray_path(&cache, "/stray");
            std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
            std::fs::write(&stray, b"left over after a crash").unwrap();
        }
        // The failure is from an earlier run once a new cache starts.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let stray = stray_path(&cache, "/stray");
        assert_eq!(cache.get(&key("/bad.heic")).await, Lookup::Miss, "retried");
        wait_until("the sweep to delete the stray file", || !stray.exists()).await;
        for _ in 0..300 {
            if cache.stats().await.1 == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(cache.stats().await.1, 1, "the failure row is deleted");
        assert!(matches!(cache.get(&key("/kept")).await, Lookup::Hit(_)));
        assert_eq!(cache.used_bytes().await, 10);
    }

    #[tokio::test]
    async fn failures_from_an_earlier_run_are_ignored_even_before_the_sweep() {
        let f = fixture();
        let k = key("/bad.heic");
        {
            let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
            cache.settled().await;
            cache.put_failure(&k, "couldn't decode").await;
            assert!(matches!(cache.get(&k).await, Lookup::Failed(_)));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        assert_eq!(cache.get(&k).await, Lookup::Miss);
    }

    #[tokio::test]
    async fn the_running_total_follows_puts_replacements_and_evictions() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1000);
        cache.settled().await;
        add(&cache, &key("/a"), 300).await;
        add(&cache, &key("/b"), 300).await;
        assert_eq!(cache.used_bytes().await, 600);
        // Replacing an entry swaps its size.
        add(&cache, &key("/a"), 100).await;
        assert_eq!(cache.used_bytes().await, 400);
        add(&cache, &key("/c"), 300).await;
        add(&cache, &key("/d"), 400).await; // 1100 > 1000: evict to 900
        assert!(cache.used_bytes().await <= 900);
        assert_consistent(&cache, &f.root).await;
        // A new cache over the same database starts from the stored total.
        let again = Cache::new(f.root.clone(), f.db.clone(), 1000);
        again.settled().await;
        assert_eq!(again.used_bytes().await, cache.used_bytes().await);
    }

    #[tokio::test]
    async fn eviction_works_through_many_entries_a_page_at_a_time() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 100_000);
        cache.settled().await;
        for i in 0..600 {
            add(&cache, &key(&format!("/small-{i}")), 100).await;
        }
        assert_eq!(cache.stats().await.0, 60_000);
        // One big entry forces more than a page (200 rows) out.
        add(&cache, &key("/big"), 80_000).await;
        let (bytes, _) = cache.stats().await;
        assert!(bytes <= 90_000, "{bytes}");
        assert!(matches!(cache.get(&key("/big")).await, Lookup::Hit(_)));
        assert_consistent(&cache, &f.root).await;
    }

    #[tokio::test]
    async fn expired_failures_are_swept_at_most_hourly() {
        let f = fixture();
        let cache = Cache::new(f.root.clone(), f.db.clone(), 1 << 20);
        cache.settled().await;
        let age = |k: &CacheKey| {
            let (d, db) = (k.digest(), f.db.clone());
            async move {
                db.call(move |c| {
                    c.execute(
                        "UPDATE preview_cache SET created_ms = 0 WHERE key = ?1",
                        [d],
                    )
                })
                .await
                .unwrap();
            }
        };
        let (old1, old2) = (key("/old1"), key("/old2"));
        cache.put_failure(&old1, "bad").await; // starts the hour
        age(&old1).await;
        cache.put_failure(&old2, "bad").await;
        age(&old2).await;
        add(&cache, &key("/new.jpg"), 10).await;
        assert_eq!(cache.stats().await.1, 3, "not swept again within the hour");
        cache.inner.allow_expiry_sweep();
        add(&cache, &key("/newer.jpg"), 10).await;
        assert_eq!(cache.stats().await.1, 2, "swept once the hour is up");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_abandoned_put_is_never_half_done() {
        for yields in 0..40 {
            let f = fixture();
            let cache = Arc::new(Cache::new(f.root.clone(), f.db.clone(), 1 << 20));
            cache.settled().await;
            let k = key(&format!("/abort-{yields}"));
            let tmp = cache.scratch_dir().join("abandoned");
            std::fs::write(&tmp, vec![3u8; 64]).unwrap();
            let task = tokio::spawn({
                let (cache, k, tmp) = (cache.clone(), k.clone(), tmp.clone());
                async move { cache.put(&k, &tmp, "image/webp").await }
            });
            for _ in 0..yields {
                tokio::task::yield_now().await;
            }
            task.abort();
            let _ = task.await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            // Whether the put got going or not, a file and its row agree.
            let hit = matches!(cache.get(&k).await, Lookup::Hit(_));
            assert_eq!(
                stray_path(&cache, &format!("/abort-{yields}")).exists(),
                hit,
                "file and row agree (yields = {yields})"
            );
            assert_consistent(&cache, &f.root).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_puts_gets_and_eviction_stay_consistent() {
        let f = fixture();
        let cache = Arc::new(Cache::new(f.root.clone(), f.db.clone(), 1000));
        cache.settled().await;
        let mut tasks = Vec::new();
        for worker in 0..8 {
            let cache = cache.clone();
            tasks.push(tokio::spawn(async move {
                for round in 0..25 {
                    // Few keys, so puts of the same key race with evictions
                    // started by the others.
                    let k = key(&format!("/shared-{}", (worker + round) % 5));
                    let tmp = cache.scratch_dir().join(format!(
                        "w{worker}-{round}-{}",
                        crate::util::random_token(4)
                    ));
                    std::fs::write(&tmp, vec![9u8; 200 + round]).unwrap();
                    let put = cache.put(&k, &tmp, "image/webp").await.unwrap();
                    // What was just put reads back, even if it's evicted at once.
                    assert_eq!(put.read().await.unwrap().len() as u64, put.bytes);
                    if let Lookup::Hit(h) = cache.get(&k).await {
                        assert!(!h.read().await.unwrap().is_empty());
                    }
                }
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert_consistent(&cache, &f.root).await;
        assert!(cache.used_bytes().await <= 1000 + 225);
    }
}
