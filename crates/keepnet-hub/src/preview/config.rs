//! The `[previews]` section of the hub config.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Preview tools and limits. Every tool is optional: when one is missing,
/// the previews that need it are turned off and the UI says so.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PreviewConfig {
    /// ffmpeg: video posters, audio cover art and transcoding.
    pub ffmpeg: String,
    /// ffprobe: video and audio details.
    pub ffprobe: String,
    /// libvips' `vips` command: image thumbnails, HEIC/HEIF and TIFF.
    pub vips: String,
    /// ImageMagick 7's `magick` command: camera RAW (through libraw) and PSD.
    pub magick: String,
    /// LibreOffice's `soffice`: Office and OpenDocument files to PDF.
    pub soffice: String,
    /// The pdfium shared library (`libpdfium.so`) for PDF thumbnails. Unset:
    /// look in the usual places (see `preview::pdf`).
    pub pdfium_lib: Option<PathBuf>,
    /// Hardware video encoding: `auto` (detect), `vaapi`, `qsv` or `none`.
    pub hw_accel: String,
    /// VAAPI render node. Unset: the first `/dev/dri/renderD*`.
    pub vaapi_device: Option<PathBuf>,
    /// Transcodes that may run at once.
    pub max_transcodes: usize,
    /// Thumbnails generated at once. 0: half the CPUs, between 1 and 4.
    pub thumbnail_workers: usize,
    /// Largest file the hub downloads to convert or thumbnail (images, PDFs).
    pub max_input_mb: u64,
    /// Largest Office file the hub converts.
    pub office_max_input_mb: u64,
    /// Wall-clock limit for one image or PDF conversion.
    pub timeout_secs: u64,
    /// Wall-clock limit for one Office conversion.
    pub office_timeout_secs: u64,
    /// Address-space limit for converter processes (not ffmpeg or
    /// LibreOffice, which map large regions they never touch).
    pub memory_limit_mb: u64,
    /// The program run as `<worker_exe> preview-worker ...` for in-process
    /// libraries (pdfium). Not configurable; tests point it at the built hub.
    #[serde(skip)]
    pub worker_exe: Option<PathBuf>,
}

impl Default for PreviewConfig {
    fn default() -> Self {
        Self {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            vips: "vips".into(),
            magick: "magick".into(),
            soffice: "soffice".into(),
            pdfium_lib: None,
            hw_accel: "auto".into(),
            vaapi_device: None,
            max_transcodes: 2,
            thumbnail_workers: 0,
            max_input_mb: 512,
            office_max_input_mb: 100,
            timeout_secs: 60,
            office_timeout_secs: 120,
            memory_limit_mb: 2048,
            worker_exe: None,
        }
    }
}

impl PreviewConfig {
    /// Applies `KEEPNET_*` overrides for the preview settings.
    pub fn apply_env(&mut self, get: &dyn Fn(&str) -> Option<String>) -> Result<()> {
        let nonempty = |k: &str| {
            get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        for (key, field) in [
            ("KEEPNET_FFMPEG", &mut self.ffmpeg),
            ("KEEPNET_FFPROBE", &mut self.ffprobe),
            ("KEEPNET_VIPS", &mut self.vips),
            ("KEEPNET_MAGICK", &mut self.magick),
            ("KEEPNET_SOFFICE", &mut self.soffice),
            ("KEEPNET_HW_ACCEL", &mut self.hw_accel),
        ] {
            if let Some(v) = nonempty(key) {
                *field = v;
            }
        }
        if let Some(v) = nonempty("KEEPNET_PDFIUM_LIB") {
            self.pdfium_lib = Some(PathBuf::from(v));
        }
        if let Some(v) = nonempty("KEEPNET_VAAPI_DEVICE") {
            self.vaapi_device = Some(PathBuf::from(v));
        }
        if let Some(v) = nonempty("KEEPNET_MAX_TRANSCODES") {
            self.max_transcodes = v.parse().context("KEEPNET_MAX_TRANSCODES")?;
        }
        self.validate()
    }

    pub fn validate(&self) -> Result<()> {
        if !matches!(self.hw_accel.as_str(), "auto" | "vaapi" | "qsv" | "none") {
            bail!(
                "previews.hw_accel must be auto, vaapi, qsv or none, got {:?}",
                self.hw_accel
            );
        }
        if self.max_transcodes == 0 {
            bail!("previews.max_transcodes must be at least 1");
        }
        Ok(())
    }

    /// Effective thumbnail concurrency.
    pub fn thumbnail_workers(&self) -> usize {
        if self.thumbnail_workers > 0 {
            return self.thumbnail_workers;
        }
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        (cpus / 2).clamp(1, 4)
    }

    /// The executable for `preview-worker` subprocesses.
    pub fn worker_exe(&self) -> std::io::Result<PathBuf> {
        match &self.worker_exe {
            Some(p) => Ok(p.clone()),
            None => std::env::current_exe(),
        }
    }

    pub fn max_input_bytes(&self) -> u64 {
        self.max_input_mb.saturating_mul(1024 * 1024)
    }

    pub fn office_max_input_bytes(&self) -> u64 {
        self.office_max_input_mb.saturating_mul(1024 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_and_validation() {
        let mut c = PreviewConfig::default();
        let env = |k: &str| match k {
            "KEEPNET_FFMPEG" => Some("/opt/ffmpeg/bin/ffmpeg".to_string()),
            "KEEPNET_HW_ACCEL" => Some("none".to_string()),
            "KEEPNET_MAX_TRANSCODES" => Some("3".to_string()),
            _ => None,
        };
        c.apply_env(&env).unwrap();
        assert_eq!(c.ffmpeg, "/opt/ffmpeg/bin/ffmpeg");
        assert_eq!(c.hw_accel, "none");
        assert_eq!(c.max_transcodes, 3);
        let bad = |k: &str| (k == "KEEPNET_HW_ACCEL").then(|| "cuda".to_string());
        assert!(PreviewConfig::default().apply_env(&bad).is_err());
        assert!((1..=4).contains(&c.thumbnail_workers()));
    }
}
