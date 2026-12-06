//! Memory footprint of the real binary. Ignored by default (it needs Linux and
//! is only meaningful for release builds):
//! `cargo test --release -p keepnet-agent --test footprint -- --ignored --nocapture`

mod support;

use keepnet_agent::JoinOptions;
use std::time::Duration;
use support::{FakeHub, JOIN_TOKEN, Sandbox};

fn rss_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .expect("VmRSS")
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
