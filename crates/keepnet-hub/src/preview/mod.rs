//! Previews: thumbnails, converted images, Office PDFs and video transcodes.
//!
//! The hub never stores files, only previews of them: thumbnails, images
//! converted to WebP and Office documents converted to PDF live in an on-disk
//! cache under the data directory ([`cache`]), keyed by node, path, size and
//! mtime, with LRU eviction under `preview_cache_mb`. Progressive video
//! transcodes stream straight to the browser and are never cached; HLS
//! transcodes ([`hls`]) are cut into segments that are.
//!
//! Every external tool is optional. [`tools::detect`] looks for each one once
//! (in the background at startup, or on first use) and the previews that
//! need a missing tool are turned off; `GET /api/v1/previews/capabilities`
//! reports what was found. Tools run as supervised subprocesses
//! ([`process`]) with timeouts and resource limits.
//!
//! | Module | Tool | Used for |
//! | --- | --- | --- |
//! | [`image`] | `vips`, `magick` | image thumbnails; HEIC/HEIF, RAW, TIFF, PSD to WebP |
//! | [`video`] | `ffmpeg`, `ffprobe` | media details, posters, cover art, transcodes |
//! | [`hls`] | `ffmpeg` | on-demand HLS (fMP4) of transcoded video and audio |
//! | [`pdf`] | pdfium (in a `preview-worker` subprocess) | first-page PDF thumbnails |
//! | [`office`] | LibreOffice `soffice` | Office and OpenDocument to PDF |

pub mod cache;
pub mod config;
pub mod hls;
pub mod image;
pub mod kind;
pub mod office;
pub mod pdf;
pub mod process;
pub mod source;
pub mod thumbs;
pub mod tools;
pub mod video;

pub use config::PreviewConfig;

use crate::db::Db;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{OnceCell, Semaphore};

/// Longest edge of a thumbnail, in pixels. Grid tiles are about 132 CSS
/// pixels wide, so this covers 2x screens with room to spare.
pub const THUMB_PX: u32 = 320;
/// Longest edge of an image converted for display (HEIC, RAW, TIFF, PSD).
pub const CONVERTED_MAX_PX: u32 = 4096;
/// Bytes per chunk the text viewer loads.
pub const TEXT_CHUNK_BYTES: u64 = 512 * 1024;
/// Text files larger than this open read-only.
pub const TEXT_EDIT_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// The message of an error that is about the file itself: the tool ran and
/// gave up on it. Only errors with this message (and "too large" ones, see
/// [`source::is_too_large`]) are remembered in the cache; see
/// [`thumbs::cacheable`].
pub const FILE_FAILED_MESSAGE: &str = "couldn't make a preview of this file";
/// The message of an error that may not be about the file (the tool was killed
/// or couldn't start): never remembered, so the next request tries again.
pub const INTERRUPTED_MESSAGE: &str = "making the preview was interrupted, please try again";
/// Source files fetched from agents at once for thumbnails and conversions.
pub const DOWNLOAD_SLOTS: usize = 4;

/// Preview state shared by the handlers: one per hub, in `AppState`.
pub struct Previews {
    pub config: PreviewConfig,
    pub cache: cache::Cache,
    pub source: Arc<source::SourceServer>,
    /// Bounds concurrent thumbnail generations (the tool runs, which are CPU
    /// work; fetching sources is bounded by `download_slots`).
    pub thumb_slots: Arc<Semaphore>,
    /// Bounds concurrent downloads of source files from agents.
    pub download_slots: Arc<Semaphore>,
    /// Bounds concurrent full-size image conversions.
    pub convert_slots: Arc<Semaphore>,
    /// Bounds concurrent video/audio transcodes.
    pub transcode_slots: Arc<Semaphore>,
    /// On-demand HLS streams of transcoded video and audio.
    pub hls: Arc<hls::HlsSessions>,
    /// Bounds concurrent LibreOffice conversions (one at a time).
    pub office_slots: Arc<Semaphore>,
    /// Thumbnail and image-conversion jobs in flight (shared by requests).
    pub flights: thumbs::Flights,
    tools: OnceCell<Arc<tools::Tools>>,
}

impl Previews {
    /// `data_dir` is the hub's data directory; the cache lives in
    /// `<data_dir>/previews`.
    pub fn new(config: PreviewConfig, data_dir: &Path, db: Db, cache_limit_bytes: u64) -> Previews {
        let cache = cache::Cache::new(data_dir.join("previews"), db, cache_limit_bytes);
        let workers = config.thumbnail_workers();
        Previews {
            thumb_slots: Arc::new(Semaphore::new(workers)),
            download_slots: Arc::new(Semaphore::new(DOWNLOAD_SLOTS)),
            convert_slots: Arc::new(Semaphore::new(workers.clamp(1, 2))),
            transcode_slots: Arc::new(Semaphore::new(config.max_transcodes.max(1))),
            hls: Arc::new(hls::HlsSessions::new()),
            office_slots: Arc::new(Semaphore::new(1)),
            flights: thumbs::Flights::default(),
            config,
            cache,
            source: source::SourceServer::new(),
            tools: OnceCell::new(),
        }
    }

    /// The detected tools. Detection runs once, on the first call.
    pub async fn tools(&self) -> Arc<tools::Tools> {
        self.tools
            .get_or_init(|| async { Arc::new(tools::detect(&self.config).await) })
            .await
            .clone()
    }
}
