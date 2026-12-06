//! Thumbnail latency through the hub: an uncached image, video poster and PDF
//! thumbnail, then the same thumbnails from the hub's cache.
//!
//! Target: a thumbnail shows about 500 ms after its tile scrolls into view
//! when it isn't cached; cached ones show immediately (the browser keeps them
//! under `Cache-Control: immutable`, and the hub serves a repeat from disk).
//!
//! The test needs the preview tools (libvips for images, ffmpeg for posters,
//! pdfium for PDFs; see `docs/previews.md`) and skips a kind whose tool is
//! missing, unless `KEEPNET_REQUIRE_TOOLS=1`. Run it with the container
//! script, which has them all:
//!
//! ```text
//! scripts/check-previews.sh -- --release --test perf_thumbs -- --ignored --nocapture
//! ```
//!
//! Method: for each kind there are `SAMPLES` different files (copies under
//! different names, so each has its own cache key). The first request for
//! each file is an uncached thumbnail: it goes hub -> agent (read the file) ->
//! tool -> WebP -> response. The same URLs are then requested again for the
//! cached timings, plus a conditional request that answers 304. The first
//! file of each kind is reported separately because it also pays for starting
//! the tool for the first time. Inputs: a generated 12-megapixel JPEG and a
//! generated 1080p H.264 video when ffmpeg is there (the small committed
//! fixtures otherwise), and the committed 2-page PDF.

mod common;

use common::agent::{AgentSetup, RealAgent};
use common::{Hub, within};
use keepnet_proto::api::{ListResponse, PreviewCapabilities, PreviewFeature};
use keepnet_proto::routes;
use reqwest::Method;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SAMPLES: usize = 8;

fn require_tools() -> bool {
    std::env::var("KEEPNET_REQUIRE_TOOLS").as_deref() == Ok("1")
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/previews")
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .and_then(|p| p.to_str().map(str::to_string))
        .is_some_and(|p| p.split(':').any(|d| Path::new(d).join(program).is_file()))
}

fn run(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// What a kind of thumbnail needs and the file names it uses.
struct Kind {
    label: &'static str,
    feature: PreviewFeature,
    /// `<stem>-<n>.<ext>` for each sample.
    stem: &'static str,
    ext: &'static str,
}

const KINDS: [Kind; 3] = [
    Kind {
        label: "image (12 MP JPEG)",
        feature: PreviewFeature::ImageThumbnails,
        stem: "photo",
        ext: "jpg",
    },
    Kind {
        label: "video poster (1080p H.264)",
        feature: PreviewFeature::VideoThumbnails,
        stem: "clip",
        ext: "mp4",
    },
    Kind {
        label: "PDF first page",
        feature: PreviewFeature::PdfThumbnails,
        stem: "doc",
        ext: "pdf",
    },
];

/// Makes the source file for `kind` in `dir`, as big as the tools here allow.
/// Returns what it made, for the report.
fn make_source(kind: &Kind, dir: &Path) -> (PathBuf, String) {
    let out = dir.join(format!("source-{}.{}", kind.stem, kind.ext));
    let o = out.to_str().unwrap();
    match kind.stem {
        "photo" => {
            // Noisy test pattern, so the JPEG is a realistic few MB.
            if on_path("ffmpeg")
                && run(
                    "ffmpeg",
                    &[
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-y",
                        "-f",
                        "lavfi",
                        "-i",
                        "testsrc2=size=4032x3024,noise=alls=25:allf=t+u",
                        "-frames:v",
                        "1",
                        "-q:v",
                        "3",
                        o,
                    ],
                )
            {
                let len = std::fs::metadata(&out).unwrap().len();
                return (out, format!("4032x3024 JPEG, {:.1} MB", len as f64 / 1e6));
            }
            std::fs::copy(fixtures().join("images/photo.jpg"), &out).unwrap();
            (out, "1200x600 fixture JPEG".into())
        }
        "clip" => {
            if on_path("ffmpeg")
                && run(
                    "ffmpeg",
                    &[
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-y",
                        "-f",
                        "lavfi",
                        "-i",
                        "testsrc2=size=1920x1080:rate=30:duration=10,noise=alls=10:allf=t",
                        "-c:v",
                        "libx264",
                        "-preset",
                        "veryfast",
                        "-pix_fmt",
                        "yuv420p",
                        "-movflags",
                        "+faststart",
                        o,
                    ],
                )
            {
                let len = std::fs::metadata(&out).unwrap().len();
                return (
                    out,
                    format!("1920x1080 H.264, 10 s, {:.1} MB", len as f64 / 1e6),
                );
            }
            std::fs::copy(fixtures().join("media/clip.mp4"), &out).unwrap();
            (out, "fixture clip".into())
        }
        _ => {
            std::fs::copy(fixtures().join("docs/two-pages.pdf"), &out).unwrap();
            (out, "2-page fixture PDF, 23 KB".into())
        }
    }
}

fn enc(path: &str) -> String {
    keepnet_proto::path::segments(path)
        .map(|s| {
            percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[i]
}

fn summary(mut v: Vec<f64>) -> String {
    if v.is_empty() {
        return "n/a".into();
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    format!(
        "p50 {:.0} ms, p95 {:.0} ms, max {:.0} ms (n={})",
        percentile(&v, 0.5),
        percentile(&v, 0.95),
        v[v.len() - 1],
        v.len()
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark: scripts/check-previews.sh -- --release --test perf_thumbs -- --ignored --nocapture"]
async fn thumbnail_latency_uncached_and_cached() {
    let hub = Hub::start_with(|c| {
        c.previews.worker_exe = Some(env!("CARGO_BIN_EXE_keepnet-hub").into());
        if let Some(lib) = std::env::var_os("KEEPNET_PDFIUM_LIB") {
            c.previews.pdfium_lib = Some(lib.into());
        }
    })
    .await;
    let cookie = hub.setup_owner().await;
    let caps: PreviewCapabilities = hub
        .get(routes::PREVIEW_CAPABILITIES, &cookie)
        .await
        .json()
        .await
        .unwrap();
    let kinds: Vec<&Kind> = KINDS
        .iter()
        .filter(|k| {
            let on = caps.enabled.contains(&k.feature);
            if !on {
                assert!(
                    !require_tools(),
                    "KEEPNET_REQUIRE_TOOLS=1 but {:?} is off",
                    k.feature
                );
                eprintln!("skipping {}: {:?} is off", k.label, k.feature);
            }
            on
        })
        .collect();
    if kinds.is_empty() {
        eprintln!("skipping: no preview tools here");
        hub.shutdown().await;
        return;
    }

    let work = tempfile::tempdir().unwrap();
    let files = work.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    let mut described = Vec::new();
    for kind in &kinds {
        let (source, what) = make_source(kind, work.path());
        for n in 0..SAMPLES {
            std::fs::copy(
                &source,
                files.join(format!("{}-{n}.{}", kind.stem, kind.ext)),
            )
            .unwrap();
        }
        described.push(what);
    }
    let agent = RealAgent::start(&hub, &cookie, "node-a", &files, AgentSetup::default()).await;

    // The version each URL carries, as the UI builds it: `<size>-<mtime_ms>`.
    let list: ListResponse = hub
        .req(Method::GET, "/api/v1/nodes/node-a/list", Some(&cookie))
        .query(&[("path", files.to_str().unwrap())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let version = |name: &str| {
        let e = list.entries.iter().find(|e| e.name == name).unwrap();
        format!("{}-{}", e.size, e.mtime_ms.unwrap_or(-1))
    };
    let url = |name: &str| {
        format!(
            "/api/v1/nodes/node-a/thumb/{}?v={}",
            enc(&format!("{}/{name}", files.to_str().unwrap())),
            version(name)
        )
    };

    println!(
        "\n## perf_thumbs: thumbnails through the hub (preview tools: {:?})\n",
        caps.enabled
    );
    for (kind, what) in kinds.iter().zip(&described) {
        let mut first = None;
        let mut uncached = Vec::new();
        let mut sizes = Vec::new();
        for n in 0..SAMPLES {
            let u = url(&format!("{}-{n}.{}", kind.stem, kind.ext));
            let started = Instant::now();
            let resp = within(120, "a thumbnail", hub.get(&u, &cookie)).await;
            let status = resp.status();
            let bytes = resp.bytes().await.unwrap();
            let t = ms(started.elapsed());
            assert_eq!(status, 200, "{}: {u}", kind.label);
            sizes.push(bytes.len());
            if n == 0 {
                first = Some(t);
            } else {
                uncached.push(t);
            }
        }
        // The same URLs again: now in the hub's cache.
        let mut cached = Vec::new();
        let mut revalidated = Vec::new();
        for round in 0..5 {
            for n in 0..SAMPLES {
                let u = url(&format!("{}-{n}.{}", kind.stem, kind.ext));
                let started = Instant::now();
                let resp = hub.get(&u, &cookie).await;
                let etag = resp.headers().get("etag").cloned();
                resp.bytes().await.unwrap();
                cached.push(ms(started.elapsed()));
                if round == 0 {
                    let started = Instant::now();
                    let resp = hub
                        .req(Method::GET, &u, Some(&cookie))
                        .header("if-none-match", etag.unwrap())
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(resp.status(), 304);
                    revalidated.push(ms(started.elapsed()));
                }
            }
        }
        println!("### {} - source: {what}", kind.label);
        println!("- thumbnail: {:.1} KiB WebP", sizes[0] as f64 / 1024.0);
        println!(
            "- uncached, first of its kind (tool starts cold): {:.0} ms",
            first.unwrap()
        );
        println!("- uncached, the rest: {}", summary(uncached.clone()));
        println!("- cached in the hub: {}", summary(cached.clone()));
        println!("- conditional request (304): {}", summary(revalidated));
        println!();
        // Generous bounds: this is a measurement, these catch a hang.
        assert!(
            uncached.iter().all(|t| *t < 10_000.0),
            "{}: an uncached thumbnail took over 10 s",
            kind.label
        );
        assert!(
            cached.iter().all(|t| *t < 1_000.0),
            "{}: a cached thumbnail took over 1 s",
            kind.label
        );
    }
    agent.stop().await;
    hub.shutdown().await;
}
