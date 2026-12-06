//! Folder listing speed through the hub API with a real agent on loopback.
//!
//! Target: listing a 10,000-entry folder takes under 300 ms on a LAN. The
//! hub and the agent run in this process; the request goes through the HTTP
//! API exactly like the browser's, so the time covers the HTTP request, the
//! hub-to-agent round trip over the agent's WebSocket, the directory read on
//! the agent, JSON encoding on both hops and the response body.
//!
//! * `listing_a_10k_folder_stays_in_bounds` runs with `cargo test` (debug
//!   build) and only guards against a gross regression: 2 s, many times the
//!   target, so a loaded machine can't fail it.
//! * `bench_listing_a_10k_folder` is ignored; `scripts/bench-list.sh` runs it
//!   in release mode and prints the median and p95 of many runs. Set
//!   `KEEPNET_BENCH_RUNS` to change the number of runs (default 30).

mod common;

use common::agent::{AgentSetup, RealAgent};
use common::{Hub, within};
use keepnet_proto::api::ListResponse;
use std::path::Path;
use std::time::{Duration, Instant};

const ENTRIES: usize = 10_000;

/// A folder of 10,000 entries that look like a photo or document folder: a
/// few sub-folders, mixed extensions, some long and non-ASCII names.
fn populate(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let exts = [
        "jpg", "png", "pdf", "txt", "mp4", "docx", "md", "zip", "heic", "csv",
    ];
    for i in 0..ENTRIES {
        if i % 500 == 0 {
            std::fs::create_dir(dir.join(format!("Album {i:05}"))).unwrap();
            continue;
        }
        let name = match i % 7 {
            0 => format!("Résumé draft {i:05}.{}", exts[i % exts.len()]),
            1 => format!("IMG_{i:05}.{}", exts[i % exts.len()]),
            2 => format!(
                "quarterly report with a rather long descriptive name {i:05}.{}",
                exts[i % exts.len()]
            ),
            _ => format!("file-{i:05}.{}", exts[i % exts.len()]),
        };
        std::fs::write(dir.join(name), b"x").unwrap();
    }
}

struct Setup {
    hub: Hub,
    cookie: String,
    agent: RealAgent,
    dir: String,
    _work: tempfile::TempDir,
}

async fn setup() -> Setup {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();
    let files = work.path().join("files");
    populate(&files.join("big"));
    let agent = RealAgent::start(&hub, &cookie, "node-a", &files, AgentSetup::default()).await;
    Setup {
        hub,
        cookie,
        agent,
        dir: files.join("big").to_str().unwrap().to_string(),
        _work: work,
    }
}

struct Timing {
    total: Duration,
    body_bytes: usize,
    entries: usize,
}

impl Setup {
    /// One listing request: send, read the whole body, parse the JSON.
    async fn list_once(&self) -> Timing {
        let started = Instant::now();
        let resp = within(
            30,
            "the listing",
            self.hub
                .req(
                    reqwest::Method::GET,
                    "/api/v1/nodes/node-a/list",
                    Some(&self.cookie),
                )
                .query(&[("path", self.dir.as_str())])
                .send(),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), 200);
        let bytes = resp.bytes().await.unwrap();
        let list: ListResponse = serde_json::from_slice(&bytes).unwrap();
        let total = started.elapsed();
        Timing {
            total,
            body_bytes: bytes.len(),
            entries: list.entries.len(),
        }
    }

    async fn finish(self) {
        self.agent.stop().await;
        self.hub.shutdown().await;
    }
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[i]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listing_a_10k_folder_stays_in_bounds() {
    let s = setup().await;
    // The first request after enrollment can include one-time work; take the
    // best of a few so a busy machine doesn't fail the check.
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let t = s.list_once().await;
        assert_eq!(t.entries, ENTRIES);
        best = best.min(t.total);
    }
    eprintln!("perf_list: best of 5 listings of {ENTRIES} entries: {best:?}");
    // The product target is 300 ms (release build, LAN). This bound is for a
    // debug build on a possibly loaded machine: it only catches a regression
    // of an order of magnitude.
    assert!(
        best < Duration::from_secs(2),
        "listing {ENTRIES} entries took {best:?}"
    );
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark: run scripts/bench-list.sh (release build)"]
async fn bench_listing_a_10k_folder() {
    let runs: usize = std::env::var("KEEPNET_BENCH_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let s = setup().await;
    let first = s.list_once().await;
    assert_eq!(first.entries, ENTRIES);
    let mut times = Vec::new();
    let mut body = 0;
    for _ in 0..runs {
        let t = s.list_once().await;
        assert_eq!(t.entries, ENTRIES);
        body = t.body_bytes;
        times.push(t.total);
    }
    times.sort();
    let mean = times.iter().sum::<Duration>() / times.len() as u32;
    println!("\n## perf_list: {ENTRIES} entries through the hub API (real agent, loopback)\n");
    println!("response body: {:.0} KiB", body as f64 / 1024.0);
    println!("first request: {:.1} ms", first.total.as_secs_f64() * 1e3);
    println!("{runs} further requests (warm page cache):");
    println!(
        "  min {:.1} ms, p50 {:.1} ms, mean {:.1} ms, p95 {:.1} ms, max {:.1} ms",
        times[0].as_secs_f64() * 1e3,
        percentile(&times, 0.5).as_secs_f64() * 1e3,
        mean.as_secs_f64() * 1e3,
        percentile(&times, 0.95).as_secs_f64() * 1e3,
        times[times.len() - 1].as_secs_f64() * 1e3,
    );
    s.finish().await;
}
