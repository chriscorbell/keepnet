//! Video, audio, PDF and Office previews against a real agent, with the real
//! tools: ffmpeg/ffprobe, pdfium (through the `preview-worker` subprocess) and
//! LibreOffice.
//!
//! A test whose tool isn't installed skips with a message, unless
//! `KEEPNET_REQUIRE_TOOLS=1` (the container run in `scripts/check-previews.sh`
//! sets it), which turns the skip into a failure. pdfium comes from
//! `KEEPNET_PDFIUM_LIB` or the usual library paths.

mod common;

use common::{Hub, error_code, join_within, within};
use keepnet_agent::JoinOptions;
use keepnet_hub::Config;
use keepnet_hub::preview::cache::{CacheKey, Lookup, Variant};
use keepnet_hub::preview::tools::Tools;
use keepnet_hub::preview::{pdf, video};
use keepnet_proto::api::{CreateJoinTokenRequest, HwAccel, JoinTokenResponse, NodeList};
use keepnet_proto::{ErrorCode, FileEntry, routes};
use reqwest::Method;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

// --- harness -------------------------------------------------------------

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/previews")
}

fn require_tools() -> bool {
    std::env::var("KEEPNET_REQUIRE_TOOLS").as_deref() == Ok("1")
}

/// Call when a tool is missing: fails under `KEEPNET_REQUIRE_TOOLS=1`,
/// else prints why the test is skipped (and returns true).
fn skip(what: &str) -> bool {
    assert!(
        !require_tools(),
        "KEEPNET_REQUIRE_TOOLS=1, but {what} is not available"
    );
    eprintln!("skipping: {what} is not available");
    true
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join(program))
        .find(|p| p.is_file())
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Agent {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

struct Env {
    hub: Hub,
    cookie: String,
    node_id: String,
    agent: Agent,
    work: tempfile::TempDir,
}

async fn setup_with(configure: impl FnOnce(&mut Config)) -> Env {
    let hub = Hub::start_with(|c| {
        c.previews.worker_exe = Some(env!("CARGO_BIN_EXE_keepnet-hub").into());
        if let Some(lib) = std::env::var_os("KEEPNET_PDFIUM_LIB") {
            c.previews.pdfium_lib = Some(lib.into());
        }
        configure(c);
    })
    .await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();

    let token: JoinTokenResponse = hub
        .create_token(
            &cookie,
            &CreateJoinTokenRequest {
                node_name: Some("node-a".into()),
                reenroll_node_id: None,
            },
        )
        .await
        .json()
        .await
        .unwrap();
    let config = work.path().join("node-a.toml");
    within(
        30,
        "the agent to join",
        keepnet_agent::join(
            &hub.base,
            &token.token,
            &config,
            JoinOptions {
                allow_insecure_http: true,
                ca_cert: None,
            },
        ),
    )
    .await
    .expect("agent joins");
    // These tests don't use the index: keep the agent from walking this
    // machine's disk.
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[index]\nenabled = false\n");
    std::fs::write(&config, text).unwrap();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { keepnet_agent::run(&config, shutdown).await }
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let node_id = loop {
        let list: NodeList = hub.get(routes::NODES, &cookie).await.json().await.unwrap();
        if let Some(n) = list.nodes.iter().find(|n| n.name == "node-a" && n.online) {
            break n.id.clone();
        }
        assert!(Instant::now() < deadline, "node-a never came online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    Env {
        hub,
        cookie,
        node_id,
        agent: Agent { shutdown, task },
        work,
    }
}

async fn setup() -> Env {
    setup_with(|_| {}).await
}

impl Env {
    /// A fixture's wire path (the agent serves the whole file system).
    fn path(&self, rel: &str) -> String {
        fixtures().join(rel).to_str().unwrap().to_string()
    }

    async fn entry(&self, rel: &str) -> FileEntry {
        let path = self.path(rel);
        let stat = self.hub.hub.state().agents.stat(&self.node_id, &path);
        within(30, &format!("the agent to stat {rel}"), stat)
            .await
            .unwrap_or_else(|e| panic!("stat {rel}: {e}"))
    }

    fn url(&self, route: &str, rel: &str) -> String {
        let encoded: Vec<String> = keepnet_proto::path::segments(&self.path(rel))
            .map(|s| {
                percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC)
                    .to_string()
            })
            .collect();
        format!("/api/v1/nodes/node-a/{route}/{}", encoded.join("/"))
    }

    async fn tools(&self) -> std::sync::Arc<Tools> {
        let tools = self.hub.hub.state().previews.tools();
        within(60, "preview tool detection", tools).await
    }

    async fn get(&self, route: &str, rel: &str, query: &str) -> reqwest::Response {
        let url = format!("{}{query}", self.url(route, rel));
        self.hub.get(&url, &self.cookie).await
    }

    async fn finish(self) {
        self.agent.shutdown.cancel();
        join_within(30, "the agent to stop", self.agent.task).await;
        self.hub.shutdown().await;
    }
}

/// The ffmpeg tools, or None (after skipping) when ffmpeg or ffprobe is
/// missing.
async fn video_tools(env: &Env) -> Option<std::sync::Arc<Tools>> {
    let tools = env.tools().await;
    if tools.video.ffmpeg.is_none() || tools.video.ffprobe.is_none() {
        skip("ffmpeg/ffprobe");
        return None;
    }
    Some(tools)
}

/// `ffprobe -show_format -show_streams` of a local file, as JSON.
fn ffprobe_file(tools: &Tools, file: &Path) -> serde_json::Value {
    let out = Command::new(&tools.video.ffprobe.as_ref().unwrap().program)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffprobe: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn streams_of<'a>(probe: &'a serde_json::Value, kind: &str) -> Vec<&'a serde_json::Value> {
    probe["streams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["codec_type"] == kind)
        .collect()
}

fn duration_of(probe: &serde_json::Value) -> f64 {
    probe["format"]["duration"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// Is `needle` somewhere in `hay`?
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Width and height from a JPEG's start-of-frame marker.
fn jpeg_size(data: &[u8]) -> (u32, u32) {
    assert_eq!(&data[..2], &[0xFF, 0xD8], "not a JPEG");
    let mut i = 2;
    while i + 9 < data.len() {
        assert_eq!(data[i], 0xFF, "bad marker at {i}");
        let marker = data[i + 1];
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC2) {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return (w, h);
        }
        i += 2 + len;
    }
    panic!("no frame header in the JPEG");
}

/// Is the process running (and not a zombie waiting to be reaped)?
#[cfg(target_os = "linux")]
fn running(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            .is_some_and(|state| state != 'Z'),
        Err(_) => false,
    }
}

// --- detection --------------------------------------------------------------

#[tokio::test]
async fn detection_finds_ffmpeg_and_treats_hardware_as_optional() {
    use keepnet_hub::preview::PreviewConfig;
    let (found, statuses) = video::detect(&PreviewConfig::default()).await;
    if found.ffmpeg.is_none() || found.ffprobe.is_none() {
        skip("ffmpeg/ffprobe");
        return;
    }
    assert!(statuses.iter().all(|s| s.available));
    assert_eq!(statuses[0].name, "ffmpeg");
    assert!(statuses[0].version.is_some());
    assert_eq!(statuses[1].name, "ffprobe");
    assert!(
        found.webp_encoder || !require_tools(),
        "libwebp is expected in the tools image"
    );
    eprintln!(
        "hardware encoding here: {:?} on {:?}",
        found.hw_accel, found.hw_device
    );
    assert_eq!(found.hw_accel != HwAccel::None, found.hw_device.is_some());

    // Software only when asked to, and when there is no such device.
    for (accel, device) in [("none", None), ("vaapi", Some("/nonexistent/renderD999"))] {
        let cfg = PreviewConfig {
            hw_accel: accel.into(),
            vaapi_device: device.map(PathBuf::from),
            ..PreviewConfig::default()
        };
        let (found, _) = video::detect(&cfg).await;
        assert_eq!(found.hw_accel, HwAccel::None, "hw_accel={accel}");
        assert!(found.hw_device.is_none());
    }

    // A tool that isn't there is reported, not an error.
    let cfg = PreviewConfig {
        ffmpeg: "/nonexistent/ffmpeg".into(),
        ffprobe: "/nonexistent/ffprobe".into(),
        ..PreviewConfig::default()
    };
    let (found, statuses) = video::detect(&cfg).await;
    assert!(found.ffmpeg.is_none() && found.ffprobe.is_none());
    assert!(statuses.iter().all(|s| !s.available && s.detail.is_some()));
}

// --- probing and posters ----------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_reports_details_and_the_direct_play_decision() {
    let env = setup().await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let state = env.hub.hub.state();

    // (file, direct_play, video codec, audio codec, duration in seconds)
    let cases = [
        ("media/clip.mp4", true, Some("h264"), Some("aac"), 3.0),
        ("media/clip.webm", true, Some("vp9"), Some("opus"), 2.0),
        ("media/clip.mkv", false, Some("h264"), Some("aac"), 6.0),
        ("media/legacy.avi", false, Some("mpeg4"), Some("mp3"), 3.0),
        ("media/hevc.mp4", false, Some("hevc"), Some("aac"), 2.0),
        ("media/song.mp3", true, None, Some("mp3"), 3.0),
        ("media/tone.flac", true, None, Some("flac"), 2.0),
    ];
    for (rel, direct, vcodec, acodec, secs) in cases {
        let entry = env.entry(rel).await;
        let info = video::probe(state, &tools, &env.node_id, &entry)
            .await
            .unwrap_or_else(|e| panic!("probe {rel}: {e}"));
        assert_eq!(info.direct_play, direct, "{rel}: {info:?}");
        assert_eq!(info.video_codec.as_deref(), vcodec, "{rel}");
        assert_eq!(info.audio_codec.as_deref(), acodec, "{rel}");
        assert!(
            info.transcode,
            "{rel}: ffmpeg is there, so transcoding is on"
        );
        let ms = info
            .duration_ms
            .unwrap_or_else(|| panic!("{rel}: no duration"));
        assert!(
            (ms as f64 / 1000.0 - secs).abs() < 0.2,
            "{rel}: {ms} ms, expected about {secs} s"
        );
        if vcodec.is_some() {
            assert!(info.width.is_some() && info.height.is_some(), "{rel}");
        } else {
            // Cover art isn't a video stream.
            assert_eq!((info.width, info.height), (None, None), "{rel}");
        }
        assert!(info.container.is_some());
    }
    let mkv = video::probe(
        state,
        &tools,
        &env.node_id,
        &env.entry("media/clip.mkv").await,
    )
    .await
    .unwrap();
    assert_eq!((mkv.width, mkv.height), (Some(192), Some(108)));

    // The same WebM with ordinary 8-bit 4:2:0 pixels plays directly; with
    // 10-bit pixels it doesn't.
    for (pix_fmt, direct) in [("yuv420p", true), ("yuv420p10le", false)] {
        let out = env.work.path().join(format!("webm-{pix_fmt}.webm"));
        let status = Command::new(&tools.video.ffmpeg.as_ref().unwrap().program)
            .args(["-v", "error", "-y", "-i"])
            .arg(fixtures().join("media/clip.webm"))
            .args(["-c:v", "libvpx-vp9", "-pix_fmt", pix_fmt, "-an"])
            .arg(&out)
            .status()
            .unwrap();
        if !status.success() {
            eprintln!("skipping the {pix_fmt} WebM check: ffmpeg can't encode it");
            continue;
        }
        let entry = env.entry(out.to_str().unwrap()).await;
        let info = video::probe(state, &tools, &env.node_id, &entry)
            .await
            .unwrap();
        assert_eq!(info.direct_play, direct, "{pix_fmt}: {info:?}");
    }

    // A file ffprobe can't read is an error, not a guess.
    let broken = env.entry("media/broken.mp4").await;
    assert!(
        video::probe(state, &tools, &env.node_id, &broken)
            .await
            .is_err()
    );
    // Nothing is left leased.
    assert_eq!(state.previews.source.lease_count(), 0);
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn posters_and_cover_art() {
    let env = setup().await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let state = env.hub.hub.state();
    let out = env.work.path().join("poster.img");

    let expect_mime = if tools.video.webp_encoder {
        "image/webp"
    } else {
        "image/jpeg"
    };
    // Video: a frame, scaled to fit the requested size.
    for (rel, px, expect) in [
        ("media/clip.mkv", 64, (64, 36)),
        ("media/clip.mkv", 320, (192, 108)),
        ("media/clip.mp4", 96, (96, 54)),
        ("media/legacy.avi", 80, (80, 60)),
        ("media/hevc.mp4", 160, (160, 96)),
    ] {
        let entry = env.entry(rel).await;
        let mime = video::poster(state, &tools, &env.node_id, &entry, px, &out)
            .await
            .unwrap_or_else(|e| panic!("poster {rel}: {e}"));
        assert_eq!(mime, expect_mime);
        let probe = ffprobe_file(&tools, &out);
        let v = streams_of(&probe, "video")[0];
        assert_eq!(
            (v["width"].as_u64().unwrap(), v["height"].as_u64().unwrap()),
            (expect.0, expect.1),
            "{rel} at {px}"
        );
        assert!(std::fs::metadata(&out).unwrap().len() < 20_000);
    }

    // Audio: the embedded cover art.
    let song = env.entry("media/song.mp3").await;
    let mime = video::poster(state, &tools, &env.node_id, &song, 120, &out)
        .await
        .unwrap();
    assert_eq!(mime, expect_mime);
    let probe = ffprobe_file(&tools, &out);
    let v = streams_of(&probe, "video")[0];
    assert_eq!(
        (v["width"].as_u64().unwrap(), v["height"].as_u64().unwrap()),
        (120, 120)
    );

    // No cover art, and not media at all: clean errors.
    let flac = env.entry("media/tone.flac").await;
    let err = video::poster(state, &tools, &env.node_id, &flac, 120, &out)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unsupported);
    let broken = env.entry("media/broken.mp4").await;
    assert!(
        video::poster(state, &tools, &env.node_id, &broken, 120, &out)
            .await
            .is_err()
    );
    assert_eq!(state.previews.source.lease_count(), 0);
    env.finish().await;
}

// --- transcoding ------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_is_a_valid_fragmented_mp4() {
    let env = setup().await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };

    for rel in ["media/clip.mkv", "media/legacy.avi", "media/hevc.mp4"] {
        let resp = env.get("preview/stream", rel, "").await;
        assert_eq!(resp.status(), 200, "{rel}");
        assert_eq!(resp.headers()["content-type"], "video/mp4");
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
        assert!(resp.headers().get("content-length").is_none());
        let body = resp.bytes().await.unwrap();
        // ftyp first, an empty moov up front, then moof fragments.
        assert_eq!(&body[4..8], b"ftyp", "{rel}");
        let moov = body.windows(4).position(|w| w == b"moov").expect("moov");
        let moof = body.windows(4).position(|w| w == b"moof").expect("moof");
        assert!(moov < moof, "{rel}: the header comes before the fragments");

        let file = env.work.path().join("out.mp4");
        std::fs::write(&file, &body).unwrap();
        let probe = ffprobe_file(&tools, &file);
        assert_eq!(
            streams_of(&probe, "video")[0]["codec_name"],
            "h264",
            "{rel}"
        );
        assert_eq!(streams_of(&probe, "audio")[0]["codec_name"], "aac", "{rel}");
        assert_eq!(streams_of(&probe, "audio")[0]["channels"], 2, "{rel}");
        let secs = duration_of(&probe);
        assert!(
            (secs - if rel.ends_with("mkv") { 6.0 } else { 3.0 }).abs() < 1.2
                || rel.contains("hevc"),
            "{rel}: {secs} s"
        );
    }

    // Audio: audio/mp4 with no video track, cut into fragments.
    for rel in ["media/song.mp3", "media/tone.flac"] {
        let resp = env.get("preview/stream", rel, "").await;
        assert_eq!(resp.status(), 200, "{rel}");
        assert_eq!(resp.headers()["content-type"], "audio/mp4");
        let body = resp.bytes().await.unwrap();
        assert_eq!(&body[4..8], b"ftyp");
        assert!(contains(&body, b"moof"));
        let file = env.work.path().join("out-audio.mp4");
        std::fs::write(&file, &body).unwrap();
        let probe = ffprobe_file(&tools, &file);
        assert!(streams_of(&probe, "video").is_empty(), "{rel}");
        assert_eq!(streams_of(&probe, "audio")[0]["codec_name"], "aac");
    }

    // Everything was cleaned up once the bodies were read.
    let state = env.hub.hub.state();
    common::eventually(5, "leases to be released", || {
        state.previews.source.lease_count() == 0
    })
    .await;
    assert_eq!(
        state.previews.transcode_slots.available_permits(),
        state.previews.config.max_transcodes
    );

    // A file ffmpeg can't read fails cleanly; bad parameters and folders too.
    let resp = env.get("preview/stream", "media/broken.mp4", "").await;
    assert!(resp.status().is_client_error() || resp.status().is_server_error());
    for bad in ["?start=-1", "?start=soon", "?start=NaN"] {
        let resp = env.get("preview/stream", "media/clip.mkv", bad).await;
        assert_eq!(
            error_code(resp).await,
            (400, "invalid_request".to_string()),
            "{bad}"
        );
    }
    let resp = env.get("preview/stream", "media", "").await;
    assert_eq!(error_code(resp).await.1, "is_a_directory");

    // `start` must be a sane number of seconds: huge values are a bad
    // request, a start past the end of a file of known length is a 416.
    for bad in ["?start=1e8", "?start=10000001", "?start=inf"] {
        let resp = env.get("preview/stream", "media/clip.mkv", bad).await;
        assert_eq!(
            error_code(resp).await,
            (400, "invalid_request".to_string()),
            "{bad}"
        );
    }
    for past in ["?start=7", "?start=100", "?start=9999999"] {
        let resp = env.get("preview/stream", "media/clip.mkv", past).await;
        assert_eq!(
            error_code(resp).await,
            (416, "range_not_satisfiable".to_string()),
            "{past}"
        );
    }
    // Only video and audio files are transcoded.
    for other in ["docs/report.docx", "docs/two-pages.pdf"] {
        let resp = env.get("preview/stream", other, "").await;
        assert_eq!(
            error_code(resp).await,
            (400, "invalid_request".to_string()),
            "{other}"
        );
    }
    // A failed request frees what it took.
    let state = env.hub.hub.state();
    common::eventually(5, "leases to be released", || {
        state.previews.source.lease_count() == 0
    })
    .await;
    assert_eq!(
        state.previews.transcode_slots.available_permits(),
        state.previews.config.max_transcodes
    );
    env.finish().await;
}

/// Copies `rel` (a fixture) to `name` in the test's work directory through
/// ffmpeg with extra arguments, and returns the new file's relative path
/// for `Env::path` (absolute, so it replaces the fixtures directory).
fn remux(env: &Env, tools: &Tools, rel: &str, name: &str, before_input: &[&str]) -> String {
    let out = env.work.path().join(name);
    let status = Command::new(&tools.video.ffmpeg.as_ref().unwrap().program)
        .args(["-v", "error", "-y"])
        .args(before_input)
        .arg("-i")
        .arg(fixtures().join(rel))
        .args(["-c", "copy"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "remux {rel}");
    out.to_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rotated_video_reports_its_displayed_size_and_transcodes_the_right_stream() {
    let env = setup().await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let state = env.hub.hub.state();
    // clip.mp4 is 192x108; this copy is flagged to display turned 90 degrees.
    let rotated = remux(
        &env,
        &tools,
        "media/clip.mp4",
        "rotated.mp4",
        &["-display_rotation", "90"],
    );
    let entry = env.entry(&rotated).await;
    let info = video::probe(state, &tools, &env.node_id, &entry)
        .await
        .unwrap();
    assert_eq!(
        (info.width, info.height),
        (Some(108), Some(192)),
        "{info:?}"
    );
    assert!(info.direct_play, "rotation doesn't stop direct play");

    let resp = env.get("preview/stream", &rotated, "").await;
    assert_eq!(resp.status(), 200);
    let file = env.work.path().join("rotated-out.mp4");
    std::fs::write(&file, resp.bytes().await.unwrap()).unwrap();
    let probe = ffprobe_file(&tools, &file);
    let v = streams_of(&probe, "video")[0];
    // ffmpeg turned the picture upright: taller than wide.
    assert!(
        v["height"].as_u64().unwrap() > v["width"].as_u64().unwrap(),
        "{v}"
    );

    // Cover art stored next to the video is never taken for the video.
    let cover = env.work.path().join("cover.jpg");
    let status = Command::new(&tools.video.ffmpeg.as_ref().unwrap().program)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc=size=64x64:rate=1:duration=1")
        .args(["-frames:v", "1"])
        .arg(&cover)
        .status()
        .unwrap();
    assert!(status.success());
    let with_cover = env.work.path().join("with-cover.mp4");
    let status = Command::new(&tools.video.ffmpeg.as_ref().unwrap().program)
        .args(["-v", "error", "-y", "-i"])
        .arg(&cover)
        .arg("-i")
        .arg(fixtures().join("media/clip.mp4"))
        .args(["-map", "0", "-map", "1", "-c", "copy"])
        .args(["-disposition:0", "attached_pic"])
        .arg(&with_cover)
        .status()
        .unwrap();
    assert!(status.success());
    let with_cover = with_cover.to_str().unwrap().to_string();
    let entry = env.entry(&with_cover).await;
    let info = video::probe(state, &tools, &env.node_id, &entry)
        .await
        .unwrap();
    assert_eq!(
        (info.width, info.height),
        (Some(192), Some(108)),
        "{info:?}"
    );
    let out = env.work.path().join("poster.img");
    video::poster(state, &tools, &env.node_id, &entry, 96, &out)
        .await
        .unwrap();
    let poster = ffprobe_file(&tools, &out);
    let v = streams_of(&poster, "video")[0];
    assert_eq!(v["width"].as_u64().unwrap(), 96, "{v}");
    assert_eq!(
        v["height"].as_u64().unwrap(),
        54,
        "the video, not the 64x64 cover"
    );
    let resp = env.get("preview/stream", &with_cover, "").await;
    assert_eq!(resp.status(), 200);
    let file = env.work.path().join("with-cover-out.mp4");
    std::fs::write(&file, resp.bytes().await.unwrap()).unwrap();
    let secs = duration_of(&ffprobe_file(&tools, &file));
    assert!((secs - 3.0).abs() < 1.2, "{secs} s");
    env.finish().await;
}

// --- hostile media ----------------------------------------------------------

/// Files that make ffmpeg's demuxers open other things (playlists naming
/// URLs and files, SDP, concat scripts) are refused before anything is
/// opened: no network access, no local file reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn playlists_and_network_descriptions_are_refused_without_network_access() {
    let env = setup().await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let state = env.hub.hub.state();
    // Anything that connects here is a leak.
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let addr = trap.local_addr().unwrap();
    let secret = env.work.path().join("secret.txt");
    std::fs::write(&secret, "do not read").unwrap();

    let hls = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nhttp://{addr}/seg0.ts\n#EXT-X-ENDLIST\n"
    );
    let dash = format!(
        "<?xml version=\"1.0\"?><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" \
         mediaPresentationDuration=\"PT1S\"><BaseURL>http://{addr}/</BaseURL><Period><AdaptationSet>\
         <Representation id=\"1\" bandwidth=\"1\"><SegmentTemplate media=\"s.m4s\" duration=\"1\"/>\
         </Representation></AdaptationSet></Period></MPD>"
    );
    let sdp = format!(
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=x\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n\
         m=video {} RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n",
        addr.port()
    );
    let concat = format!("ffconcat version 1.0\nfile '{}'\n", secret.display());
    let cases = [
        ("hls.mp4", hls.as_str()),
        ("dash.mkv", dash.as_str()),
        ("stream.mp4", sdp.as_str()),
        ("list.mkv", concat.as_str()),
        ("ref.mp4", "#EXTM3U\n#EXTINF:1,\nfile:///etc/passwd\n"),
    ];
    for (name, body) in cases {
        std::fs::write(env.work.path().join(name), body).unwrap();
        let rel = env.work.path().join(name).to_str().unwrap().to_string();
        let entry = env.entry(&rel).await;
        let started = Instant::now();

        let err = video::probe(state, &tools, &env.node_id, &entry)
            .await
            .unwrap_err();
        assert!(
            matches!(err.code(), ErrorCode::Io | ErrorCode::Unsupported),
            "{name}: {err}"
        );
        let out = env.work.path().join("poster.img");
        assert!(
            video::poster(state, &tools, &env.node_id, &entry, 100, &out)
                .await
                .is_err(),
            "{name}"
        );
        let resp = env.get("preview/stream", &rel, "").await;
        assert!(
            resp.status().is_client_error() || resp.status().is_server_error(),
            "{name}: {}",
            resp.status()
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{name} failed fast, took {:?}",
            started.elapsed()
        );
    }
    // Nothing connected to the trap, and every lease and slot is free again.
    assert!(
        matches!(
            trap.accept(),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        ),
        "ffmpeg opened a network connection"
    );
    common::eventually(5, "leases to be released", || {
        state.previews.source.lease_count() == 0
    })
    .await;
    assert_eq!(
        state.previews.transcode_slots.available_permits(),
        state.previews.config.max_transcodes
    );

    // By name, a playlist is no video at all.
    for name in ["list.m3u8", "stream.sdp", "manifest.mpd"] {
        std::fs::write(env.work.path().join(name), &hls).unwrap();
        let rel = env.work.path().join(name).to_str().unwrap().to_string();
        let resp = env.get("preview/stream", &rel, "").await;
        assert_eq!(
            error_code(resp).await,
            (400, "invalid_request".to_string()),
            "{name}"
        );
    }
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_seeks_with_start() {
    let env = setup().await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let mut lengths = Vec::new();
    for start in ["0", "3", "5.5"] {
        let resp = env
            .get(
                "preview/stream",
                "media/clip.mkv",
                &format!("?start={start}"),
            )
            .await;
        assert_eq!(resp.status(), 200, "start={start}");
        let body = resp.bytes().await.unwrap();
        let file = env.work.path().join(format!("seek-{start}.mp4"));
        std::fs::write(&file, &body).unwrap();
        let secs = duration_of(&ffprobe_file(&tools, &file));
        eprintln!("start={start}: {} bytes, {secs:.2} s", body.len());
        lengths.push((start.parse::<f64>().unwrap(), body.len(), secs));
    }
    // The clip is 6 s long: what is left after the seek is what comes out,
    // starting at output time 0 (the player adds the start back).
    for (start, bytes, secs) in &lengths {
        let left = 6.0 - start;
        assert!(
            (secs - left).abs() < 1.0,
            "start={start}: {secs:.2} s of output, expected about {left:.1} s"
        );
        assert!(*bytes > 1000);
    }
    assert!(lengths[1].1 < lengths[0].1 && lengths[2].1 < lengths[1].1);
    env.finish().await;
}

/// A stand-in for ffmpeg that logs each run (its pid, then its arguments)
/// and runs the real one, at half real time (`-readrate 0.5`) for transcodes
/// so they stay running long enough to be cancelled.
fn slow_ffmpeg(env_dir: &Path, log: &Path) -> Option<PathBuf> {
    let real = on_path("ffmpeg")?;
    Some(write_script(
        env_dir,
        "ffmpeg-wrapper",
        &format!(
            r#"echo "$$ $*" >> '{log}'
case "$*" in
  *pipe:1*) exec '{real}' -readrate 0.5 "$@" ;;
  *) exec '{real}' "$@" ;;
esac"#,
            log = log.display(),
            real = real.display()
        ),
    ))
}

fn last_logged_pid(log: &Path) -> u32 {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .rev()
        .find(|l| l.contains("pipe:1"))
        .expect("a transcode was logged")
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_the_response_stops_ffmpeg_and_frees_everything() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ffmpeg.log");
    let Some(wrapper) = slow_ffmpeg(dir.path(), &log) else {
        skip("ffmpeg");
        return;
    };
    let env = setup_with(|c| c.previews.ffmpeg = wrapper.to_str().unwrap().into()).await;
    if video_tools(&env).await.is_none() {
        return;
    }
    let state = env.hub.hub.state();
    let slots = state.previews.config.max_transcodes;

    let mut resp = env.get("preview/stream", "media/clip.mkv", "").await;
    assert_eq!(resp.status(), 200);
    let first = resp.chunk().await.unwrap().expect("first bytes");
    assert!(!first.is_empty());
    assert_eq!(state.previews.source.lease_count(), 1);
    assert_eq!(
        state.previews.transcode_slots.available_permits(),
        slots - 1
    );
    let pid = last_logged_pid(&log);
    assert!(running(pid), "ffmpeg ({pid}) is transcoding in real time");

    let dropped = Instant::now();
    drop(resp);
    common::eventually(2, "ffmpeg to be killed", || !running(pid)).await;
    common::eventually(2, "the source lease to be removed", || {
        state.previews.source.lease_count() == 0
    })
    .await;
    common::eventually(2, "the transcode slot to be freed", || {
        state.previews.transcode_slots.available_permits() == slots
    })
    .await;
    eprintln!(
        "everything released {:?} after the client left",
        dropped.elapsed()
    );
    env.finish().await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transcode_cap_answers_429_until_a_slot_frees() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ffmpeg.log");
    let Some(wrapper) = slow_ffmpeg(dir.path(), &log) else {
        skip("ffmpeg");
        return;
    };
    let env = setup_with(|c| {
        c.previews.ffmpeg = wrapper.to_str().unwrap().into();
        c.previews.max_transcodes = 1;
    })
    .await;
    if video_tools(&env).await.is_none() {
        return;
    }

    let mut first = env.get("preview/stream", "media/clip.mkv", "").await;
    assert_eq!(first.status(), 200);
    first.chunk().await.unwrap().expect("first bytes");

    let waited = Instant::now();
    let second = env.get("preview/stream", "media/clip.mp4", "").await;
    assert_eq!(second.status(), 429);
    assert!(second.headers().contains_key("retry-after"));
    let body: serde_json::Value = second.json().await.unwrap();
    assert_eq!(body["error"]["code"], "rate_limited");
    assert!(body["error"]["retry_after_ms"].as_u64().unwrap() > 0);
    // It waited a moment for a slot before giving up, but not for long.
    let waited = waited.elapsed();
    assert!(waited < Duration::from_secs(8), "{waited:?}");
    eprintln!("429 after {waited:?}");

    // Once the first viewer leaves, the next one gets in.
    drop(first);
    let state = env.hub.hub.state();
    common::eventually(3, "the slot to be freed", || {
        state.previews.transcode_slots.available_permits() == 1
    })
    .await;
    let third = env.get("preview/stream", "media/clip.mp4", "").await;
    assert_eq!(third.status(), 200);
    assert_eq!(&third.bytes().await.unwrap()[4..8], b"ftyp");
    env.finish().await;
}

/// An ffmpeg stand-in that claims the hardware test encode worked and then
/// misbehaves on every real VAAPI transcode as `on_vaapi` says; everything
/// else runs the real ffmpeg. Each run is logged (pid, then arguments).
fn broken_hardware_ffmpeg(dir: &Path, log: &Path, on_vaapi: &str) -> Option<PathBuf> {
    let real = on_path("ffmpeg")?;
    Some(write_script(
        dir,
        "ffmpeg-wrapper",
        &format!(
            r#"echo "$$ $*" >> '{log}'
case "$*" in
  *"-f null"*) exit 0 ;;
  *h264_vaapi*) {on_vaapi} ;;
esac
exec '{real}' "$@""#,
            log = log.display(),
            real = real.display()
        ),
    ))
}

fn hardware_env(wrapper: &Path) -> impl FnOnce(&mut Config) {
    let wrapper = wrapper.to_str().unwrap().to_string();
    move |c| {
        c.previews.ffmpeg = wrapper;
        c.previews.hw_accel = "vaapi".into();
        c.previews.vaapi_device = Some("/dev/null".into());
    }
}

fn transcode_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|l| l.contains("pipe:1"))
        .map(str::to_string)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_hardware_encoding_retries_in_software_and_is_given_up_after_three_times() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ffmpeg.log");
    // Fails the way a driver problem would: an error and no output at all.
    let Some(wrapper) = broken_hardware_ffmpeg(
        dir.path(),
        &log,
        r#"echo "Failed to initialise VAAPI connection" >&2; exit 1"#,
    ) else {
        skip("ffmpeg");
        return;
    };
    let env = setup_with(hardware_env(&wrapper)).await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    assert_eq!(
        tools.video.hw_accel,
        HwAccel::Vaapi,
        "the test encode was accepted"
    );

    let resp = env.get("preview/stream", "media/clip.mkv", "").await;
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();
    assert_eq!(&body[4..8], b"ftyp");
    assert!(contains(&body, b"moof"));
    let file = env.work.path().join("retried.mp4");
    std::fs::write(&file, &body).unwrap();
    assert_eq!(
        streams_of(&ffprobe_file(&tools, &file), "video")[0]["codec_name"],
        "h264"
    );
    let lines = transcode_lines(&log);
    assert_eq!(
        lines.len(),
        2,
        "one hardware try, one software retry: {lines:?}"
    );
    assert!(lines[0].contains("h264_vaapi"));
    assert!(lines[1].contains("libx264") && !lines[1].contains("vaapi"));

    // Two more failures in a row, and hardware is off for good: from then on
    // a stream starts one ffmpeg, in software.
    for _ in 0..2 {
        let resp = env.get("preview/stream", "media/clip.mp4", "").await;
        assert_eq!(resp.status(), 200);
        assert!(contains(&resp.bytes().await.unwrap(), b"moof"));
    }
    assert_eq!(transcode_lines(&log).len(), 6);
    let resp = env.get("preview/stream", "media/clip.mp4", "").await;
    assert_eq!(resp.status(), 200);
    assert!(contains(&resp.bytes().await.unwrap(), b"moof"));
    let lines = transcode_lines(&log);
    assert_eq!(lines.len(), 7, "software only now: {lines:?}");
    assert!(!lines[6].contains("vaapi"));
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hardware_that_dies_after_the_init_segment_still_retries_in_software() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ffmpeg.log");
    // An init segment (an `ftyp` box), then death: the first fragment never
    // comes. None of those bytes may reach the client.
    let Some(wrapper) = broken_hardware_ffmpeg(
        dir.path(),
        &log,
        r#"printf '\000\000\000\010ftyp'; echo "encoder died" >&2; exit 1"#,
    ) else {
        skip("ffmpeg");
        return;
    };
    let env = setup_with(hardware_env(&wrapper)).await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let resp = env.get("preview/stream", "media/clip.mp4", "").await;
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();
    // One well-formed stream: a single ftyp, from the software run.
    assert_eq!(&body[4..8], b"ftyp");
    assert_eq!(body.windows(4).filter(|w| *w == b"ftyp").count(), 1);
    assert!(contains(&body, b"moof"));
    let file = env.work.path().join("retried.mp4");
    std::fs::write(&file, &body).unwrap();
    assert_eq!(
        streams_of(&ffprobe_file(&tools, &file), "video")[0]["codec_name"],
        "h264"
    );
    let lines = transcode_lines(&log);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("h264_vaapi") && lines[1].contains("libx264"));
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hardware_that_hangs_times_out_into_software() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ffmpeg.log");
    let Some(wrapper) = broken_hardware_ffmpeg(dir.path(), &log, "exec sleep 120") else {
        skip("ffmpeg");
        return;
    };
    let env = setup_with(hardware_env(&wrapper)).await;
    if video_tools(&env).await.is_none() {
        return;
    }
    let started = Instant::now();
    let resp = env.get("preview/stream", "media/clip.mp4", "").await;
    assert_eq!(resp.status(), 200);
    assert!(contains(&resp.bytes().await.unwrap(), b"moof"));
    let waited = started.elapsed();
    // The hardware try gets about ten seconds, not the thirty software gets.
    assert!(
        waited > Duration::from_secs(8) && waited < Duration::from_secs(25),
        "{waited:?}"
    );
    assert_eq!(transcode_lines(&log).len(), 2);
    // (the stand-in's `sleep` was killed with the attempt)
    env.finish().await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_stops_reading_loses_its_transcode() {
    use futures_util::StreamExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ffmpeg.log");
    let Some(wrapper) = slow_ffmpeg(dir.path(), &log) else {
        skip("ffmpeg");
        return;
    };
    let env = setup_with(|c| c.previews.ffmpeg = wrapper.to_str().unwrap().into()).await;
    let Some(tools) = video_tools(&env).await else {
        return;
    };
    let state = env.hub.hub.state();
    let slots = state.previews.config.max_transcodes;
    let entry = env.entry("media/clip.mkv").await;

    // A client that read the first bytes and then went quiet (a paused
    // player, a stalled connection). The body is still held, never dropped.
    let mut body = video::transcode_with_idle(
        state,
        &tools,
        &env.node_id,
        &entry,
        0.0,
        Duration::from_millis(800),
    )
    .await
    .unwrap();
    let first = body.next().await.unwrap().unwrap();
    assert_eq!(&first[4..8], b"ftyp");
    assert_eq!(state.previews.source.lease_count(), 1);
    assert_eq!(
        state.previews.transcode_slots.available_permits(),
        slots - 1
    );
    let pid = last_logged_pid(&log);
    assert!(running(pid));

    common::eventually(5, "the idle transcode to be stopped", || !running(pid)).await;
    common::eventually(5, "the source lease to be removed", || {
        state.previews.source.lease_count() == 0
    })
    .await;
    common::eventually(5, "the transcode slot to be freed", || {
        state.previews.transcode_slots.available_permits() == slots
    })
    .await;
    assert!(body.expired());
    // The body ends instead of hanging.
    let rest = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .expect("the body ends");
    assert!(rest.is_none());
    drop(body);

    // A client that keeps reading, slowly, is left alone.
    let mut body = video::transcode_with_idle(
        state,
        &tools,
        &env.node_id,
        &entry,
        0.0,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let mut bytes = 0;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(4) {
        match tokio::time::timeout(Duration::from_millis(300), body.next()).await {
            Ok(Some(chunk)) => bytes += chunk.unwrap().len(),
            Ok(None) => break,
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(!body.expired());
    assert!(bytes > 0);
    drop(body);
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_tools_answer_501() {
    let env = setup_with(|c| {
        c.previews.ffmpeg = "/nonexistent/ffmpeg".into();
        c.previews.ffprobe = "/nonexistent/ffprobe".into();
        c.previews.soffice = "/nonexistent/soffice".into();
    })
    .await;
    let tools = env.tools().await;
    assert!(tools.video.ffmpeg.is_none() && tools.soffice.is_none());
    let state = env.hub.hub.state();

    let resp = env.get("preview/stream", "media/clip.mkv", "").await;
    assert_eq!(error_code(resp).await, (501, "unsupported".to_string()));
    let resp = env.get("preview/pdf", "docs/report.docx", "").await;
    assert_eq!(error_code(resp).await, (501, "unsupported".to_string()));

    let entry = env.entry("media/clip.mkv").await;
    let err = video::probe(state, &tools, &env.node_id, &entry)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unsupported);
    let out = env.work.path().join("poster.img");
    let err = video::poster(state, &tools, &env.node_id, &entry, 100, &out)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unsupported);

    // pdfium missing, too.
    let mut no_pdfium = (*tools).clone();
    no_pdfium.pdfium = None;
    let cfg = &state.previews.config;
    let input = fixtures().join("docs/two-pages.pdf");
    let err = pdf::thumbnail(cfg, &no_pdfium, &input, 100, &out)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unsupported);
    env.finish().await;
}

// --- PDF ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pdf_thumbnails_render_the_first_page() {
    let env = setup().await;
    let tools = env.tools().await;
    if tools.pdfium.is_none() {
        skip("pdfium (set KEEPNET_PDFIUM_LIB)");
        return;
    }
    let state = env.hub.hub.state();
    let cfg = &state.previews.config;
    let input = fixtures().join("docs/two-pages.pdf");
    let out = env.work.path().join("thumb.jpg");

    let mime = pdf::thumbnail(cfg, &tools, &input, 160, &out)
        .await
        .unwrap();
    assert_eq!(mime, "image/jpeg");
    let jpeg = std::fs::read(&out).unwrap();
    let (w, h) = jpeg_size(&jpeg);
    assert_eq!(h, 160, "the long edge of a portrait page");
    assert!(
        (100..=140).contains(&w),
        "width {w} for a letter or A4 page"
    );
    // A page of mostly white paper with black text, not a blank or black one.
    assert!(
        jpeg.len() > 500 && jpeg.len() < 20_000,
        "{} bytes",
        jpeg.len()
    );

    // Different sizes, and the size is the longest edge.
    for px in [64, 320] {
        pdf::thumbnail(cfg, &tools, &input, px, &out).await.unwrap();
        assert_eq!(jpeg_size(&std::fs::read(&out).unwrap()).1, px);
    }

    // Something that isn't a PDF fails with an error; the hub carries on.
    let junk = fixtures().join("docs/broken.docx");
    let err = pdf::thumbnail(cfg, &tools, &junk, 160, &out)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Io);
    pdf::thumbnail(cfg, &tools, &input, 160, &out)
        .await
        .unwrap();

    // Detection loads the library the same way.
    let (found, status) = pdf::detect(cfg).await;
    assert!(found.is_some() && status.available, "{status:?}");
    let missing = keepnet_hub::preview::PreviewConfig {
        pdfium_lib: Some("/nonexistent/libpdfium.so".into()),
        worker_exe: cfg.worker_exe.clone(),
        ..Default::default()
    };
    let (found, status) = pdf::detect(&missing).await;
    // (a system-wide copy may still be found; a broken path alone isn't fatal)
    assert_eq!(found.is_some(), status.available);
    env.finish().await;
}

// --- Office -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn office_documents_convert_to_pdf_with_range_support() {
    let env = setup().await;
    let tools = env.tools().await;
    if tools.soffice.is_none() {
        skip("LibreOffice");
        return;
    }
    let state = env.hub.hub.state();

    for rel in [
        "docs/report.docx",
        "docs/report.odt",
        "docs/sheet.xlsx",
        "docs/deck.pptx",
    ] {
        let started = Instant::now();
        let resp = env.get("preview/pdf", rel, "").await;
        assert_eq!(resp.status(), 200, "{rel}");
        assert_eq!(resp.headers()["content-type"], "application/pdf");
        assert_eq!(resp.headers()["accept-ranges"], "bytes");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
        assert!(
            resp.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("sandbox")
        );
        let disposition = resp.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .to_string();
        assert!(disposition.starts_with("inline"), "{disposition}");
        assert!(disposition.contains(".pdf"), "{disposition}");
        let bytes = resp.bytes().await.unwrap();
        assert!(bytes.starts_with(b"%PDF-"), "{rel}");
        assert!(bytes.len() > 1000, "{rel}: {} bytes", bytes.len());
        eprintln!("{rel}: {} bytes in {:?}", bytes.len(), started.elapsed());
    }
    // Nothing is left in the scratch space (work directories, profiles).
    let scratch = state.previews.cache.scratch_dir();
    let leftovers: Vec<_> = std::fs::read_dir(scratch)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert!(leftovers.is_empty(), "scratch not cleaned: {leftovers:?}");

    // Range requests on the converted file, and a cache hit with `v`.
    let entry = env.entry("docs/report.docx").await;
    let version = format!("?v={}-{}", entry.size, entry.mtime_ms.unwrap());
    let full = env.get("preview/pdf", "docs/report.docx", &version).await;
    assert_eq!(full.status(), 200);
    assert_eq!(
        full.headers()["cache-control"],
        "private, max-age=31536000, immutable"
    );
    let all = full.bytes().await.unwrap();
    let total = all.len();

    let url = format!("{}{version}", env.url("preview/pdf", "docs/report.docx"));
    let ranged = |range: &'static str| {
        let url = url.clone();
        let hub = &env.hub;
        let cookie = env.cookie.clone();
        async move {
            hub.req(Method::GET, &url, Some(&cookie))
                .header("range", range)
                .send()
                .await
                .unwrap()
        }
    };
    let resp = ranged("bytes=0-4").await;
    assert_eq!(resp.status(), 206);
    assert_eq!(
        resp.headers()["content-range"],
        format!("bytes 0-4/{total}")
    );
    assert_eq!(resp.headers()["content-length"], "5");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"%PDF-");
    let resp = ranged("bytes=-10").await;
    assert_eq!(resp.status(), 206);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), &all[total - 10..]);
    let resp = ranged("bytes=100-199").await;
    assert_eq!(resp.status(), 206);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), &all[100..200]);
    let resp = ranged("bytes=99999999-").await;
    assert_eq!(resp.status(), 416);
    assert_eq!(resp.headers()["content-range"], format!("bytes */{total}"));

    // A version that doesn't match the file isn't cached forever.
    let resp = env.get("preview/pdf", "docs/report.docx", "?v=1-1").await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["cache-control"], "private, no-cache");

    // The result is in the cache; a second ask doesn't convert again.
    let key = CacheKey::new(
        &env.node_id,
        &entry.path,
        entry.size,
        entry.mtime_ms,
        Variant::OfficePdf,
    );
    assert!(matches!(
        state.previews.cache.get(&key).await,
        Lookup::Hit(_)
    ));

    // Not an Office file.
    let resp = env.get("preview/pdf", "media/clip.mp4", "").await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));

    // A document LibreOffice can't read: an error, remembered so it isn't
    // retried on every request.
    let resp = env.get("preview/pdf", "docs/broken.docx", "").await;
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (500, "io"));
    let broken = env.entry("docs/broken.docx").await;
    let key = CacheKey::new(
        &env.node_id,
        &broken.path,
        broken.size,
        broken.mtime_ms,
        Variant::OfficePdf,
    );
    assert!(matches!(
        state.previews.cache.get(&key).await,
        Lookup::Failed(_)
    ));
    let again = Instant::now();
    let resp = env.get("preview/pdf", "docs/broken.docx", "").await;
    assert_eq!(error_code(resp).await.0, 500);
    assert!(
        again.elapsed() < Duration::from_secs(2),
        "answered from the cache"
    );
    env.finish().await;
}

/// A minimal .docx whose picture is linked to `url` (not embedded).
fn docx_with_linked_image(url: &str) -> Vec<u8> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default();
    let mut add = |name: &str, body: &str| {
        z.start_file(name, opts).unwrap();
        z.write_all(body.as_bytes()).unwrap();
    };
    add(
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
    );
    add(
        "_rels/.rels",
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
    );
    add(
        "word/_rels/document.xml.rels",
        &format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="{url}" TargetMode="External"/></Relationships>"#
        ),
    );
    add(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="914400" cy="914400"/><wp:docPr id="1" name="p"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="p"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:link="rId9"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p></w:body></w:document>"#,
    );
    z.finish().unwrap().into_inner()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linked_images_are_not_fetched_while_converting() {
    let env = setup().await;
    if env.tools().await.soffice.is_none() {
        skip("LibreOffice");
        return;
    }
    // Anything that connects here is the document reaching out.
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let url = format!("http://{}/linked.png", trap.local_addr().unwrap());
    let doc = env.work.path().join("linked.docx");
    std::fs::write(&doc, docx_with_linked_image(&url)).unwrap();

    let resp = env.get("preview/pdf", doc.to_str().unwrap(), "").await;
    assert_eq!(resp.status(), 200, "the document still converts");
    assert!(resp.bytes().await.unwrap().starts_with(b"%PDF-"));
    assert!(
        matches!(
            trap.accept(),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        ),
        "LibreOffice fetched the linked image"
    );
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn office_conversions_run_one_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("running");
    let Some(real) = on_path("soffice") else {
        skip("LibreOffice");
        return;
    };
    // Logs when a conversion starts, then runs the real thing.
    let wrapper = write_script(
        dir.path(),
        "soffice-wrapper",
        &format!(
            r#"echo "$$ $(date +%s%N) start" >> '{m}'
"{real}" "$@"
echo "$$ $(date +%s%N) end" >> '{m}'"#,
            m = marker.display(),
            real = real.display()
        ),
    );
    let env = setup_with(|c| c.previews.soffice = wrapper.to_str().unwrap().into()).await;
    if env.tools().await.soffice.is_none() {
        return;
    }
    // Different documents at the same moment: the second waits for the
    // first.
    let (a, b) = tokio::join!(
        env.get("preview/pdf", "docs/report.docx", ""),
        env.get("preview/pdf", "docs/sheet.xlsx", ""),
    );
    assert_eq!((a.status().as_u16(), b.status().as_u16()), (200, 200));
    let log = std::fs::read_to_string(&marker).unwrap();
    let events: Vec<&str> = log
        .lines()
        .filter(|l| l.ends_with("start") || l.ends_with("end"))
        .map(|l| l.rsplit(' ').next().unwrap())
        .collect();
    // (the version probe at detection also logs a start/end pair first)
    let tail = &events[events.len() - 4..];
    assert_eq!(tail, ["start", "end", "start", "end"], "{log}");
    env.finish().await;
}

// --- Office with a stand-in LibreOffice ---------------------------------------

/// A `soffice` that behaves as the first word of the document it is asked to
/// convert says (the input is the last argument): `ok` writes a PDF,
/// `fail` exits 1, `nopdf` exits 0 with no output, `junk` writes a "PDF"
/// that isn't one, `kill` dies by SIGKILL, `hang` never finishes, `slow`
/// takes a second and then fails.
fn fake_soffice(dir: &Path) -> PathBuf {
    write_script(
        dir,
        "soffice-fake",
        r#"case "$*" in *--version*) echo "LibreOffice 0.0 (fake)"; exit 0 ;; esac
prev=""; out=""; last=""
for a in "$@"; do
  [ "$prev" = "--outdir" ] && out="$a"
  prev="$a"; last="$a"
done
mode=$(head -c 16 "$last" | tr -d '\n ')
case "$mode" in
  ok) printf '%%PDF-1.4 fake\n%%%%EOF\n' > "$out/doc.pdf"; exit 0 ;;
  fail) echo "source file could not be loaded" >&2; exit 1 ;;
  nopdf) exit 0 ;;
  junk) echo "not a pdf" > "$out/doc.pdf"; exit 0 ;;
  kill) kill -KILL $$ ;;
  hang) exec sleep 120 ;;
  slow) sleep 1; exit 1 ;;
esac
exit 1"#,
    )
}

/// A document in the work directory whose content is `mode`.
fn office_doc(env: &Env, name: &str, mode: &str) -> String {
    let path = env.work.path().join(name);
    std::fs::write(&path, mode).unwrap();
    path.to_str().unwrap().to_string()
}

async fn office_key(env: &Env, rel: &str) -> CacheKey {
    let e = env.entry(rel).await;
    CacheKey::new(
        &env.node_id,
        &e.path,
        e.size,
        e.mtime_ms,
        Variant::OfficePdf,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_file_libreoffice_failed_on_is_remembered_as_bad() {
    let dir = tempfile::tempdir().unwrap();
    let soffice = fake_soffice(dir.path());
    let env = setup_with(|c| {
        c.previews.soffice = soffice.to_str().unwrap().into();
        c.previews.office_timeout_secs = 1;
    })
    .await;
    assert!(env.tools().await.soffice.is_some());
    let state = env.hub.hub.state();
    let cache = &state.previews.cache;

    // Failures of the file itself: remembered, answered 500 from then on.
    for mode in ["fail", "nopdf", "junk"] {
        let rel = office_doc(&env, &format!("{mode}.docx"), mode);
        let resp = env.get("preview/pdf", &rel, "").await;
        assert_eq!(error_code(resp).await, (500, "io".to_string()), "{mode}");
        assert!(
            matches!(
                cache.get(&office_key(&env, &rel).await).await,
                Lookup::Failed(_)
            ),
            "{mode} is remembered"
        );
    }
    // Failures of the moment: reported, never remembered, and tried again.
    for (mode, status) in [("kill", 500), ("hang", 504)] {
        let rel = office_doc(&env, &format!("{mode}.docx"), mode);
        let resp = env.get("preview/pdf", &rel, "").await;
        assert_eq!(resp.status(), status, "{mode}");
        assert!(
            matches!(cache.get(&office_key(&env, &rel).await).await, Lookup::Miss),
            "{mode} isn't remembered"
        );
    }
    // A file that works is cached as a hit (and a missing node isn't a
    // failure of the file either).
    let rel = office_doc(&env, "ok.docx", "ok");
    let resp = env.get("preview/pdf", &rel, "").await;
    assert_eq!(resp.status(), 200);
    assert!(resp.bytes().await.unwrap().starts_with(b"%PDF-"));
    assert!(matches!(
        cache.get(&office_key(&env, &rel).await).await,
        Lookup::Hit(_)
    ));
    let missing = env.work.path().join("nope.docx");
    let resp = env.get("preview/pdf", missing.to_str().unwrap(), "").await;
    assert!(resp.status().is_client_error());

    // Nothing is left in the scratch space.
    let leftovers: Vec<_> = std::fs::read_dir(cache.scratch_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert!(leftovers.is_empty(), "scratch not cleaned: {leftovers:?}");
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_office_queue_answers_429_and_a_departed_client_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let soffice = fake_soffice(dir.path());
    let env = setup_with(|c| c.previews.soffice = soffice.to_str().unwrap().into()).await;
    assert!(env.tools().await.soffice.is_some());
    let state = env.hub.hub.state();

    // Eight different documents at once: one converts, four wait, the rest
    // are turned away straight away.
    let docs: Vec<String> = (0..8)
        .map(|i| office_doc(&env, &format!("q{i}.docx"), "slow"))
        .collect();
    let started = Instant::now();
    let responses = futures_util::future::join_all(docs.iter().map(|rel| async {
        let resp = env.get("preview/pdf", rel, "").await;
        (resp.status().as_u16(), started.elapsed(), resp)
    }))
    .await;
    let mut turned_away = 0;
    for (status, elapsed, resp) in responses {
        match status {
            429 => {
                turned_away += 1;
                assert!(elapsed < Duration::from_millis(900), "{elapsed:?}");
                assert!(resp.headers().contains_key("retry-after"));
                let body: serde_json::Value = resp.json().await.unwrap();
                assert_eq!(body["error"]["code"], "rate_limited");
                assert!(body["error"]["retry_after_ms"].as_u64().unwrap() > 0);
            }
            500 => {}
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!(turned_away, 3, "8 requests - 1 running - 4 waiting");

    // A client that gives up while its document converts takes the process
    // and the scratch files with it.
    let hang = office_doc(&env, "hang.docx", "hang");
    let url = env.url("preview/pdf", &hang);
    let request = env.hub.get(&url, &env.cookie);
    let gave_up = tokio::time::timeout(Duration::from_millis(1500), request).await;
    assert!(gave_up.is_err(), "the conversion was still running");
    let scratch = state.previews.cache.scratch_dir().to_path_buf();
    common::eventually(8, "the scratch space to be empty", || {
        std::fs::read_dir(&scratch).unwrap().next().is_none()
    })
    .await;
    assert_eq!(
        state.previews.office_slots.available_permits(),
        1,
        "the conversion slot is free again"
    );
    env.finish().await;
}
