//! Previews: hub capabilities, per-file preview info and the media details
//! quick look needs. The byte endpoints (thumbnails, converted images,
//! Office PDFs, transcoded streams) are listed in [`crate::routes`].

use crate::fs::FileEntry;
use serde::{Deserialize, Serialize};

/// How quick look shows a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PreviewKind {
    /// The browser shows the raw bytes: JPEG, PNG, GIF, WebP, AVIF, BMP,
    /// ICO, and SVG (in an `<img>`, which never runs its scripts).
    Image,
    /// The hub converts it to WebP first: HEIC/HEIF, camera RAW, TIFF, PSD.
    ConvertedImage,
    Video,
    Audio,
    /// pdf.js in the page.
    Pdf,
    /// Word, Excel, PowerPoint and OpenDocument: converted to PDF by
    /// LibreOffice on the hub, then shown with pdf.js.
    Office,
    /// Rendered (and sanitized) Markdown, with the source one click away.
    Markdown,
    /// Plain text and source code (CodeMirror).
    Text,
    /// Metadata and a download button.
    None,
    /// A kind from a newer hub. Treat like `None`; never sent.
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

/// `GET /api/v1/nodes/{node}/preview/info?path=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PreviewInfo {
    pub node: String,
    pub entry: FileEntry,
    pub kind: PreviewKind,
    /// Set when this hub can't show the preview, in words for the UI: a
    /// missing tool ("Office previews need LibreOffice, which this hub
    /// doesn't have"), a file over a size limit, and so on. The UI then shows
    /// the metadata panel with this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub unavailable: Option<String>,
    /// The hub can make a thumbnail of this file.
    #[serde(default)]
    pub thumbnail: bool,
    /// Video and audio only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub media: Option<MediaInfo>,
}

/// What ffprobe found in a video or audio file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MediaInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub duration_ms: Option<u64>,
    /// ffprobe's container name, e.g. `matroska,webm` or `mov,mp4,m4a,3gp,3g2,mj2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub container: Option<String>,
    /// ffprobe codec names, e.g. `h264`, `hevc`, `vp9`, `aac`, `opus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub audio_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub height: Option<u32>,
    /// Browsers can very likely play the raw file, so the UI streams it
    /// from the raw endpoint (Range requests, native seeking). The UI still
    /// falls back to the transcode stream if the player reports an error.
    pub direct_play: bool,
    /// The hub can transcode it (ffmpeg is available).
    pub transcode: bool,
}

/// Hardware video encoding the hub detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum HwAccel {
    /// Software encoding (libx264).
    None,
    /// VAAPI through `/dev/dri` (Intel Quick Sync hardware, AMD).
    Vaapi,
    /// Intel Quick Sync through oneVPL.
    Qsv,
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

/// A preview feature that depends on an external tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PreviewFeature {
    /// Thumbnails of JPEG, PNG, GIF, WebP and AVIF (libvips).
    ImageThumbnails,
    /// HEIC/HEIF display and thumbnails (libvips with libheif).
    Heic,
    /// Camera RAW display and thumbnails (ImageMagick with libraw).
    Raw,
    /// TIFF display and thumbnails (libvips).
    Tiff,
    /// PSD display and thumbnails (ImageMagick).
    Psd,
    /// Video poster thumbnails and audio cover art (ffmpeg).
    VideoThumbnails,
    /// Playing formats the browser can't (ffmpeg).
    VideoTranscode,
    /// First-page PDF thumbnails (pdfium).
    PdfThumbnails,
    /// Word, Excel, PowerPoint and OpenDocument (LibreOffice).
    Office,
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

/// One external program or library the hub looked for at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ToolStatus {
    /// `ffmpeg`, `ffprobe`, `vips`, `magick`, `pdfium` or `libreoffice`.
    pub name: String,
    pub available: bool,
    /// Version string, when the tool reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
    /// Where it was found, or why it isn't usable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub detail: Option<String>,
}

/// A feature turned off, with the reason in words for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DisabledFeature {
    pub feature: PreviewFeature,
    pub reason: String,
}

/// `GET /api/v1/previews/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PreviewCapabilities {
    pub tools: Vec<ToolStatus>,
    /// Features that work on this hub.
    pub enabled: Vec<PreviewFeature>,
    /// Features turned off because a tool is missing.
    pub disabled: Vec<DisabledFeature>,
    pub hw_accel: HwAccel,
    /// Lower-case extensions without the dot that the hub can thumbnail
    /// right now. The UI asks for thumbnails of these only.
    pub thumbnail_extensions: Vec<String>,
    /// Longest edge of a thumbnail, in pixels.
    pub thumbnail_px: u32,
    /// Bytes the text viewer loads per chunk (Range requests on the raw
    /// endpoint).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub text_chunk_bytes: u64,
    /// Text files larger than this open read-only; up to this size the text
    /// viewer offers quick edits (`PUT /api/v1/nodes/{node}/text`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub text_edit_max_bytes: u64,
}
