//! Finding the preview tools and turning their presence into capabilities.
//!
//! Each tool module detects its own tools (`image::detect`,
//! `video::detect`, `pdf::detect`, `office::detect`); this module runs them
//! together and assembles [`PreviewCapabilities`] for the API.

use super::kind::{self, ThumbSource};
use super::{PreviewConfig, TEXT_CHUNK_BYTES, TEXT_EDIT_MAX_BYTES, THUMB_PX};
use keepnet_proto::api::{
    DisabledFeature, HwAccel, PreviewCapabilities, PreviewFeature, ToolStatus,
};
use std::path::PathBuf;

/// A tool that was found and works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// Program name or path to run (for pdfium: the library path).
    pub program: PathBuf,
    pub version: Option<String>,
}

/// libvips and ImageMagick, and which formats they can read here.
#[derive(Debug, Clone, Default)]
pub struct ImageTools {
    pub vips: Option<Tool>,
    /// vips can load HEIC/HEIF (its heif module is installed).
    pub vips_heif: bool,
    pub magick: Option<Tool>,
    /// ImageMagick can read camera RAW (libraw delegate).
    pub magick_raw: bool,
    /// ImageMagick can read PSD.
    pub magick_psd: bool,
    /// ImageMagick can read BMP (libvips can't, so BMP thumbnails need it).
    pub magick_bmp: bool,
}

/// ffmpeg, ffprobe and the hardware encoder found for them.
#[derive(Debug, Clone)]
pub struct VideoTools {
    pub ffmpeg: Option<Tool>,
    pub ffprobe: Option<Tool>,
    pub hw_accel: HwAccel,
    /// The VAAPI render node used when `hw_accel` is `Vaapi` or `Qsv`.
    pub hw_device: Option<PathBuf>,
    /// ffmpeg has the libwebp encoder (posters as WebP; else JPEG).
    pub webp_encoder: bool,
}

impl Default for VideoTools {
    fn default() -> Self {
        Self {
            ffmpeg: None,
            ffprobe: None,
            hw_accel: HwAccel::None,
            hw_device: None,
            webp_encoder: false,
        }
    }
}

/// Everything detection found.
#[derive(Debug, Clone)]
pub struct Tools {
    pub image: ImageTools,
    pub video: VideoTools,
    /// pdfium; `program` is the library path.
    pub pdfium: Option<Tool>,
    pub soffice: Option<Tool>,
    /// What the API reports.
    pub capabilities: PreviewCapabilities,
}

/// Detects every tool (concurrently) and assembles the capabilities.
pub async fn detect(cfg: &PreviewConfig) -> Tools {
    let (image, video, pdf, office) = tokio::join!(
        super::image::detect(cfg),
        super::video::detect(cfg),
        super::pdf::detect(cfg),
        super::office::detect(cfg),
    );
    let (image, image_status) = image;
    let (video, video_status) = video;
    let (pdfium, pdf_status) = pdf;
    let (soffice, office_status) = office;
    let mut statuses = image_status;
    statuses.extend(video_status);
    statuses.push(pdf_status);
    statuses.push(office_status);
    let mut tools = Tools {
        image,
        video,
        pdfium,
        soffice,
        capabilities: PreviewCapabilities {
            tools: Vec::new(),
            enabled: Vec::new(),
            disabled: Vec::new(),
            hw_accel: HwAccel::None,
            thumbnail_extensions: Vec::new(),
            thumbnail_px: THUMB_PX,
            text_chunk_bytes: TEXT_CHUNK_BYTES,
            text_edit_max_bytes: TEXT_EDIT_MAX_BYTES,
        },
    };
    tools.capabilities = capabilities(&tools, statuses);
    for t in &tools.capabilities.tools {
        if t.available {
            tracing::info!(
                "preview tool {}: {} ({})",
                t.name,
                t.version.as_deref().unwrap_or("found"),
                t.detail.as_deref().unwrap_or("")
            );
        } else {
            tracing::info!(
                "preview tool {}: not available ({})",
                t.name,
                t.detail.as_deref().unwrap_or("")
            );
        }
    }
    tracing::info!(
        "previews: {} enabled, {} disabled, hardware video encoding: {:?}",
        tools.capabilities.enabled.len(),
        tools.capabilities.disabled.len(),
        tools.capabilities.hw_accel
    );
    tools
}

/// The order tools are reported in.
const TOOL_ORDER: [&str; 6] = [
    "ffmpeg",
    "ffprobe",
    "vips",
    "magick",
    "pdfium",
    "libreoffice",
];

/// Builds the capabilities from what was found. `statuses` are the
/// per-tool results from the detect functions (any order; a tool nobody
/// reported on is listed as missing).
pub fn capabilities(tools: &Tools, mut statuses: Vec<ToolStatus>) -> PreviewCapabilities {
    let mut ordered = Vec::new();
    for name in TOOL_ORDER {
        match statuses.iter().position(|s| s.name == name) {
            Some(i) => ordered.push(statuses.remove(i)),
            None => ordered.push(missing(name, "not checked")),
        }
    }
    ordered.extend(statuses);

    let img = &tools.image;
    let vips = img.vips.is_some();
    let magick = img.magick.is_some();
    let ffmpeg = tools.video.ffmpeg.is_some();
    let checks: [(PreviewFeature, bool, &str); 9] = [
        (
            PreviewFeature::ImageThumbnails,
            vips,
            "Image thumbnails need libvips (the vips command), which this hub doesn't have",
        ),
        (
            PreviewFeature::Heic,
            vips && img.vips_heif,
            if vips {
                "HEIC previews need libvips with libheif, which this hub doesn't have"
            } else {
                "HEIC previews need libvips with libheif, and this hub doesn't have libvips"
            },
        ),
        (
            PreviewFeature::Raw,
            magick && img.magick_raw,
            if magick {
                "Camera RAW previews need ImageMagick with libraw, which this hub's ImageMagick lacks"
            } else {
                "Camera RAW previews need ImageMagick 7 with libraw, which this hub doesn't have"
            },
        ),
        (
            PreviewFeature::Tiff,
            vips,
            "TIFF previews need libvips (the vips command), which this hub doesn't have",
        ),
        (
            PreviewFeature::Psd,
            magick && img.magick_psd,
            if magick {
                "PSD previews need ImageMagick with PSD support, which this hub's ImageMagick lacks"
            } else {
                "PSD previews need ImageMagick 7, which this hub doesn't have"
            },
        ),
        (
            PreviewFeature::VideoThumbnails,
            ffmpeg,
            "Video thumbnails and audio cover art need ffmpeg, which this hub doesn't have",
        ),
        (
            PreviewFeature::VideoTranscode,
            ffmpeg,
            "Playing formats the browser can't needs ffmpeg, which this hub doesn't have",
        ),
        (
            PreviewFeature::PdfThumbnails,
            tools.pdfium.is_some(),
            "PDF thumbnails need the pdfium library, which this hub doesn't have",
        ),
        (
            PreviewFeature::Office,
            tools.soffice.is_some(),
            "Office previews need LibreOffice, which this hub doesn't have",
        ),
    ];
    let mut enabled = Vec::new();
    let mut disabled = Vec::new();
    for (feature, ok, reason) in checks {
        if ok {
            enabled.push(feature);
        } else {
            disabled.push(DisabledFeature {
                feature,
                reason: reason.to_string(),
            });
        }
    }

    let mut extensions: Vec<String> = [
        ThumbSource::Image,
        ThumbSource::Heic,
        ThumbSource::Raw,
        ThumbSource::Tiff,
        ThumbSource::Psd,
        ThumbSource::Bmp,
        ThumbSource::Video,
        ThumbSource::Audio,
        ThumbSource::Pdf,
    ]
    .into_iter()
    .filter(|src| match source_feature(*src) {
        Some(feature) => enabled.contains(&feature),
        None => bmp_thumbnails(img),
    })
    .flat_map(kind::source_extensions)
    .map(str::to_string)
    .collect();
    extensions.sort();
    extensions.dedup();

    PreviewCapabilities {
        tools: ordered,
        enabled,
        disabled,
        hw_accel: tools.video.hw_accel,
        thumbnail_extensions: extensions,
        thumbnail_px: THUMB_PX,
        text_chunk_bytes: TEXT_CHUNK_BYTES,
        text_edit_max_bytes: TEXT_EDIT_MAX_BYTES,
    }
}

/// The feature a thumbnail source depends on. BMP has none: it is only a
/// thumbnail (the browser shows the file itself), so it has no entry in the
/// feature list; see [`Tools::source_enabled`].
pub fn source_feature(src: ThumbSource) -> Option<PreviewFeature> {
    Some(match src {
        ThumbSource::Image => PreviewFeature::ImageThumbnails,
        ThumbSource::Heic => PreviewFeature::Heic,
        ThumbSource::Raw => PreviewFeature::Raw,
        ThumbSource::Tiff => PreviewFeature::Tiff,
        ThumbSource::Psd => PreviewFeature::Psd,
        ThumbSource::Bmp => return None,
        ThumbSource::Video | ThumbSource::Audio => PreviewFeature::VideoThumbnails,
        ThumbSource::Pdf => PreviewFeature::PdfThumbnails,
    })
}

/// BMP thumbnails come from ImageMagick (libvips has no BMP loader).
fn bmp_thumbnails(img: &ImageTools) -> bool {
    img.magick.is_some() && img.magick_bmp
}

impl Tools {
    /// Whether a feature works on this hub.
    pub fn enabled(&self, feature: PreviewFeature) -> bool {
        self.capabilities.enabled.contains(&feature)
    }

    /// Whether thumbnails (or conversions) from this source work here.
    pub fn source_enabled(&self, src: ThumbSource) -> bool {
        match source_feature(src) {
            Some(feature) => self.enabled(feature),
            None => bmp_thumbnails(&self.image),
        }
    }

    /// Why this source doesn't work here, in words for the UI (`None` when
    /// it does).
    pub fn source_disabled_reason(&self, src: ThumbSource) -> Option<String> {
        match source_feature(src) {
            Some(feature) => self.disabled_reason(feature).map(str::to_string),
            None if bmp_thumbnails(&self.image) => None,
            None => {
                Some("BMP thumbnails need ImageMagick 7, which this hub doesn't have".to_string())
            }
        }
    }

    /// Why a feature is off, in words for the UI (`None` when it's on).
    pub fn disabled_reason(&self, feature: PreviewFeature) -> Option<&str> {
        self.capabilities
            .disabled
            .iter()
            .find(|d| d.feature == feature)
            .map(|d| d.reason.as_str())
    }

    /// Tools with nothing found, for tests and for hubs that skip detection.
    pub fn none() -> Tools {
        let mut t = Tools {
            image: ImageTools::default(),
            video: VideoTools::default(),
            pdfium: None,
            soffice: None,
            capabilities: PreviewCapabilities {
                tools: Vec::new(),
                enabled: Vec::new(),
                disabled: Vec::new(),
                hw_accel: HwAccel::None,
                thumbnail_extensions: Vec::new(),
                thumbnail_px: THUMB_PX,
                text_chunk_bytes: TEXT_CHUNK_BYTES,
                text_edit_max_bytes: TEXT_EDIT_MAX_BYTES,
            },
        };
        t.capabilities = capabilities(&t, Vec::new());
        t
    }
}

/// A [`ToolStatus`] for a tool that was found.
pub fn found(name: &str, tool: &Tool) -> ToolStatus {
    ToolStatus {
        name: name.to_string(),
        available: true,
        version: tool.version.clone(),
        detail: Some(tool.program.display().to_string()),
    }
}

/// A [`ToolStatus`] for a tool that is missing or unusable.
pub fn missing(name: &str, why: impl Into<String>) -> ToolStatus {
    ToolStatus {
        name: name.to_string(),
        available: false,
        version: None,
        detail: Some(why.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Tool {
        Tool {
            program: name.into(),
            version: Some("1.0".into()),
        }
    }

    fn assembled(tools: &Tools, statuses: Vec<ToolStatus>) -> PreviewCapabilities {
        capabilities(tools, statuses)
    }

    #[test]
    fn nothing_found_disables_everything_with_reasons() {
        let caps = assembled(&Tools::none(), Vec::new());
        assert!(caps.enabled.is_empty());
        assert_eq!(caps.disabled.len(), 9);
        assert!(caps.disabled.iter().all(|d| !d.reason.is_empty()));
        assert!(caps.thumbnail_extensions.is_empty());
        let names: Vec<_> = caps.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "ffmpeg",
                "ffprobe",
                "vips",
                "magick",
                "pdfium",
                "libreoffice"
            ]
        );
        assert!(caps.tools.iter().all(|t| !t.available));
        assert_eq!(caps.thumbnail_px, THUMB_PX);
        assert_eq!(caps.text_chunk_bytes, TEXT_CHUNK_BYTES);
        assert_eq!(caps.text_edit_max_bytes, TEXT_EDIT_MAX_BYTES);
    }

    #[test]
    fn features_follow_tools_and_extensions_follow_features() {
        let mut t = Tools::none();
        t.image.vips = Some(tool("vips"));
        t.image.vips_heif = false;
        t.image.magick = Some(tool("magick"));
        t.image.magick_raw = true;
        t.image.magick_psd = false;
        t.video.ffmpeg = Some(tool("ffmpeg"));
        t.video.hw_accel = HwAccel::Vaapi;
        let caps = assembled(
            &t,
            vec![
                found("vips", &tool("vips")),
                found("ffmpeg", &tool("ffmpeg")),
                found("magick", &tool("magick")),
            ],
        );
        for f in [
            PreviewFeature::ImageThumbnails,
            PreviewFeature::Tiff,
            PreviewFeature::Raw,
            PreviewFeature::VideoThumbnails,
            PreviewFeature::VideoTranscode,
        ] {
            assert!(caps.enabled.contains(&f), "{f:?}");
        }
        let off: Vec<_> = caps.disabled.iter().map(|d| d.feature).collect();
        assert_eq!(
            off,
            [
                PreviewFeature::Heic,
                PreviewFeature::Psd,
                PreviewFeature::PdfThumbnails,
                PreviewFeature::Office
            ]
        );
        let heic = caps
            .disabled
            .iter()
            .find(|d| d.feature == PreviewFeature::Heic)
            .unwrap();
        assert!(heic.reason.contains("libheif"), "{}", heic.reason);
        assert_eq!(caps.hw_accel, HwAccel::Vaapi);
        let ext = |e: &str| caps.thumbnail_extensions.iter().any(|x| x == e);
        assert!(ext("jpg") && ext("png") && ext("webp") && ext("avif"));
        assert!(ext("tif") && ext("cr2") && ext("dng") && ext("mp4") && ext("mp3"));
        assert!(!ext("heic") && !ext("psd") && !ext("pdf") && !ext("docx"));
        assert!(!ext("svg") && !ext("txt"));
        // No BMP reader was found: no BMP thumbnails, even with ImageMagick.
        assert!(!ext("bmp"));
        let mut sorted = caps.thumbnail_extensions.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, caps.thumbnail_extensions);
        // Tool statuses come back in the documented order, found ones intact.
        let names: Vec<_> = caps
            .tools
            .iter()
            .map(|t| (t.name.as_str(), t.available))
            .collect();
        assert_eq!(
            names,
            [
                ("ffmpeg", true),
                ("ffprobe", false),
                ("vips", true),
                ("magick", true),
                ("pdfium", false),
                ("libreoffice", false)
            ]
        );
        t.capabilities = caps;
        assert!(t.enabled(PreviewFeature::Tiff));
        assert!(t.disabled_reason(PreviewFeature::Tiff).is_none());
        assert!(
            t.disabled_reason(PreviewFeature::Office)
                .unwrap()
                .contains("LibreOffice")
        );
    }

    #[test]
    fn source_features() {
        assert_eq!(
            source_feature(ThumbSource::Audio),
            Some(PreviewFeature::VideoThumbnails)
        );
        assert_eq!(source_feature(ThumbSource::Psd), Some(PreviewFeature::Psd));
        assert_eq!(
            source_feature(ThumbSource::Pdf),
            Some(PreviewFeature::PdfThumbnails)
        );
        assert_eq!(source_feature(ThumbSource::Bmp), None);
    }

    #[test]
    fn bmp_thumbnails_need_imagemagick_with_bmp_and_nothing_else() {
        let ext = |caps: &PreviewCapabilities| caps.thumbnail_extensions.iter().any(|x| x == "bmp");
        // Nothing found: no BMP thumbnails, and the reason says why.
        let none = Tools::none();
        assert!(!ext(&none.capabilities));
        assert!(!none.source_enabled(ThumbSource::Bmp));
        assert!(
            none.source_disabled_reason(ThumbSource::Bmp)
                .unwrap()
                .contains("ImageMagick")
        );

        // libvips alone doesn't help: it can't read BMP.
        let mut t = Tools::none();
        t.image.vips = Some(tool("vips"));
        t.capabilities = capabilities(&t, Vec::new());
        assert!(!ext(&t.capabilities));
        assert!(!t.source_enabled(ThumbSource::Bmp));

        // ImageMagick that can't read BMP doesn't either.
        let mut t = Tools::none();
        t.image.magick = Some(tool("magick"));
        t.capabilities = capabilities(&t, Vec::new());
        assert!(!ext(&t.capabilities));

        // ImageMagick with BMP does, with or without libvips.
        let mut t = Tools::none();
        t.image.magick = Some(tool("magick"));
        t.image.magick_bmp = true;
        t.capabilities = capabilities(&t, Vec::new());
        assert!(ext(&t.capabilities));
        assert!(t.source_enabled(ThumbSource::Bmp));
        assert!(t.source_disabled_reason(ThumbSource::Bmp).is_none());
        // It isn't a feature of its own: the feature list is unchanged.
        assert_eq!(
            t.capabilities.enabled.len() + t.capabilities.disabled.len(),
            9
        );
        // ICO and SVG never get thumbnails.
        assert!(
            !t.capabilities
                .thumbnail_extensions
                .iter()
                .any(|x| x == "ico" || x == "svg")
        );
    }
}
