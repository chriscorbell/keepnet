//! Memory footprint of the real binary. Ignored by default (it needs Linux and
//! is only meaningful for release builds):
//! `cargo test --release -p keepnet-agent --test footprint -- --ignored --nocapture`

mod support;

use keepnet_agent::{AgentConfig, JoinOptions};
use keepnet_proto::agent::index::{IndexPhase, IndexSettings, IndexSyncMode};
use std::time::{Duration, Instant};
use support::{FakeHub, JOIN_TOKEN, Sandbox};

fn rss_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .expect("VmRSS")
}

/// CPU time (user + system) the process has used, in clock ticks.
fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // The command name may contain spaces; the fields start after its ")".
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split(' ').collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

#[tokio::test]
#[ignore = "Linux-only; run with --release"]
async fn idle_agent_stays_small() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), opts)
        .await
        .unwrap();

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_keepnet-agent"))
        .arg("run")
        .arg("--config")
        .arg(sb.config_path())
        .env("RUST_LOG", "warn")
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut conn = hub.accept().await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let idle = rss_kib(pid);

    // Do some work, then let it settle again.
    let dir = sb.data().join("many");
    std::fs::create_dir(&dir).unwrap();
    for i in 0..10_000 {
        std::fs::write(dir.join(format!("f{i}.txt")), b"x").unwrap();
    }
    let big = sb.data().join("big.bin");
    std::fs::write(&big, vec![1u8; 64 << 20]).unwrap();
    let entries = conn.list_all(dir.to_str().unwrap()).await;
    assert_eq!(entries.len(), 10_000);
    let (_, got) = conn
        .read_range(big.to_str().unwrap(), 0, None)
        .await
        .unwrap();
    assert_eq!(got.bytes.len(), 64 << 20);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let after = rss_kib(pid);

    eprintln!(
        "binary: {} bytes",
        std::fs::metadata(env!("CARGO_BIN_EXE_keepnet-agent"))
            .unwrap()
            .len()
    );
    eprintln!("idle RSS: {} MiB ({idle} KiB)", idle / 1024);
    eprintln!(
        "RSS after listing 10,000 entries and a 64 MiB read: {} MiB ({after} KiB)",
        after / 1024
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        idle < 30 * 1024,
        "idle RSS {idle} KiB is over the 30 MB target"
    );
}

/// Walks 100,000 generated files and reports memory and throughput. The hub
/// side acknowledges every batch like a real hub would.
#[tokio::test]
#[ignore = "Linux-only; run with --release"]
async fn walking_a_large_tree_stays_small_and_fast() {
    const DIRS: usize = 1000;
    const FILES_PER_DIR: usize = 100;
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), opts)
        .await
        .unwrap();
    let root = sb.data().join("big-tree");
    for d in 0..DIRS {
        let dir = root.join(format!("d{d:04}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..FILES_PER_DIR {
            std::fs::write(dir.join(format!("file-{f:03}.dat")), b"x").unwrap();
        }
    }
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.index.roots = vec![root.to_str().unwrap().to_string()];
    cfg.save(&sb.config_path()).unwrap();

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_keepnet-agent"))
        .arg("run")
        .arg("--config")
        .arg(sb.config_path())
        .env("RUST_LOG", "warn")
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut conn = hub.accept().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = rss_kib(pid);

    let started = Instant::now();
    let (_, mode) = conn
        .index_start(
            IndexSettings {
                ignore: vec!["node_modules/".into()],
                network_mounts: vec![],
            },
            None,
        )
        .await;
    assert_eq!(mode, IndexSyncMode::Full);
    let cpu_before = cpu_ticks(pid);
    let (mut peak, mut entries, mut batches) = (before, 0u64, 0u64);
    let finished = loop {
        let Some(b) = conn.next_batch(Duration::from_millis(100)).await else {
            peak = peak.max(rss_kib(pid));
            let done = conn
                .status
                .as_ref()
                .is_some_and(|s| s.phase == IndexPhase::Watching && s.last_full_scan_ms.is_some());
            if done {
                break started.elapsed();
            }
            assert!(
                started.elapsed() < Duration::from_secs(300),
                "the walk never finished"
            );
            continue;
        };
        batches += 1;
        entries += b.changes.iter().map(|c| c.weight() as u64).sum::<u64>();
        conn.ack(b.seq);
        if batches % 5 == 0 {
            peak = peak.max(rss_kib(pid));
        }
    };
    let cpu_walk = cpu_ticks(pid) - cpu_before;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after = rss_kib(pid);
    let status = conn.status.clone().unwrap();

    // Idle CPU and memory once the walk is done and the tree is only being
    // watched, sampled every second from /proc. KEEPNET_IDLE_SECS sets the
    // window (default 10 s; scripts/bench-agent.sh uses 60 s).
    let window: u64 = std::env::var("KEEPNET_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let ticks_per_sec = 100.0; // CLK_TCK is 100 on Linux
    let (t0, c0) = (Instant::now(), cpu_ticks(pid));
    let (mut idle_rss_max, mut idle_rss_sum, mut samples) = (0u64, 0u64, 0u64);
    let mut per_ten = Vec::new();
    let mut last = (Instant::now(), c0);
    for s in 1..=window {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let rss = rss_kib(pid);
        idle_rss_max = idle_rss_max.max(rss);
        idle_rss_sum += rss;
        samples += 1;
        if s % 10 == 0 || s == window {
            let c = cpu_ticks(pid);
            per_ten
                .push((c - last.1) as f64 / ticks_per_sec / last.0.elapsed().as_secs_f64() * 100.0);
            last = (Instant::now(), c);
        }
    }
    let idle_cpu =
        (cpu_ticks(pid) - c0) as f64 / ticks_per_sec / t0.elapsed().as_secs_f64() * 100.0;

    let total = (DIRS * FILES_PER_DIR + DIRS) as f64;
    eprintln!(
        "walked {entries} change weight in {batches} batches, {:.2}s",
        finished.as_secs_f64()
    );
    eprintln!(
        "throughput: {:.0} entries/s",
        total / finished.as_secs_f64()
    );
    eprintln!("walk CPU: {:.2}s", cpu_walk as f64 / ticks_per_sec);
    eprintln!(
        "RSS before: {} MiB, peak during the walk: {} MiB, settled after: {} MiB",
        before / 1024,
        peak / 1024,
        after / 1024
    );
    eprintln!(
        "watched folders: {}, unwatched: {}",
        status.watched_dirs, status.unwatched_dirs
    );
    eprintln!(
        "idle for {window}s after the walk: CPU {idle_cpu:.2}% (per 10 s: {}), RSS mean {} MiB, max {} MiB ({idle_rss_max} KiB)",
        per_ten
            .iter()
            .map(|c| format!("{c:.2}%"))
            .collect::<Vec<_>>()
            .join(" "),
        idle_rss_sum / samples.max(1) / 1024,
        idle_rss_max / 1024,
    );
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(entries as f64 >= total, "{entries} < {total}");
    assert!(after < 40 * 1024, "RSS after the walk: {after} KiB");
    // The product target: under 30 MB at idle with watchers on a big tree.
    assert!(
        idle_rss_max < 30 * 1024,
        "idle RSS after the walk: {idle_rss_max} KiB is over the 30 MB target"
    );
    assert!(peak < 100 * 1024, "peak RSS: {peak} KiB");
    assert!(idle_cpu < 1.0, "idle CPU {idle_cpu:.2}%");
}
