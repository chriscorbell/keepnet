//! Images with libvips and ImageMagick: thumbnails, and HEIC/HEIF, camera
//! RAW, TIFF and PSD converted to WebP for display. EXIF orientation is
//! applied in both.
//!
//! Both tools read hostile files, so they run as supervised subprocesses
//! (see [`super::process`]) with resource limits:
//!
//! - `vips` always runs with `VIPS_BLOCK_UNTRUSTED=1`, which turns off its
//!   ImageMagick, SVG and PDF loaders, so a file with a misleading name or
//!   header can't reach a bigger attack surface.
//! - `magick` is only given an explicit coder prefix (`dng:file`, `psd:file`,
//!   `bmp:file`) so it never guesses a format from content, and runs under
//!   the restrictive policy shipped in `deploy/hub/imagemagick-policy.xml`.
//!   Every camera RAW format goes through the `dng` coder: it is libraw, which
//!   recognizes CR2, NEF, ARW and the rest from the file's content. BMP
//!   thumbnails come from ImageMagick because libvips has no BMP loader of
//!   its own (its ImageMagick loader is blocked on purpose); a `.bmp` that
//!   isn't a BMP fails in the `bmp` coder and goes no further.

use super::kind::{ThumbSource, extension};
use super::process::{self, Limits, ToolError};
use super::tools::{ImageTools, Tool, found, missing};
use super::{CONVERTED_MAX_PX, INTERRUPTED_MESSAGE, PreviewConfig, THUMB_PX};
use crate::error::{ApiErr, ApiResult};
use keepnet_proto::ErrorCode;
use keepnet_proto::api::ToolStatus;
use std::path::Path;

/// WebP quality of thumbnails and of converted images.
const THUMB_QUALITY: u8 = 75;
const IMAGE_QUALITY: u8 = 85;

/// Finds `vips` and `magick` and which formats they read here.
pub async fn detect(cfg: &PreviewConfig) -> (ImageTools, Vec<ToolStatus>) {
    let (vips, magick) = tokio::join!(detect_vips(cfg), detect_magick(cfg));
    let (vips_tool, vips_heif, vips_status) = vips;
    let (magick_tool, magick_raw, magick_psd, magick_bmp, magick_status) = magick;
    (
        ImageTools {
            vips: vips_tool,
            vips_heif,
            magick: magick_tool,
            magick_raw,
            magick_psd,
            magick_bmp,
        },
        vec![vips_status, magick_status],
    )
}

async fn detect_vips(cfg: &PreviewConfig) -> (Option<Tool>, bool, ToolStatus) {
    let version = match process::first_line(&cfg.vips, &["--version"]).await {
        Ok(v) => v,
        Err(e) => return (None, false, missing("vips", why_missing(&cfg.vips, &e))),
    };
    let tool = Tool {
        program: cfg.vips.clone().into(),
        // `vips-8.17.3`
        version: Some(version.trim_start_matches("vips-").to_string()),
    };
    let heif = vips_has_heif(&cfg.vips).await;
    let mut status = found("vips", &tool);
    if !heif {
        status.detail = Some(format!(
            "{}; without HEIF support (libheif)",
            tool.program.display()
        ));
    }
    (Some(tool), heif, status)
}

async fn vips_has_heif(program: &str) -> bool {
    let mut cmd = process::command(program);
    cmd.arg("-l");
    let limits = Limits {
        timeout: Some(std::time::Duration::from_secs(15)),
        ..Limits::default()
    };
    match process::run(cmd, &limits).await {
        Ok(out) => String::from_utf8_lossy(&out.stdout).contains("heifload"),
        Err(_) => false,
    }
}

async fn detect_magick(cfg: &PreviewConfig) -> (Option<Tool>, bool, bool, bool, ToolStatus) {
    let first = match process::first_line(&cfg.magick, &["-version"]).await {
        Ok(v) => v,
        Err(e) => {
            return (
                None,
                false,
                false,
                false,
                missing("magick", why_missing(&cfg.magick, &e)),
            );
        }
    };
    // `Version: ImageMagick 7.1.2-36 Q16-HDRI x86_64 ...`. ImageMagick 6
    // has no `magick` command and different options.
    let version = first
        .split_whitespace()
        .skip_while(|w| *w != "ImageMagick")
        .nth(1)
        .map(str::to_string);
    if !version.as_deref().is_some_and(|v| v.starts_with('7')) {
        return (
            None,
            false,
            false,
            false,
            missing(
                "magick",
                format!("{} isn't ImageMagick 7 (it says {first:?})", cfg.magick),
            ),
        );
    }
    let tool = Tool {
        program: cfg.magick.clone().into(),
        version,
    };
    let mut cmd = process::command(&cfg.magick);
    cmd.args(["-list", "format"]);
    let limits = Limits {
        timeout: Some(std::time::Duration::from_secs(20)),
        ..Limits::default()
    };
    let formats = match process::run(cmd, &limits).await {
        Ok(out) => readable_formats(&String::from_utf8_lossy(&out.stdout)),
        Err(_) => Vec::new(),
    };
    let has = |f: &str| formats.iter().any(|x| x == f);
    let raw = has("DNG");
    let psd = has("PSD");
    let bmp = has("BMP");
    let mut status = found("magick", &tool);
    let mut notes = Vec::new();
    if !raw {
        notes.push("no camera RAW support (libraw)");
    }
    if !psd {
        notes.push("no PSD support");
    }
    if !bmp {
        notes.push("no BMP support");
    }
    if !notes.is_empty() {
        status.detail = Some(format!("{}; {}", tool.program.display(), notes.join(", ")));
    }
    (Some(tool), raw, psd, bmp, status)
}

fn why_missing(program: &str, e: &ToolError) -> String {
    match e {
        ToolError::Missing(_) => format!("{program} was not found"),
        other => format!("{program} doesn't work: {other}"),
    }
}

/// Format names (upper case) that `magick -list format` says can be read.
/// A line looks like `      DNG  DNG       r--   Digital Negative Raw Format`;
/// a `*` after the name marks a native coder.
fn readable_formats(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?.trim_end_matches('*');
            let _module = words.next()?;
            let mode = words.next()?;
            let mode_ok =
                mode.len() == 3 && mode.chars().all(|c| matches!(c, 'r' | 'w' | '+' | '-'));
            (mode_ok && mode.starts_with('r')).then(|| name.to_ascii_uppercase())
        })
        .collect()
}

/// Writes a WebP thumbnail with longest edge `px` of the image at `input`
/// (a local copy) to `out`. EXIF orientation
/// is applied; animated images give their first frame.
pub async fn thumbnail(
    cfg: &PreviewConfig,
    tools: &ImageTools,
    src: ThumbSource,
    input: &Path,
    out: &Path,
) -> ApiResult<&'static str> {
    render(cfg, tools, src, input, out, THUMB_PX, THUMB_QUALITY).await
}

/// Converts the image to a WebP with longest edge at most
/// [`CONVERTED_MAX_PX`] (never enlarged), orientation applied.
pub async fn convert(
    cfg: &PreviewConfig,
    tools: &ImageTools,
    src: ThumbSource,
    input: &Path,
    out: &Path,
) -> ApiResult<&'static str> {
    render(cfg, tools, src, input, out, CONVERTED_MAX_PX, IMAGE_QUALITY).await
}

async fn render(
    cfg: &PreviewConfig,
    tools: &ImageTools,
    src: ThumbSource,
    input: &Path,
    out: &Path,
    px: u32,
    quality: u8,
) -> ApiResult<&'static str> {
    let limits = Limits::converter(cfg);
    let cmd = match src {
        ThumbSource::Image | ThumbSource::Heic | ThumbSource::Tiff => {
            let vips = tools
                .vips
                .as_ref()
                .ok_or_else(|| ToolError::Missing("vips".into()))?;
            if src == ThumbSource::Heic && !tools.vips_heif {
                return Err(ToolError::Missing("libvips with libheif".into()).into());
            }
            vips_command(vips, input, out, px, quality)
        }
        ThumbSource::Raw | ThumbSource::Psd | ThumbSource::Bmp => {
            let magick = tools
                .magick
                .as_ref()
                .ok_or_else(|| ToolError::Missing("magick".into()))?;
            if src == ThumbSource::Bmp && !tools.magick_bmp {
                return Err(ToolError::Missing("ImageMagick with BMP support".into()).into());
            }
            magick_command(cfg, magick, src, input, out, px, quality)
        }
        ThumbSource::Video | ThumbSource::Audio | ThumbSource::Pdf => {
            unreachable!("not an image source: {src:?}")
        }
    };
    process::run(cmd, &limits).await.map_err(tool_error)?;
    match tokio::fs::metadata(out).await {
        Ok(m) if m.len() > 0 => Ok("image/webp"),
        _ => Err(ToolError::Failed {
            tool: "image converter".into(),
            status: "exit 0".into(),
            stderr: "no output was written".into(),
        }
        .into()),
    }
}

/// The API error for a failed run. Only a normal non-zero exit says the file
/// can't be converted (the cache remembers that, see `thumbs::cacheable`); a
/// tool killed by a signal or one that couldn't start may succeed next time.
fn tool_error(e: ToolError) -> ApiErr {
    match e {
        ToolError::Killed { .. } | ToolError::Io { .. } => {
            tracing::warn!("preview tool interrupted: {e}");
            ApiErr::new(ErrorCode::Io, INTERRUPTED_MESSAGE)
        }
        other => other.into(),
    }
}

/// A file name relative to `dir` when it's directly inside it (vips parses
/// `[options]` out of file names, so odd characters in a long path could be
/// misread), else the full path.
fn rel_name(dir: &Path, file: &Path) -> String {
    match file.strip_prefix(dir) {
        Ok(rel) if rel.components().count() == 1 => rel.to_string_lossy().into_owned(),
        _ => file.to_string_lossy().into_owned(),
    }
}

fn vips_command(
    vips: &Tool,
    input: &Path,
    out: &Path,
    px: u32,
    quality: u8,
) -> tokio::process::Command {
    let mut cmd = process::command(&vips.program);
    let dir = input.parent().filter(|d| out.parent() == Some(*d));
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let name = |p: &Path| match dir {
        Some(d) => rel_name(d, p),
        None => p.to_string_lossy().into_owned(),
    };
    cmd.env("VIPS_BLOCK_UNTRUSTED", "1")
        .env("VIPS_CONCURRENCY", "2")
        // `thumbnail` reads shrunk-on-load and applies EXIF orientation.
        .arg("thumbnail")
        .arg(name(input))
        .arg(format!("{}[Q={quality},strip]", name(out)))
        .arg(px.to_string())
        .args(["--size", "down"]);
    cmd
}

fn magick_command(
    cfg: &PreviewConfig,
    magick: &Tool,
    src: ThumbSource,
    input: &Path,
    out: &Path,
    px: u32,
    quality: u8,
) -> tokio::process::Command {
    let coder = match src {
        ThumbSource::Psd => "psd",
        ThumbSource::Bmp => "bmp",
        // libraw reads every camera format through the `dng` coder.
        _ => "dng",
    };
    let mut cmd = process::command(&magick.program);
    if let Some(dir) = out.parent() {
        cmd.env("MAGICK_TEMPORARY_PATH", dir);
    }
    cmd.env("OMP_NUM_THREADS", "2")
        .env("MAGICK_THREAD_LIMIT", "2")
        .args(["-limit", "memory", "1GiB", "-limit", "map", "2GiB"])
        .args(["-limit", "disk", "2GiB", "-limit", "time"])
        .arg(cfg.timeout_secs.max(1).to_string())
        // `[0]`: the first frame, or a PSD's flattened composite. The coder
        // prefix is what keeps a misnamed file from reaching any other coder.
        .arg(format!("{coder}:{}[0]", input.display()))
        .args(["-auto-orient", "-strip"])
        .arg(if px >= CONVERTED_MAX_PX {
            "-resize"
        } else {
            "-thumbnail"
        })
        // `>`: shrink only. (No shell is involved, so no quoting.)
        .arg(format!("{px}x{px}>"))
        .args(["-quality", &quality.to_string()])
        .arg(format!("webp:{}", out.display()));
    cmd
}

/// The file extension (lower case, no dot) to give a local copy of `name`.
pub fn suffix_for(name: &str) -> String {
    match extension(name) {
        Some(e) if e.chars().all(|c| c.is_ascii_alphanumeric()) => format!(".{e}"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_magick_format_listing() {
        let listing = "\
   Format  Module    Mode  Description
-------------------------------------------------------------------------------
      3FR  DNG       r--   Hasselblad CFV/H3D39II Raw Format (0.21.4-Release)
      DNG  DNG       r--   Digital Negative Raw Format (0.21.4-Release)
      PSD* PSD       rw+   Adobe Photoshop bitmap
     TIFF* TIFF      rw+   Tagged Image File Format (LIBTIFF, Version 4.7.2)
     JBIG  JBIG      -w-   Joint Bi-level Image experts Group interchange format
";
        let f = readable_formats(listing);
        assert!(f.contains(&"DNG".to_string()));
        assert!(f.contains(&"PSD".to_string()), "a * marks a native coder");
        assert!(f.contains(&"TIFF".to_string()));
        assert!(!f.contains(&"JBIG".to_string()), "write-only");
        assert!(!f.contains(&"FORMAT".to_string()));
    }

    #[test]
    fn only_a_normal_failure_blames_the_file() {
        use crate::preview::FILE_FAILED_MESSAGE;
        let failed = ToolError::Failed {
            tool: "vips".into(),
            status: "exit status: 1".into(),
            stderr: "bad".into(),
        };
        assert_eq!(tool_error(failed).0.message, FILE_FAILED_MESSAGE);
        let killed = ToolError::Killed {
            tool: "magick".into(),
            status: "signal: 9".into(),
            stderr: String::new(),
        };
        assert_eq!(tool_error(killed).0.message, INTERRUPTED_MESSAGE);
        let io = ToolError::Io {
            tool: "vips".into(),
            source: std::io::Error::other("no fork"),
        };
        assert_eq!(tool_error(io).0.message, INTERRUPTED_MESSAGE);
        let timeout = ToolError::Timeout {
            tool: "vips".into(),
            secs: 1,
        };
        assert_eq!(tool_error(timeout).code(), ErrorCode::Timeout);
    }

    #[test]
    fn every_raw_format_goes_through_the_dng_coder() {
        let tool = Tool {
            program: "magick".into(),
            version: None,
        };
        let cfg = PreviewConfig::default();
        for name in ["a.CR2", "a.nef", "a.arw", "a.dng", "a.rw2", "noext"] {
            let path = format!("/t/{name}");
            let cmd = magick_command(
                &cfg,
                &tool,
                ThumbSource::Raw,
                Path::new(&path),
                Path::new("/t/o.webp"),
                320,
                75,
            );
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(args.contains(&format!("dng:{path}[0]")), "{name}: {args:?}");
        }
    }

    #[test]
    fn bmp_goes_through_the_bmp_coder_only() {
        let tool = Tool {
            program: "magick".into(),
            version: None,
        };
        let cfg = PreviewConfig::default();
        for name in ["a.bmp", "A.BMP", "noext", "evil.svg"] {
            let path = format!("/t/{name}");
            let cmd = magick_command(
                &cfg,
                &tool,
                ThumbSource::Bmp,
                Path::new(&path),
                Path::new("/t/o.webp"),
                320,
                75,
            );
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(args.contains(&format!("bmp:{path}[0]")), "{name}: {args:?}");
            assert!(args.contains(&"320x320>".to_string()));
            assert_eq!(args.last().unwrap(), "webp:/t/o.webp");
            // Every path-like argument carries an explicit coder prefix.
            for a in &args {
                assert!(
                    !a.starts_with('/'),
                    "a bare path would let ImageMagick guess the format: {a}"
                );
            }
        }
    }

    #[test]
    fn suffixes() {
        assert_eq!(suffix_for("Photo.HEIC"), ".heic");
        assert_eq!(suffix_for("noext"), "");
        assert_eq!(suffix_for("evil.j[pg"), "");
    }

    #[test]
    fn vips_command_uses_names_relative_to_the_scratch_dir() {
        let tool = Tool {
            program: "vips".into(),
            version: None,
        };
        let cmd = vips_command(
            &tool,
            Path::new("/data/previews/tmp/src-x.heic"),
            Path::new("/data/previews/tmp/out-y.webp"),
            320,
            75,
        );
        let std = cmd.as_std();
        let args: Vec<_> = std
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "thumbnail",
                "src-x.heic",
                "out-y.webp[Q=75,strip]",
                "320",
                "--size",
                "down"
            ]
        );
        assert_eq!(std.get_current_dir(), Some(Path::new("/data/previews/tmp")));
        let env: Vec<_> = std.get_envs().collect();
        assert!(
            env.iter()
                .any(|(k, v)| *k == "VIPS_BLOCK_UNTRUSTED" && v.is_some_and(|v| v == "1"))
        );
    }

    #[test]
    fn magick_command_has_an_explicit_coder_and_orientation() {
        let tool = Tool {
            program: "magick".into(),
            version: None,
        };
        let cfg = PreviewConfig::default();
        let cmd = magick_command(
            &cfg,
            &tool,
            ThumbSource::Raw,
            Path::new("/t/src-1.CR2"),
            Path::new("/t/out-1.webp"),
            320,
            75,
        );
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.contains(&"dng:/t/src-1.CR2[0]".to_string()),
            "{args:?}"
        );
        assert!(args.contains(&"-auto-orient".to_string()));
        assert!(args.contains(&"320x320>".to_string()));
        assert!(args.contains(&"-thumbnail".to_string()));
        assert_eq!(args.last().unwrap(), "webp:/t/out-1.webp");

        let cmd = magick_command(
            &cfg,
            &tool,
            ThumbSource::Psd,
            Path::new("/t/src-1.psd"),
            Path::new("/t/out-1.webp"),
            CONVERTED_MAX_PX,
            85,
        );
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"psd:/t/src-1.psd[0]".to_string()));
        assert!(args.contains(&"-resize".to_string()));
        assert!(args.contains(&"4096x4096>".to_string()));
    }
}
