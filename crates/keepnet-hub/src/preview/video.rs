//! Video and audio with ffmpeg: details (ffprobe), poster thumbnails and
//! cover art, and on-the-fly transcodes to H.264/AAC fragmented MP4 with
//! hardware encoding when available.
//!
//! ffmpeg and ffprobe read the file over a loopback URL
//! ([`SourceServer::lease`](super::source::SourceServer::lease)), so seeking
//! (`-ss`, MP4 indexes at the end of the file) costs Range requests instead
//! of a whole-file download.

use super::PreviewConfig;
use super::kind;
use super::process::{self, Limits, Supervised, ToolError};
use super::source::SourceLease;
use super::tools::{self, Tool, Tools, VideoTools};
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use bytes::Bytes;
use futures_util::Stream;
use keepnet_proto::api::{HwAccel, MediaInfo, PreviewKind, ToolStatus};
use keepnet_proto::{EntryKind, ErrorCode, FileEntry};
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::io::ReaderStream;

/// Longest a hardware encoder test (and any other detection step) may take.
const DETECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a software transcode may take to produce its first fragment.
pub(super) const FIRST_FRAGMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// The same for a hardware transcode: a driver that hangs is detected sooner
/// and the stream falls back to software.
pub(super) const HW_FIRST_FRAGMENT_TIMEOUT: Duration = Duration::from_secs(10);
/// Consecutive failed hardware transcodes after which the hub stops trying
/// hardware until it restarts.
const HW_MAX_FAILURES: u32 = 3;
/// A client that doesn't read its transcode for this long (a paused or
/// stalled connection) loses it: ffmpeg is killed and the slot and the source
/// lease are freed.
pub const CLIENT_IDLE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// Largest block ffmpeg and ffprobe may allocate at once (`-max_alloc`), so a
/// corrupt header can't ask for gigabytes in one go.
const MAX_ALLOC: &str = "1073741824";
/// The only protocols ffmpeg and ffprobe may open: the loopback lease URL.
/// (`file`, `concat`, `rtp`, `udp`, ... stay off, so a crafted playlist or
/// SDP can't read local files or reach other machines over those.)
const PROTOCOLS: &str = "http,tcp";
/// The only demuxers ffmpeg and ffprobe may use: ordinary media containers.
/// Excludes the ones that open further URLs named inside the file (`hls`,
/// `dash`, `sdp`, `concat`, `rtsp`, ...), so those fail before any network
/// access.
const DEMUXERS: &str = "mov,matroska,webm,avi,asf,mpegts,mpeg,mpegvideo,mpeg4video,h264,hevc,\
flv,ogg,mp3,flac,wav,w64,aac,ac3,eac3,truehd,mlp,aiff,ape,wv,tta,tak,dts,dtshd,amr,gsm,caf,au,\
voc,rm,mxf,gxf,nut,ivf,dv,swf,mpc,mpc8,vc1";
/// `format_name` parts that mean a playlist or a network source; refused
/// even if a demuxer list ever let one through.
const BLOCKED_FORMATS: &[&str] = &[
    "dash",
    "hls",
    "applehttp",
    "sdp",
    "rtp",
    "rtsp",
    "concat",
    "ffconcat",
    "smoothstreaming",
    "libgme",
    "image2",
    "image2pipe",
];
/// How long a request waits for a free transcode slot before it gets a 429.
const SLOT_WAIT: Duration = Duration::from_secs(3);
/// What the 429 tells the client to wait.
pub(super) const SLOT_RETRY_AFTER_MS: u64 = 2000;
/// Tallest transcoded video.
pub(super) const MAX_HEIGHT: u32 = 1080;

// --- detection -------------------------------------------------------------

fn tool_version(line: &str) -> Option<String> {
    // "ffmpeg version 8.0.1-3ubuntu2 Copyright (c) ..."
    let mut words = line.split_whitespace();
    while let Some(w) = words.next() {
        if w == "version" {
            return words.next().map(str::to_string);
        }
    }
    None
}

async fn find(program: &str) -> Result<Tool, String> {
    match process::first_line(program, &["-version"]).await {
        Ok(line) => Ok(Tool {
            program: PathBuf::from(program),
            version: tool_version(&line).or(Some(line).filter(|l| !l.is_empty())),
        }),
        Err(ToolError::Missing(_)) => Err(format!("{program} not found")),
        Err(e) => Err(format!("{program} doesn't run: {e}")),
    }
}

/// The first VAAPI render node (or the configured one), if it exists.
fn render_node(cfg: &PreviewConfig) -> Option<PathBuf> {
    if let Some(p) = &cfg.vaapi_device {
        return p.exists().then(|| p.clone());
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

/// How one encoder is set up on the ffmpeg command line.
pub(super) struct Encoder {
    /// Global options before the input (hardware device setup).
    pub(super) device_args: Vec<OsString>,
    /// Appended to the `-vf` chain (frames are uploaded to the device).
    pub(super) filter_tail: &'static str,
    /// The video codec and its quality settings.
    pub(super) codec_args: Vec<OsString>,
}

pub(super) fn encoder(hw: HwAccel, device: Option<&Path>) -> Encoder {
    let os = |s: &str| OsString::from(s);
    match (hw, device) {
        (HwAccel::Vaapi, Some(dev)) => Encoder {
            device_args: vec![
                os("-init_hw_device"),
                format!("vaapi=va:{}", dev.display()).into(),
                os("-filter_hw_device"),
                os("va"),
            ],
            filter_tail: ",format=nv12,hwupload",
            codec_args: ["-c:v", "h264_vaapi", "-qp", "24"].map(os).to_vec(),
        },
        (HwAccel::Qsv, Some(dev)) => Encoder {
            // QSV on Linux sits on top of a VAAPI device.
            device_args: vec![
                os("-init_hw_device"),
                format!("vaapi=va:{}", dev.display()).into(),
                os("-init_hw_device"),
                os("qsv=qs@va"),
                os("-filter_hw_device"),
                os("qs"),
            ],
            filter_tail: ",format=nv12,hwupload=extra_hw_frames=64",
            codec_args: [
                "-c:v",
                "h264_qsv",
                "-preset",
                "veryfast",
                "-global_quality",
                "24",
                "-look_ahead",
                "0",
            ]
            .map(os)
            .to_vec(),
        },
        _ => Encoder {
            device_args: Vec::new(),
            filter_tail: "",
            codec_args: [
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p",
            ]
            .map(os)
            .to_vec(),
        },
    }
}

/// The ffmpeg encoder a run uses, as its log label: the encoder name and
/// whether it is hardware or software (`h264_vaapi (hardware)`,
/// `libx264 (software)`, `aac (audio only)`).
pub(super) fn encoder_label(hw: HwAccel, audio_only: bool) -> String {
    if audio_only {
        return "aac (audio only)".into();
    }
    let kind = if hw == HwAccel::None {
        "software"
    } else {
        "hardware"
    };
    format!("{} ({kind})", encoder_name(hw))
}

/// The ffmpeg video encoder behind `hw`.
fn encoder_name(hw: HwAccel) -> &'static str {
    match hw {
        HwAccel::Vaapi => "h264_vaapi",
        HwAccel::Qsv => "h264_qsv",
        _ => "libx264",
    }
}

/// The log line for a run that uses software although `configured` hardware
/// is set up, with the short `why` (`failed to start`, `timed out`, ...).
pub(super) fn software_fallback(configured: HwAccel, why: &str) -> String {
    format!(
        "hardware video encoding ({}) {why}; using {}",
        encoder_name(configured),
        encoder_label(HwAccel::None, false)
    )
}

/// A tiny test encode with the given hardware encoder.
async fn hw_works(ffmpeg: &Tool, hw: HwAccel, device: &Path) -> Result<(), String> {
    let enc = encoder(hw, Some(device));
    let mut cmd = process::command(&ffmpeg.program);
    cmd.args(["-hide_banner", "-nostdin", "-v", "error"]);
    cmd.args(&enc.device_args);
    cmd.args([
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=320x240:rate=10:duration=1",
    ]);
    cmd.arg("-vf")
        .arg(format!("format=yuv420p{}", enc.filter_tail));
    cmd.args(&enc.codec_args);
    cmd.args(["-frames:v", "5", "-f", "null", "-"]);
    let limits = Limits {
        timeout: Some(DETECT_TIMEOUT),
        low_priority: true,
        ..Limits::default()
    };
    process::run(cmd, &limits)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Finds ffmpeg and ffprobe, whether ffmpeg can encode WebP, and the
/// hardware encoder to use (per `cfg.hw_accel`; `auto` probes VAAPI, then
/// QSV, with a tiny test encode).
pub async fn detect(cfg: &PreviewConfig) -> (VideoTools, Vec<ToolStatus>) {
    let (ffmpeg, ffprobe) = tokio::join!(find(&cfg.ffmpeg), find(&cfg.ffprobe));
    let mut statuses = Vec::new();
    let mut video = VideoTools::default();
    match ffmpeg {
        Ok(t) => {
            statuses.push(tools::found("ffmpeg", &t));
            video.ffmpeg = Some(t);
        }
        Err(why) => statuses.push(tools::missing("ffmpeg", why)),
    }
    match ffprobe {
        Ok(t) => {
            statuses.push(tools::found("ffprobe", &t));
            video.ffprobe = Some(t);
        }
        Err(why) => statuses.push(tools::missing("ffprobe", why)),
    }
    let Some(ffmpeg) = video.ffmpeg.clone() else {
        return (video, statuses);
    };
    video.webp_encoder = has_webp(&ffmpeg).await;

    let wanted: &[HwAccel] = match cfg.hw_accel.as_str() {
        "vaapi" => &[HwAccel::Vaapi],
        "qsv" => &[HwAccel::Qsv],
        "auto" => &[HwAccel::Vaapi, HwAccel::Qsv],
        _ => &[],
    };
    if !wanted.is_empty() {
        match render_node(cfg) {
            None => {
                if cfg.hw_accel != "auto" {
                    tracing::warn!(
                        "previews.hw_accel is {} but there is no render device; using software encoding",
                        cfg.hw_accel
                    );
                }
            }
            Some(dev) => {
                for &hw in wanted {
                    match hw_works(&ffmpeg, hw, &dev).await {
                        Ok(()) => {
                            video.hw_accel = hw;
                            video.hw_device = Some(dev.clone());
                            break;
                        }
                        Err(why) => {
                            tracing::debug!(
                                "{hw:?} encoding on {} doesn't work: {why}",
                                dev.display()
                            );
                        }
                    }
                }
                if video.hw_accel == HwAccel::None && cfg.hw_accel != "auto" {
                    tracing::warn!(
                        "previews.hw_accel is {} but its test encode failed; using software encoding",
                        cfg.hw_accel
                    );
                }
            }
        }
    }
    (video, statuses)
}

async fn has_webp(ffmpeg: &Tool) -> bool {
    let mut cmd = process::command(&ffmpeg.program);
    cmd.args(["-hide_banner", "-encoders"]);
    let limits = Limits {
        timeout: Some(DETECT_TIMEOUT),
        ..Limits::default()
    };
    match process::run(cmd, &limits).await {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some("libwebp")),
        Err(_) => false,
    }
}

// --- probing ---------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(super) struct StreamInfo {
    pub(super) index: u32,
    codec_type: String,
    codec: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    pix_fmt: Option<String>,
    /// Display rotation in degrees (from the display matrix or the `rotate`
    /// tag); 0 when there is none.
    rotation: i32,
    /// Cover art stored as a video stream.
    attached_pic: bool,
    /// Frames per second (`avg_frame_rate`, else `r_frame_rate`) when the
    /// container states a sane one.
    pub(super) frame_rate: Option<f64>,
}

impl StreamInfo {
    /// Whether players show the picture turned a quarter (so width and
    /// height trade places).
    fn quarter_turned(&self) -> bool {
        matches!(self.rotation.rem_euclid(360), 90 | 270)
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Probed {
    format_name: Option<String>,
    pub(super) duration_ms: Option<u64>,
    streams: Vec<StreamInfo>,
}

impl Probed {
    /// The first real video stream (not cover art).
    pub(super) fn video(&self) -> Option<&StreamInfo> {
        self.streams
            .iter()
            .find(|s| s.codec_type == "video" && !s.attached_pic)
    }

    pub(super) fn audio(&self) -> Option<&StreamInfo> {
        self.streams.iter().find(|s| s.codec_type == "audio")
    }

    fn cover(&self) -> Option<&StreamInfo> {
        self.streams
            .iter()
            .find(|s| s.codec_type == "video" && s.attached_pic)
    }

    /// Whether the container is a playlist or a network source, which this
    /// module never opens.
    fn blocked_format(&self) -> bool {
        self.format_name
            .as_deref()
            .is_some_and(|n| n.split(',').any(|f| BLOCKED_FORMATS.contains(&f.trim())))
    }
}

/// A frame rate like `24000/1001` (or `25`); `None` for `0/0` and anything
/// outside 0.1 to 1000 frames per second.
fn parse_rate(s: &str) -> Option<f64> {
    let (num, den) = s.split_once('/').unwrap_or((s, "1"));
    let rate = num.trim().parse::<f64>().ok()? / den.trim().parse::<f64>().ok()?;
    (rate.is_finite() && (0.1..=1000.0).contains(&rate)).then_some(rate)
}

fn parse_rotation(stream: &Value) -> i32 {
    let from_side_data = stream
        .get("side_data_list")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().find_map(|d| d.get("rotation")))
        .and_then(Value::as_f64);
    let from_tag = || {
        stream
            .pointer("/tags/rotate")
            .and_then(Value::as_str)
            .and_then(|r| r.trim().parse::<f64>().ok())
    };
    from_side_data
        .or_else(from_tag)
        .filter(|r| r.is_finite())
        .map_or(0, |r| r.round() as i32)
}

fn parse_probe(json: &[u8]) -> Option<Probed> {
    let v: Value = serde_json::from_slice(json).ok()?;
    let format = v.get("format");
    let secs = |x: Option<&Value>| -> Option<f64> {
        let x = x?;
        x.as_f64()
            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
            .filter(|d| d.is_finite() && *d >= 0.0)
    };
    let streams: Vec<StreamInfo> = v
        .get("streams")?
        .as_array()?
        .iter()
        .map(|s| StreamInfo {
            index: s.get("index").and_then(Value::as_u64).unwrap_or(0) as u32,
            codec_type: s
                .get("codec_type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            codec: s
                .get("codec_name")
                .and_then(Value::as_str)
                .map(str::to_string),
            width: s.get("width").and_then(Value::as_u64).map(|w| w as u32),
            height: s.get("height").and_then(Value::as_u64).map(|h| h as u32),
            pix_fmt: s.get("pix_fmt").and_then(Value::as_str).map(str::to_string),
            rotation: parse_rotation(s),
            attached_pic: s
                .pointer("/disposition/attached_pic")
                .and_then(Value::as_u64)
                == Some(1),
            frame_rate: ["avg_frame_rate", "r_frame_rate"]
                .iter()
                .find_map(|k| s.get(*k).and_then(Value::as_str).and_then(parse_rate)),
        })
        .collect();
    let duration = secs(format.and_then(|f| f.get("duration"))).or_else(|| {
        // Some containers only carry a stream duration.
        v["streams"]
            .as_array()?
            .iter()
            .find_map(|s| secs(s.get("duration")))
    });
    Some(Probed {
        format_name: format
            .and_then(|f| f.get("format_name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        duration_ms: duration.map(|d| (d * 1000.0).round() as u64),
        streams,
    })
}

fn limits(cfg: &PreviewConfig) -> Limits {
    // ffmpeg maps large regions it never touches, so no address-space limit;
    // RLIMIT_DATA counts heap and private anonymous memory only (not the
    // shared device mappings VAAPI uses).
    Limits {
        timeout: Some(Duration::from_secs(cfg.timeout_secs.max(1))),
        memory_bytes: None,
        data_bytes: Some(cfg.memory_limit_mb.saturating_mul(1024 * 1024)),
        file_bytes: Some(256 * 1024 * 1024),
        cpu_secs: None,
        low_priority: true,
    }
}

/// The options every ffmpeg and ffprobe run that reads a lease URL gets
/// before `-i`: an allocation cap, and the protocol and demuxer whitelists.
pub(super) fn input_guards() -> [&'static str; 6] {
    [
        "-max_alloc",
        MAX_ALLOC,
        "-protocol_whitelist",
        PROTOCOLS,
        "-format_whitelist",
        DEMUXERS,
    ]
}

pub(super) async fn probe_url(cfg: &PreviewConfig, ffprobe: &Tool, url: &str) -> ApiResult<Probed> {
    let mut cmd = process::command(&ffprobe.program);
    cmd.args(["-v", "error", "-print_format", "json"]);
    cmd.args(["-show_format", "-show_streams"]);
    cmd.args(input_guards());
    cmd.arg("-i").arg(url);
    let out = process::run(cmd, &limits(cfg)).await?;
    let probed = parse_probe(&out.stdout).ok_or_else(|| ToolError::Failed {
        tool: "ffprobe".into(),
        status: "unreadable output".into(),
        stderr: String::new(),
    })?;
    if probed.blocked_format() {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "this file is a playlist or stream description, not a media file",
        ));
    }
    Ok(probed)
}

const DIRECT_VIDEO: &[&str] = &["h264", "vp8", "vp9", "av1"];
const DIRECT_AUDIO: &[&str] = &["aac", "mp3", "opus", "vorbis", "flac"];
/// 8-bit 4:2:0, which every browser decodes (10-bit and 4:4:4 H.264 mostly
/// don't play).
const DIRECT_PIX_FMT: &[&str] = &["yuv420p", "yuvj420p"];

/// What the direct-play rule looks at.
struct Streams<'a> {
    container: Option<&'a str>,
    video: Option<&'a str>,
    pix_fmt: Option<&'a str>,
    audio: Option<&'a str>,
}

/// Whether browsers can very likely play the raw file. Conservative and
/// browser-agnostic: a few well-supported containers with well-supported
/// codecs (and, for video, 8-bit 4:2:0 pixels when known); everything else
/// (MKV, AVI, WMV, MPEG-TS, HEVC, ...) is false and the UI transcodes.
fn direct_play(name: &str, s: &Streams<'_>) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let formats: Vec<&str> = s
        .container
        .map(|c| c.split(',').map(str::trim).collect())
        .unwrap_or_default();
    let has = |f: &str| formats.contains(&f);
    let container_ok = if has("matroska") || has("webm") {
        // Matroska and WebM share one ffprobe name; only .webm counts.
        matches!(ext.as_str(), "webm" | "weba")
    } else if has("mp4") || has("mov") {
        matches!(ext.as_str(), "mp4" | "m4v" | "m4a" | "mov")
    } else if has("ogg") {
        matches!(ext.as_str(), "ogg" | "oga" | "ogv" | "opus")
    } else {
        has("mp3") || has("wav") || has("flac") || has("aac")
    };
    if !container_ok || (s.video.is_none() && s.audio.is_none()) {
        return false;
    }
    let video_ok = s.video.is_none_or(|v| DIRECT_VIDEO.contains(&v))
        && (s.video.is_none() || s.pix_fmt.is_none_or(|p| DIRECT_PIX_FMT.contains(&p)));
    let pcm = matches!(s.audio, Some("pcm_s16le" | "pcm_s24le")) && has("wav");
    let audio_ok = s.audio.is_none_or(|a| DIRECT_AUDIO.contains(&a) || pcm);
    video_ok && audio_ok
}

fn media_info(name: &str, p: &Probed, transcode: bool) -> MediaInfo {
    let video = p.video();
    let video_codec = video.and_then(|v| v.codec.clone());
    let audio_codec = p.audio().and_then(|a| a.codec.clone());
    // Sizes as the picture is shown: a phone video stored sideways and
    // flagged to turn 90 degrees is taller than wide.
    let (width, height) = match video {
        Some(v) if v.quarter_turned() => (v.height, v.width),
        Some(v) => (v.width, v.height),
        None => (None, None),
    };
    MediaInfo {
        duration_ms: p.duration_ms,
        direct_play: direct_play(
            name,
            &Streams {
                container: p.format_name.as_deref(),
                video: video_codec.as_deref(),
                pix_fmt: video.and_then(|v| v.pix_fmt.as_deref()),
                audio: audio_codec.as_deref(),
            },
        ),
        container: p.format_name.clone(),
        video_codec,
        audio_codec,
        width,
        height,
        transcode,
    }
}

pub(super) fn reject_dir(entry: &FileEntry) -> ApiResult<()> {
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder",
        ));
    }
    Ok(())
}

/// Runs ffprobe on the file (read over the loopback source URL).
pub async fn probe(
    state: &Shared,
    tools: &Tools,
    node_id: &str,
    entry: &FileEntry,
) -> ApiResult<MediaInfo> {
    reject_dir(entry)?;
    let ffprobe = tools
        .video
        .ffprobe
        .as_ref()
        .ok_or_else(|| ToolError::Missing("ffprobe".into()))?;
    let lease = state.previews.source.lease(state, node_id, entry).await?;
    let probed = probe_url(&state.previews.config, ffprobe, &lease.url).await?;
    Ok(media_info(
        &entry.name,
        &probed,
        tools.video.ffmpeg.is_some(),
    ))
}

// --- posters ---------------------------------------------------------------

/// Where in a video of `duration_ms` the poster frame is taken: 10% in, at
/// least one second, never past the end.
fn poster_seconds(duration_ms: Option<u64>) -> f64 {
    let Some(ms) = duration_ms else { return 1.0 };
    let d = ms as f64 / 1000.0;
    (d * 0.1).max(1.0).min((d - 0.1).max(0.0))
}

/// Writes a poster frame (video) or the embedded cover art (audio) as a
/// thumbnail with longest edge `px` to `out`, and returns its MIME type
/// (`image/webp`, or `image/jpeg` when ffmpeg lacks libwebp).
pub async fn poster(
    state: &Shared,
    tools: &Tools,
    node_id: &str,
    entry: &FileEntry,
    px: u32,
    out: &Path,
) -> ApiResult<&'static str> {
    reject_dir(entry)?;
    let cfg = &state.previews.config;
    let ffmpeg = tools
        .video
        .ffmpeg
        .as_ref()
        .ok_or_else(|| ToolError::Missing("ffmpeg".into()))?;
    let ffprobe = tools
        .video
        .ffprobe
        .as_ref()
        .ok_or_else(|| ToolError::Missing("ffprobe".into()))?;
    let lease = state.previews.source.lease(state, node_id, entry).await?;
    let probed = probe_url(cfg, ffprobe, &lease.url).await?;
    let webp = tools.video.webp_encoder;
    let mime = if webp { "image/webp" } else { "image/jpeg" };

    let attempt = |seek: Option<f64>, map: u32| {
        let _ = std::fs::remove_file(out);
        frame(cfg, ffmpeg, &lease.url, seek, map, px, webp, out)
    };
    let produced = |out: &Path| std::fs::metadata(out).is_ok_and(|m| m.len() > 0);

    if let Some(video) = probed.video() {
        let t = poster_seconds(probed.duration_ms);
        attempt(Some(t), video.index).await?;
        if !produced(out) && t > 0.0 {
            // Seeked past the last frame (a wrong duration): use the first.
            attempt(None, video.index).await?;
        }
    } else if let Some(cover) = probed.cover() {
        attempt(None, cover.index).await?;
    } else {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "this file has no cover art",
        ));
    }
    if !produced(out) {
        return Err(ApiErr::new(
            ErrorCode::Io,
            "couldn't make a preview of this file",
        ));
    }
    Ok(mime)
}

/// One frame of stream `map` (by index), scaled to fit `px`.
#[allow(clippy::too_many_arguments)]
async fn frame(
    cfg: &PreviewConfig,
    ffmpeg: &Tool,
    url: &str,
    seek: Option<f64>,
    map: u32,
    px: u32,
    webp: bool,
    out: &Path,
) -> Result<(), ToolError> {
    let mut cmd = process::command(&ffmpeg.program);
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y"]);
    cmd.args(input_guards());
    if let Some(t) = seek {
        cmd.arg("-ss").arg(format!("{t:.3}"));
    }
    cmd.arg("-i").arg(url);
    cmd.arg("-map").arg(format!("0:{map}"));
    let fit =
        format!("scale=w='min({px},iw)':h='min({px},ih)':force_original_aspect_ratio=decrease");
    cmd.args(["-an", "-sn", "-frames:v", "1", "-vf"]);
    if webp {
        cmd.arg(fit);
        cmd.args(["-c:v", "libwebp", "-quality", "75"]);
    } else {
        cmd.arg(format!("{fit},format=yuvj420p"));
        cmd.args(["-c:v", "mjpeg", "-q:v", "4"]);
    }
    cmd.args(["-f", "image2", "-update", "1"]).arg(out);
    process::run(cmd, &limits(cfg)).await.map(|_| ())
}

// --- transcoding -----------------------------------------------------------

/// What a running transcode holds on to. Dropped in field order: ffmpeg dies
/// first, then the slot is freed, then the lease it read from goes away.
struct Running {
    _process: Supervised,
    _permit: OwnedSemaphorePermit,
    _lease: SourceLease,
}

/// When the client last took data, shared with the watchdog task.
struct Pulse {
    base: Instant,
    /// Milliseconds after `base` of the last poll that took (or waited for)
    /// data.
    last_ms: AtomicU64,
    /// The last poll found no data yet: ffmpeg is the one being waited for,
    /// not the client.
    waiting_on_ffmpeg: AtomicBool,
    /// The watchdog ended the stream.
    expired: AtomicBool,
}

impl Pulse {
    fn new() -> Pulse {
        Pulse {
            base: Instant::now(),
            last_ms: AtomicU64::new(0),
            waiting_on_ffmpeg: AtomicBool::new(false),
            expired: AtomicBool::new(false),
        }
    }

    fn touch(&self) {
        let ms = self.base.elapsed().as_millis() as u64;
        self.last_ms.store(ms, Ordering::Relaxed);
    }

    /// How long nobody has polled although there was data to hand over.
    fn client_idle(&self) -> Duration {
        if self.waiting_on_ffmpeg.load(Ordering::Relaxed) {
            return Duration::ZERO;
        }
        let now = self.base.elapsed().as_millis() as u64;
        Duration::from_millis(now.saturating_sub(self.last_ms.load(Ordering::Relaxed)))
    }
}

/// A running transcode: the bytes of a fragmented MP4. Dropping it kills
/// ffmpeg (its whole process group), frees the transcode slot and removes
/// the source lease, so a client that disconnects stops the work at once. A
/// client that stays connected but stops reading is cut off after
/// [`CLIENT_IDLE_TIMEOUT`] by a watchdog that does the same, and the body
/// ends.
pub struct TranscodeStream {
    running: Arc<Mutex<Option<Running>>>,
    pulse: Arc<Pulse>,
    watchdog: tokio::task::JoinHandle<()>,
    first: Option<Bytes>,
    reader: ReaderStream<ChildStdout>,
    audio: bool,
}

impl TranscodeStream {
    /// `audio/mp4` for audio files, else `video/mp4`.
    pub fn mime(&self) -> &'static str {
        if self.audio { "audio/mp4" } else { "video/mp4" }
    }

    /// Whether the idle watchdog has already ended this stream.
    pub fn expired(&self) -> bool {
        self.pulse.expired.load(Ordering::Relaxed)
    }
}

impl Drop for TranscodeStream {
    fn drop(&mut self) {
        self.watchdog.abort();
        if let Ok(mut running) = self.running.lock() {
            running.take();
        }
    }
}

impl Stream for TranscodeStream {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.pulse.expired.load(Ordering::Relaxed) {
            return Poll::Ready(None);
        }
        self.pulse.touch();
        self.pulse.waiting_on_ffmpeg.store(false, Ordering::Relaxed);
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(first)));
        }
        let polled = Pin::new(&mut self.reader).poll_next(cx);
        if polled.is_pending() {
            self.pulse.waiting_on_ffmpeg.store(true, Ordering::Relaxed);
        }
        polled
    }
}

/// Ends a stream whose client stopped reading: kills ffmpeg and frees the
/// slot and lease even though the body is still held by a stalled
/// connection.
fn spawn_watchdog(
    running: Arc<Mutex<Option<Running>>>,
    pulse: Arc<Pulse>,
    idle: Duration,
) -> tokio::task::JoinHandle<()> {
    let tick = (idle / 4).clamp(Duration::from_millis(20), Duration::from_secs(10));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tick).await;
            if pulse.client_idle() >= idle {
                tracing::info!(
                    "a client stopped reading its transcode for {} s; stopping it",
                    idle.as_secs()
                );
                pulse.expired.store(true, Ordering::Relaxed);
                if let Ok(mut running) = running.lock() {
                    running.take();
                }
                return;
            }
        }
    })
}

/// The ffmpeg arguments for a transcode of `url` from `start` seconds.
/// `video_index` is the stream to transcode (by index, so cover art is never
/// picked); without it the first video stream is used.
fn transcode_args(
    url: &str,
    start: f64,
    audio_only: bool,
    video_index: Option<u32>,
    enc: &Encoder,
) -> Vec<OsString> {
    let os = |s: &str| OsString::from(s);
    let mut a: Vec<OsString> = ["-hide_banner", "-nostdin", "-v", "error", "-nostats"]
        .map(os)
        .to_vec();
    if !audio_only {
        a.extend(enc.device_args.iter().cloned());
    }
    a.extend(input_guards().map(os));
    if start > 0.0 {
        a.push(os("-ss"));
        a.push(format!("{start:.3}").into());
    }
    a.extend([os("-i"), os(url), os("-sn"), os("-dn")]);
    if audio_only {
        a.extend(["-vn", "-map", "0:a:0"].map(os));
    } else {
        // Even dimensions, at most MAX_HEIGHT tall.
        let vf = format!(
            "scale=-2:'min({MAX_HEIGHT},trunc(ih/2)*2)'{}",
            enc.filter_tail
        );
        a.push(os("-map"));
        match video_index {
            Some(i) => a.push(format!("0:{i}").into()),
            None => a.push(os("0:v:0")),
        }
        a.extend(["-map", "0:a:0?", "-vf"].map(os));
        a.push(vf.into());
        a.extend(enc.codec_args.iter().cloned());
        // A keyframe (so a fragment) about every two seconds.
        a.extend(["-force_key_frames", "expr:gte(t,n_forced*2)"].map(os));
    }
    a.extend(["-c:a", "aac", "-b:a", "160k", "-ac", "2"].map(os));
    a.extend(["-max_muxing_queue_size", "1024"].map(os));
    a.extend(["-movflags", "frag_keyframe+empty_moov+default_base_moof"].map(os));
    if audio_only {
        // Audio has no keyframes to cut fragments at.
        a.extend(["-frag_duration", "2000000"].map(os));
    }
    a.extend(["-f", "mp4", "pipe:1"].map(os));
    a
}

pub(super) struct Attempt {
    pub(super) process: Supervised,
    pub(super) stdout: ChildStdout,
    /// Everything read up to and including the start of the first fragment.
    pub(super) first: Bytes,
}

pub(super) enum AttemptError {
    /// ffmpeg exited (or closed its output) before the first fragment.
    NoOutput(String),
    /// No first fragment within the time allowed.
    Timeout(Duration),
    /// ffmpeg couldn't be started.
    Spawn(ToolError),
}

/// Whether `buf` (the start of a fragmented MP4) already holds the start of
/// the first `moof` box: the init segment is out and media is flowing.
fn first_fragment_seen(buf: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let size =
            u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as usize;
        if &buf[pos + 4..pos + 8] == b"moof" {
            return true;
        }
        if size < 8 {
            // 0 (to the end) or 1 (64-bit size): not what ffmpeg writes for
            // the init segment.
            return false;
        }
        pos += size;
    }
    false
}

/// Output kept in memory while waiting for the first fragment; past this,
/// the stream counts as started.
const MAX_PREFIX: usize = 16 * 1024 * 1024;

/// Starts ffmpeg and waits for the first fragment. Success means the init
/// segment and the start of a `moof` arrived, so what the client receives
/// is a stream that has really begun; ffmpeg dying after only the init
/// segment (a hardware encoder that fails to open) is a failure like any
/// other.
pub(super) async fn start_attempt(
    ffmpeg: &Tool,
    args: &[OsString],
    first_timeout: Duration,
) -> Result<Attempt, AttemptError> {
    let mut cmd = process::command(&ffmpeg.program);
    cmd.args(args);
    // No timeout (the stream runs as long as the client watches) and no
    // address-space limit.
    let limits = Limits {
        low_priority: true,
        ..Limits::default()
    };
    let mut process = process::spawn(cmd, &limits).map_err(AttemptError::Spawn)?;
    let child = process.child_mut();
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| AttemptError::NoOutput("no stdout".into()))?;
    let stderr = child.stderr.take();
    let deadline = tokio::time::Instant::now() + first_timeout;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = tokio::time::timeout_at(deadline, stdout.read(&mut chunk)).await;
        match read {
            Ok(Ok(n)) if n > 0 => {
                buf.extend_from_slice(&chunk[..n]);
                if first_fragment_seen(&buf) || buf.len() >= MAX_PREFIX {
                    break;
                }
            }
            Ok(_) => {
                let why = match stderr {
                    Some(e) => tokio::time::timeout(Duration::from_secs(2), read_tail(e))
                        .await
                        .unwrap_or_default(),
                    None => String::new(),
                };
                return Err(AttemptError::NoOutput(why));
            }
            Err(_) => return Err(AttemptError::Timeout(first_timeout)),
        }
    }
    if let Some(stderr) = stderr {
        // Keep the pipe drained, or ffmpeg stalls on a full buffer.
        tokio::spawn(async move {
            let tail = read_tail(stderr).await;
            if !tail.is_empty() {
                tracing::debug!("ffmpeg: {tail}");
            }
        });
    }
    Ok(Attempt {
        process,
        stdout,
        first: Bytes::from(buf),
    })
}

/// Reads stderr to the end, keeping the last 4 KiB.
async fn read_tail(mut err: tokio::process::ChildStderr) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = err.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 8192 {
            buf.drain(..buf.len() - 4096);
        }
    }
    String::from_utf8_lossy(&buf).trim().to_string()
}

/// How the hardware encoder has been doing, per ffmpeg and device (so one
/// broken driver doesn't cost every transcode a failed first try).
#[derive(Default)]
struct HwHealth {
    consecutive_failures: u32,
    /// First-fragment timeouts since the last success (see [`hw_timed_out`]).
    slow_starts: u32,
    given_up: bool,
    last_failure: Option<Instant>,
}

static HW_HEALTH: LazyLock<Mutex<HashMap<String, HwHealth>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn hw_key(ffmpeg: &Tool, device: Option<&Path>) -> String {
    format!(
        "{}|{}",
        ffmpeg.program.display(),
        device.map(|d| d.display().to_string()).unwrap_or_default()
    )
}

pub(super) fn hw_usable(key: &str) -> bool {
    !HW_HEALTH
        .lock()
        .expect("hardware health poisoned")
        .get(key)
        .is_some_and(|h| h.given_up)
}

/// How long after its last failure a hardware encoder that hasn't been given
/// up on is tried again for a new HLS playlist.
const HW_RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// Whether a new HLS playlist should use the hardware encoder: it isn't given
/// up on, and it either has no failure since its last success or its last
/// failure is [`HW_RETRY_AFTER`] old (a failed run can't be swapped for
/// software halfway, since the player already holds a matching init, so the
/// choice is made when the playlist is).
pub(super) fn hw_ready(key: &str) -> bool {
    hw_ready_after(key, HW_RETRY_AFTER)
}

fn hw_ready_after(key: &str, quiet: Duration) -> bool {
    !HW_HEALTH
        .lock()
        .expect("hardware health poisoned")
        .get(key)
        .is_some_and(|h| {
            h.given_up
                || (h.consecutive_failures > 0
                    && h.last_failure.is_none_or(|at| at.elapsed() < quiet))
        })
}

/// Stderr of an ffmpeg that died before its first fragment: whether the
/// hardware encoder is to blame (as opposed to the source or the seek, which
/// would fail in software too). Hardware and driver messages count, and so
/// does something unrecognized; a source or seek problem doesn't, and neither
/// does silence (a process killed for its memory leaves none, and says
/// nothing about the encoder). URLs are left out before looking: the source
/// URL carries a random token that could spell anything.
pub(super) fn hw_fault_in(stderr: &str) -> bool {
    const HARDWARE: &[&str] = &[
        "libva",
        "vaapi",
        "qsv",
        "mfx",
        "vpl",
        "hwupload",
        "hwaccel",
        "hw_device",
        "hw device",
        "device creation failed",
        "/dev/dri",
        "hardware",
    ];
    const SOURCE: &[&str] = &[
        "error opening input",
        "invalid data found",
        "server returned",
        "end of file",
        "output file is empty",
        "nothing was encoded",
        "no such file",
        "connection refused",
        "connection reset",
        "input/output error",
        "i/o error",
        "timed out",
        "premature",
        "moov atom not found",
        "could not find codec parameters",
        "matches no streams",
        "stream map",
        "protocol not found",
        "demuxer",
    ];
    let text = stderr
        .split_whitespace()
        .filter(|word| !word.contains("://"))
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if text.is_empty() {
        return false;
    }
    HARDWARE.iter().any(|w| text.contains(w)) || !SOURCE.iter().any(|w| text.contains(w))
}

/// A hardware encoder that wrote nothing within its first-fragment limit. A
/// slow source or a busy machine looks the same as a hung driver, so only the
/// second one in a row (no success in between) counts as a failure: returns
/// whether this one does, and the caller then calls [`hw_failed`].
pub(super) fn hw_timed_out(key: &str) -> bool {
    let mut map = HW_HEALTH.lock().expect("hardware health poisoned");
    let h = map.entry(key.to_string()).or_default();
    h.slow_starts += 1;
    if h.slow_starts >= 2 {
        h.slow_starts = 0;
        true
    } else {
        false
    }
}

pub(super) fn hw_succeeded(key: &str) {
    if let Some(h) = HW_HEALTH
        .lock()
        .expect("hardware health poisoned")
        .get_mut(key)
    {
        h.consecutive_failures = 0;
        h.slow_starts = 0;
    }
}

/// Counts a failed hardware transcode; after [`HW_MAX_FAILURES`] in a row
/// hardware is off for the rest of the process (logged once).
pub(super) fn hw_failed(key: &str) {
    let mut map = HW_HEALTH.lock().expect("hardware health poisoned");
    let h = map.entry(key.to_string()).or_default();
    h.consecutive_failures += 1;
    h.last_failure = Some(Instant::now());
    if h.consecutive_failures >= HW_MAX_FAILURES && !h.given_up {
        h.given_up = true;
        tracing::warn!(
            "hardware video encoding failed {HW_MAX_FAILURES} times in a row; \
             using software encoding until the hub restarts"
        );
    }
}

/// A transcode slot, waiting up to `wait` for one, else `rate_limited`. While
/// waiting it stops an HLS run that is only parked (nobody has asked it for
/// anything for a few seconds), which would otherwise hold its slot for up to
/// a minute.
pub(super) async fn acquire_slot(
    state: &Shared,
    wait: Duration,
) -> ApiResult<OwnedSemaphorePermit> {
    let slots = &state.previews.transcode_slots;
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Ok(p) = slots.clone().try_acquire_owned() {
            return Ok(p);
        }
        if state.previews.hls.release_idle_slot().await
            && let Ok(p) = slots.clone().try_acquire_owned()
        {
            return Ok(p);
        }
        let slice = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_secs(1));
        if slice.is_zero() {
            let mut e = ApiErr::new(
                ErrorCode::RateLimited,
                "the hub is already transcoding as much as it's allowed to; try again in a moment",
            );
            e.0.retry_after_ms = Some(SLOT_RETRY_AFTER_MS);
            return Err(e);
        }
        if let Ok(Ok(p)) = tokio::time::timeout(slice, slots.clone().acquire_owned()).await {
            return Ok(p);
        }
    }
}

/// Starts transcoding `entry` to H.264/AAC fragmented MP4 from `start_secs`
/// (an input seek, so the output starts at time 0).
///
/// Waits up to three seconds for a transcode slot, else `rate_limited`. A
/// `start_secs` at or past the end of the file (when its duration is known)
/// is `range_not_satisfiable` (416). Hardware encoding that fails to
/// produce its first fragment (exits, or takes over ten seconds) is retried
/// once in software; after three such failures in a row, hardware is not
/// tried again until the hub restarts.
pub async fn transcode(
    state: &Shared,
    tools: &Tools,
    node_id: &str,
    entry: &FileEntry,
    start_secs: f64,
) -> ApiResult<TranscodeStream> {
    transcode_with_idle(
        state,
        tools,
        node_id,
        entry,
        start_secs,
        CLIENT_IDLE_TIMEOUT,
    )
    .await
}

/// [`transcode`] with its own limit for how long a client may leave the body
/// unread (tests use a short one).
#[doc(hidden)]
pub async fn transcode_with_idle(
    state: &Shared,
    tools: &Tools,
    node_id: &str,
    entry: &FileEntry,
    start_secs: f64,
    client_idle: Duration,
) -> ApiResult<TranscodeStream> {
    reject_dir(entry)?;
    let cfg = &state.previews.config;
    let ffmpeg = tools
        .video
        .ffmpeg
        .as_ref()
        .ok_or_else(|| ToolError::Missing("ffmpeg".into()))?;

    let permit = acquire_slot(state, SLOT_WAIT).await?;
    let lease = state.previews.source.lease(state, node_id, entry).await?;

    // Audio files get audio/mp4 without a video track. Look at the streams
    // when ffprobe is there; else go by the name.
    let (audio_only, video_index) = match &tools.video.ffprobe {
        Some(ffprobe) => {
            let probed = probe_url(cfg, ffprobe, &lease.url).await?;
            if start_secs > 0.0
                && let Some(ms) = probed.duration_ms
                && start_secs * 1000.0 >= ms as f64
            {
                return Err(ApiErr::new(
                    ErrorCode::RangeNotSatisfiable,
                    "start is at or past the end of this file",
                ));
            }
            let video = probed.video();
            (video.is_none(), video.map(|v| v.index))
        }
        None => (kind::classify(&entry.name) == PreviewKind::Audio, None),
    };

    let hw = tools.video.hw_accel;
    let device = tools.video.hw_device.as_deref();
    let health_key = hw_key(ffmpeg, device);
    let mut plan = Vec::new();
    if hw != HwAccel::None && !audio_only && hw_usable(&health_key) {
        plan.push((hw, device, HW_FIRST_FRAGMENT_TIMEOUT));
    }
    plan.push((HwAccel::None, None, FIRST_FRAGMENT_TIMEOUT));
    let skipped_hardware = hw != HwAccel::None && !audio_only && plan.len() == 1;
    if skipped_hardware {
        tracing::info!(
            "transcoding {}: {}",
            entry.path,
            software_fallback(hw, "is switched off after recent failures")
        );
    }
    let mut last_why = String::new();
    for (n, (hw, device, first_timeout)) in plan.into_iter().enumerate() {
        let enc = encoder(hw, device);
        let args = transcode_args(&lease.url, start_secs, audio_only, video_index, &enc);
        let hardware = hw != HwAccel::None;
        // A software attempt that follows a failed hardware one has already
        // been announced by the fallback line.
        let after_fallback = skipped_hardware || n > 0;
        match start_attempt(ffmpeg, &args, first_timeout).await {
            Ok(a) => {
                if hardware {
                    hw_succeeded(&health_key);
                }
                if !after_fallback {
                    tracing::info!(
                        "transcoding {}: encoder {}",
                        entry.path,
                        encoder_label(hw, audio_only)
                    );
                }
                let running = Arc::new(Mutex::new(Some(Running {
                    _process: a.process,
                    _permit: permit,
                    _lease: lease,
                })));
                let pulse = Arc::new(Pulse::new());
                let watchdog = spawn_watchdog(running.clone(), pulse.clone(), client_idle);
                return Ok(TranscodeStream {
                    running,
                    pulse,
                    watchdog,
                    first: Some(a.first),
                    reader: ReaderStream::with_capacity(a.stdout, 64 * 1024),
                    audio: audio_only,
                });
            }
            Err(AttemptError::NoOutput(why)) => {
                tracing::warn!("ffmpeg ({hw:?}) produced no output: {why}");
                last_why = why;
                if hardware {
                    hw_failed(&health_key);
                    tracing::info!(
                        "transcoding {}: {}",
                        entry.path,
                        software_fallback(hw, "produced no output")
                    );
                }
            }
            Err(AttemptError::Timeout(after)) if hardware => {
                tracing::warn!("ffmpeg ({hw:?}) produced nothing in {} s", after.as_secs());
                last_why = "timed out".into();
                hw_failed(&health_key);
                tracing::info!(
                    "transcoding {}: {}",
                    entry.path,
                    software_fallback(hw, "timed out")
                );
            }
            Err(AttemptError::Timeout(after)) => {
                return Err(ToolError::Timeout {
                    tool: "ffmpeg".into(),
                    secs: after.as_secs(),
                }
                .into());
            }
            Err(AttemptError::Spawn(e)) => return Err(e.into()),
        }
    }
    tracing::warn!("transcoding {} failed: {last_why}", entry.path);
    Err(ApiErr::new(ErrorCode::Io, "couldn't transcode this file"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(name: &str, c: Option<&str>, v: Option<&str>, a: Option<&str>) -> bool {
        direct_play(
            name,
            &Streams {
                container: c,
                video: v,
                pix_fmt: None,
                audio: a,
            },
        )
    }

    #[test]
    fn direct_play_rule() {
        let mp4 = Some("mov,mp4,m4a,3gp,3g2,mj2");
        assert!(play("a.mp4", mp4, Some("h264"), Some("aac")));
        assert!(play("a.mp4", mp4, Some("av1"), None));
        assert!(!play("a.mp4", mp4, Some("hevc"), Some("aac")));
        assert!(!play("a.mov", mp4, Some("prores"), Some("pcm_s16le")));
        assert!(!play("a.mp4", mp4, Some("h264"), Some("ac3")));
        // Matroska and WebM share an ffprobe name; only .webm is direct.
        let mkv = Some("matroska,webm");
        assert!(play("a.webm", mkv, Some("vp9"), Some("opus")));
        assert!(!play("a.mkv", mkv, Some("h264"), Some("aac")));
        assert!(!play("a.mkv", mkv, Some("vp9"), Some("opus")));
        assert!(!play("a.avi", Some("avi"), Some("h264"), Some("mp3")));
        assert!(!play("a.ts", Some("mpegts"), Some("h264"), Some("aac")));
        // Audio.
        assert!(play("a.mp3", Some("mp3"), None, Some("mp3")));
        assert!(play("a.flac", Some("flac"), None, Some("flac")));
        assert!(play("a.wav", Some("wav"), None, Some("pcm_s16le")));
        assert!(!play("a.aiff", Some("aiff"), None, Some("pcm_s16be")));
        assert!(play("a.ogg", Some("ogg"), None, Some("vorbis")));
        assert!(!play("a.ogv", Some("ogg"), Some("theora"), Some("vorbis")));
        assert!(!play("a.bin", None, None, None));
    }

    #[test]
    fn direct_play_wants_8_bit_420_when_the_pixel_format_is_known() {
        let mp4 = Some("mov,mp4,m4a,3gp,3g2,mj2");
        let with = |pix: Option<&str>| {
            direct_play(
                "a.mp4",
                &Streams {
                    container: mp4,
                    video: Some("h264"),
                    pix_fmt: pix,
                    audio: Some("aac"),
                },
            )
        };
        assert!(with(None));
        assert!(with(Some("yuv420p")));
        assert!(with(Some("yuvj420p")));
        assert!(!with(Some("yuv420p10le")));
        assert!(!with(Some("yuv444p")));
        assert!(!with(Some("yuv422p")));
    }

    #[test]
    fn poster_position() {
        assert_eq!(poster_seconds(None), 1.0);
        assert_eq!(poster_seconds(Some(60_000)), 6.0);
        assert_eq!(poster_seconds(Some(5_000)), 1.0);
        assert!((poster_seconds(Some(500)) - 0.4).abs() < 1e-9);
        assert_eq!(poster_seconds(Some(0)), 0.0);
    }

    #[test]
    fn parses_ffprobe_json() {
        let json = br#"{"streams":[
            {"index":0,"codec_type":"audio","codec_name":"mp3"},
            {"index":1,"codec_type":"video","codec_name":"mjpeg","width":300,"height":300,
             "disposition":{"attached_pic":1}}],
          "format":{"format_name":"mp3","duration":"12.5"}}"#;
        let p = parse_probe(json).unwrap();
        assert_eq!(p.duration_ms, Some(12_500));
        assert!(p.video().is_none());
        assert_eq!(p.cover().unwrap().index, 1);
        let info = media_info("song.mp3", &p, true);
        assert!(info.direct_play);
        assert_eq!(info.audio_codec.as_deref(), Some("mp3"));
        assert_eq!(info.video_codec, None);
        assert_eq!((info.width, info.height), (None, None));
        assert!(parse_probe(b"nope").is_none());
    }

    #[test]
    fn rotation_swaps_the_reported_size_and_pixel_format_gates_direct_play() {
        // A phone video: stored 1920x1080, displayed turned (display matrix).
        let json = br#"{"streams":[
            {"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
             "pix_fmt":"yuv420p","side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]},
            {"index":1,"codec_type":"audio","codec_name":"aac"}],
          "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"5.0"}}"#;
        let info = media_info("v.mp4", &parse_probe(json).unwrap(), true);
        assert_eq!((info.width, info.height), (Some(1080), Some(1920)));
        assert!(info.direct_play);

        // The older `rotate` tag, a half turn (no swap), and 10-bit video.
        let json = br#"{"streams":[
            {"index":0,"codec_type":"video","codec_name":"h264","width":640,"height":360,
             "pix_fmt":"yuv420p10le","tags":{"rotate":"180"}}],
          "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"5.0"}}"#;
        let info = media_info("v.mp4", &parse_probe(json).unwrap(), true);
        assert_eq!((info.width, info.height), (Some(640), Some(360)));
        assert!(!info.direct_play, "10-bit video isn't direct play");
        let json = br#"{"streams":[
            {"index":0,"codec_type":"video","codec_name":"h264","width":640,"height":360,
             "tags":{"rotate":"90"}}],"format":{"format_name":"mp4"}}"#;
        let info = media_info("v.mp4", &parse_probe(json).unwrap(), true);
        assert_eq!((info.width, info.height), (Some(360), Some(640)));
    }

    #[test]
    fn playlist_and_network_formats_are_blocked() {
        let probed = |name: &str| Probed {
            format_name: Some(name.into()),
            ..Probed::default()
        };
        for blocked in [
            "hls",
            "applehttp",
            "dash",
            "sdp",
            "rtp",
            "rtsp",
            "concat",
            "ffconcat",
        ] {
            assert!(probed(blocked).blocked_format(), "{blocked}");
        }
        assert!(probed("mov,mp4,hls").blocked_format());
        for fine in ["mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm", "mp3", "avi"] {
            assert!(!probed(fine).blocked_format(), "{fine}");
        }
        assert!(!Probed::default().blocked_format());
        // Everything real files need is on the demuxer list.
        for demuxer in [
            "mov", "matroska", "webm", "avi", "mp3", "flac", "ogg", "wav",
        ] {
            assert!(DEMUXERS.split(',').any(|d| d == demuxer), "{demuxer}");
        }
        for banned in ["hls", "dash", "sdp", "concat", "rtsp", "rtp", "image2"] {
            assert!(!DEMUXERS.split(',').any(|d| d == banned), "{banned}");
        }
    }

    #[test]
    fn versions() {
        assert_eq!(
            tool_version("ffmpeg version 8.0.1-3ubuntu2 Copyright (c) 2000-2025").as_deref(),
            Some("8.0.1-3ubuntu2")
        );
    }

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn transcode_command_lines() {
        let sw = encoder(HwAccel::None, None);
        let a = strings(transcode_args("http://x/y", 12.5, false, Some(2), &sw));
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        // The seek comes before the input, and so do the guards.
        assert!(pos("-ss") < pos("-i"));
        assert!(pos("-protocol_whitelist") < pos("-i"));
        assert_eq!(a[pos("-protocol_whitelist") + 1], "http,tcp");
        assert!(pos("-format_whitelist") < pos("-i"));
        assert!(pos("-max_alloc") < pos("-i"));
        // The video stream is mapped by index.
        assert_eq!(a[pos("-map") + 1], "0:2");
        assert!(a.contains(&"libx264".to_string()));
        assert!(a.contains(&"frag_keyframe+empty_moov+default_base_moof".to_string()));
        let hw = encoder(HwAccel::Vaapi, Some(Path::new("/dev/dri/renderD128")));
        let a = strings(transcode_args("http://x/y", 0.0, false, None, &hw));
        assert!(!a.contains(&"-ss".to_string()));
        assert!(a.contains(&"0:v:0".to_string()));
        assert!(a.contains(&"h264_vaapi".to_string()));
        assert!(a.iter().any(|x| x.ends_with("format=nv12,hwupload")));
        let audio = strings(transcode_args("http://x/y", 0.0, true, None, &hw));
        assert!(audio.contains(&"-vn".to_string()));
        assert!(!audio.contains(&"h264_vaapi".to_string()));
    }

    #[test]
    fn encoder_labels_name_the_encoder_and_its_kind() {
        assert_eq!(
            encoder_label(HwAccel::Vaapi, false),
            "h264_vaapi (hardware)"
        );
        assert_eq!(encoder_label(HwAccel::Qsv, false), "h264_qsv (hardware)");
        assert_eq!(encoder_label(HwAccel::None, false), "libx264 (software)");
        // Audio files never use the video encoder, whatever is configured.
        assert_eq!(encoder_label(HwAccel::Vaapi, true), "aac (audio only)");
        // The names are the ones the command line uses.
        for hw in [HwAccel::Vaapi, HwAccel::Qsv, HwAccel::None] {
            let args = strings(transcode_args(
                "http://x/y",
                0.0,
                false,
                None,
                &encoder(hw, Some(Path::new("/dev/dri/renderD128"))),
            ));
            assert!(args.contains(&encoder_name(hw).to_string()));
        }
    }

    #[test]
    fn the_fallback_line_names_the_failed_and_the_used_encoder() {
        assert_eq!(
            software_fallback(HwAccel::Vaapi, "produced no output"),
            "hardware video encoding (h264_vaapi) produced no output; using libx264 (software)"
        );
        assert!(software_fallback(HwAccel::Qsv, "timed out").contains("h264_qsv"));
    }

    #[test]
    fn the_first_fragment_is_the_first_moof() {
        let ftyp = [0, 0, 0, 8, b'f', b't', b'y', b'p'];
        let moov = [0, 0, 0, 12, b'm', b'o', b'o', b'v', 1, 2, 3, 4];
        let moof = [0, 0, 0, 16, b'm', b'o', b'o', b'f'];
        let join = |parts: &[&[u8]]| parts.concat();
        assert!(!first_fragment_seen(&[]));
        assert!(!first_fragment_seen(&ftyp));
        assert!(!first_fragment_seen(&join(&[&ftyp, &moov])));
        // Only the header of the moof is needed.
        assert!(first_fragment_seen(&join(&[&ftyp, &moov, &moof])));
        // A box header cut in the middle isn't enough.
        assert!(!first_fragment_seen(&join(&[&ftyp, &moov, &moof[..6]])));
    }

    #[test]
    fn hardware_is_given_up_after_three_failures_in_a_row() {
        let key = "unit-test-ffmpeg|/dev/dri/renderD999";
        assert!(hw_usable(key));
        hw_failed(key);
        hw_failed(key);
        hw_succeeded(key);
        hw_failed(key);
        hw_failed(key);
        assert!(hw_usable(key), "a success in between resets the count");
        hw_failed(key);
        assert!(!hw_usable(key));
    }

    #[test]
    fn hardware_is_retried_after_a_quiet_spell() {
        let key = "unit-test-ffmpeg|/dev/dri/renderD998";
        assert!(hw_ready(key));
        hw_failed(key);
        // A fresh failure: software for new playlists, hardware still usable.
        assert!(!hw_ready(key));
        assert!(hw_usable(key));
        // Once the failure is old enough, hardware is tried again.
        assert!(hw_ready_after(key, Duration::ZERO));
        hw_succeeded(key);
        assert!(hw_ready(key));
        // Given up is for good, however old the failure is.
        for _ in 0..HW_MAX_FAILURES {
            hw_failed(key);
        }
        assert!(!hw_ready_after(key, Duration::ZERO));
    }

    #[test]
    fn only_the_encoders_faults_count_against_hardware() {
        for hw in [
            "Failed to initialise VAAPI connection: -1 (unknown libva error).",
            "[h264_qsv @ 0x1] Error initializing an MFX session",
            "Cannot open /dev/dri/renderD128: Permission denied",
            "Impossible to convert between the formats supported by the filter 'hwupload'",
            "[AVHWDeviceContext @ 0x1] Device creation failed: -22.",
            "Error creating a MFX/VPL session",
            "Something nobody has seen before",
        ] {
            assert!(hw_fault_in(hw), "{hw:?}");
        }
        for source in [
            "http://127.0.0.1/x: Server returned 404 Not Found\nError opening input file",
            "Invalid data found when processing input",
            "Output file is empty, nothing was encoded",
            "moov atom not found",
            "Stream map '0:7' matches no streams.",
            "Connection reset by peer",
            "Error during demuxing: Input/output error",
            "Error reading packet: I/O error",
            "Connection timed out",
            "Premature end of stream",
            // Silence: an OOM kill or a SIGKILL, not the encoder.
            "",
            "  \n ",
            // The source URL's token isn't a message about hardware.
            "http://127.0.0.1:4000/lease/va-qsv-vaapi-libva-mfx: Connection reset by peer",
            "[http @ 0x1] https://x/hwupload/dev/dri?t=vaapi\nI/O error",
        ] {
            assert!(!hw_fault_in(source), "{source:?}");
        }
        // A message from the encoder next to a URL still counts.
        assert!(hw_fault_in(
            "http://127.0.0.1/x opened\nFailed to initialise VAAPI connection"
        ));
    }

    #[test]
    fn one_slow_start_isnt_a_hardware_failure() {
        let key = "unit-test-ffmpeg|/dev/dri/renderD997";
        assert!(!hw_timed_out(key), "the first could be a slow source");
        assert!(hw_timed_out(key), "the second in a row isn't an accident");
        // The count starts over, and a success in between clears it.
        assert!(!hw_timed_out(key));
        hw_succeeded(key);
        assert!(!hw_timed_out(key));
        assert!(hw_timed_out(key));
    }

    #[test]
    fn frame_rates() {
        assert_eq!(parse_rate("25/1"), Some(25.0));
        assert_eq!(parse_rate("30"), Some(30.0));
        assert!((parse_rate("24000/1001").unwrap() - 23.976).abs() < 0.001);
        for bad in ["0/0", "0/1", "x", "", "1/0", "5000/1", "1/100"] {
            assert_eq!(parse_rate(bad), None, "{bad:?}");
        }
        let p = parse_probe(
            br#"{"format":{"duration":"3.0"},"streams":[
            {"index":0,"codec_type":"video","avg_frame_rate":"0/0","r_frame_rate":"12/1"},
            {"index":1,"codec_type":"video","avg_frame_rate":"2/1","r_frame_rate":"12/1"}]}"#,
        )
        .unwrap();
        assert_eq!(p.streams[0].frame_rate, Some(12.0));
        assert_eq!(p.streams[1].frame_rate, Some(2.0));
    }

    #[tokio::test]
    async fn the_idle_clock_runs_only_while_the_client_is_the_one_not_reading() {
        let pulse = Pulse::new();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(pulse.client_idle() >= Duration::from_millis(50));
        // Waiting for ffmpeg isn't the client's fault.
        pulse.waiting_on_ffmpeg.store(true, Ordering::Relaxed);
        assert_eq!(pulse.client_idle(), Duration::ZERO);
        pulse.waiting_on_ffmpeg.store(false, Ordering::Relaxed);
        pulse.touch();
        assert!(pulse.client_idle() < Duration::from_millis(50));
    }
}
