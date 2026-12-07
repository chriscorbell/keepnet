//! End-to-end tests: the real agent library against a fake hub.

mod support;

use keepnet_agent::{AgentConfig, JoinOptions, Timings};
use keepnet_proto::agent::CAP_DETAILS;
use keepnet_proto::agent::hash::CAP_HASH;
use keepnet_proto::agent::partials::CAP_PARTIALS;
use keepnet_proto::agent::write::CAP_FS_WRITE;
use keepnet_proto::agent::{
    AgentEvent, AgentMessage, AgentRequest, CAP_FS_READ, CAP_INDEX, DIR_CHUNK_ENTRIES, HubMessage,
    RequestFrame, ResponseResult,
};
use keepnet_proto::{EntryKind, ErrorCode, PROTOCOL_VERSION};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use support::{AgentConn, FakeHub, JOIN_TOKEN, Sandbox, ToAgent};
use tokio_util::sync::CancellationToken;

struct RunningAgent {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl RunningAgent {
    async fn stop(self) {
        self.shutdown.cancel();
        let res = tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("run() did not stop after shutdown")
            .unwrap();
        res.unwrap();
    }
}

fn fast_timings() -> Timings {
    Timings {
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        stable_after: Duration::from_secs(30),
        rejected_retry: Duration::from_millis(100),
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(60),
        volumes_interval: Duration::from_secs(60),
        partial_grace: keepnet_agent::ops::write::partials::GRACE,
    }
}

async fn enroll(hub: &FakeHub, sb: &Sandbox) {
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), opts)
        .await
        .expect("join failed");
}

fn spawn_agent(sb: &Sandbox, timings: Option<Timings>) -> RunningAgent {
    let shutdown = CancellationToken::new();
    let path = sb.config_path();
    let token = shutdown.clone();
    let task = tokio::spawn(async move {
        match timings {
            Some(t) => keepnet_agent::run_with_timings(&path, token, t).await,
            None => keepnet_agent::run(&path, token).await,
        }
    });
    RunningAgent { shutdown, task }
}

/// Enrolls, starts the agent and waits for its connection.
async fn connected(timings: Option<Timings>) -> (FakeHub, Sandbox, RunningAgent, AgentConn) {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    let agent = spawn_agent(&sb, timings);
    let conn = hub.accept().await;
    (hub, sb, agent, conn)
}

/// The wire path of a native one (`/C:/Users/...` on Windows).
fn s(p: &Path) -> String {
    keepnet_agent::paths::native_to_wire(keepnet_agent::paths::Flavor::CURRENT, p.to_str().unwrap())
        .unwrap()
}

#[tokio::test]
async fn join_writes_a_private_config() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    let resp = keepnet_agent::join(
        &hub.url(),
        &format!("  {JOIN_TOKEN}\n"),
        &sb.config_path(),
        opts,
    )
    .await
    .unwrap();
    assert_eq!(resp.node_name, "node-a");
    let cfg = AgentConfig::load(&sb.config_path()).unwrap();
    assert_eq!(cfg.hub_url, hub.url());
    assert_eq!(cfg.node_id, "node-1");
    assert_eq!(cfg.credential, resp.credential);
    assert!(cfg.allow_insecure_http);

    let sent = hub.shared.joins.lock().unwrap()[0].clone();
    assert_eq!(sent.token, JOIN_TOKEN);
    assert_eq!(sent.os, std::env::consts::OS);
    assert_eq!(sent.arch, std::env::consts::ARCH);
    assert_eq!(sent.protocol_version, PROTOCOL_VERSION);
    assert!(!sent.hostname.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&sb.config_path()), 0o600);
        assert_eq!(mode(sb.config_path().parent().unwrap()), 0o700);
    }
}

#[tokio::test]
async fn rejoin_keeps_read_only_paths() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.read_only_paths = vec!["/srv/data/backup".into()];
    cfg.save(&sb.config_path()).unwrap();
    hub.set_credential("kac_node-1.secret-two");
    enroll(&hub, &sb).await;
    let cfg = AgentConfig::load(&sb.config_path()).unwrap();
    assert_eq!(cfg.credential, "kac_node-1.secret-two");
    assert_eq!(cfg.read_only_paths, ["/srv/data/backup"]);
}

#[tokio::test]
async fn join_errors_are_clear() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let opts = || JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };

    let err = keepnet_agent::join(&hub.url(), "kjt_wrong", &sb.config_path(), opts())
        .await
        .unwrap_err();
    let text = format!("{err:#}");
    assert!(
        text.contains("join token is unknown, used or expired"),
        "{text}"
    );
    assert!(!sb.config_path().exists(), "no config on failure");

    // Plain http needs the explicit flag...
    let err = keepnet_agent::join(
        &hub.url(),
        JOIN_TOKEN,
        &sb.config_path(),
        JoinOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("plain http"), "{err:#}");
    // ... and only works on loopback.
    let err = keepnet_agent::join(
        "http://hub.example.lan",
        JOIN_TOKEN,
        &sb.config_path(),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("plain http"), "{err:#}");
    assert!(!sb.config_path().exists());

    // Nothing listens here.
    let err = keepnet_agent::join("http://127.0.0.1:1", JOIN_TOKEN, &sb.config_path(), opts())
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("cannot reach the hub"),
        "{err:#}"
    );

    // A CA file that isn't PEM.
    let bad_ca = sb.dir.path().join("bad.pem");
    std::fs::write(&bad_ca, "nope").unwrap();
    let o = JoinOptions {
        allow_insecure_http: true,
        ca_cert: Some(bad_ca),
    };
    assert!(
        keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), o)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn run_without_a_config_fails_fast() {
    let sb = Sandbox::new();
    let err = keepnet_agent::run(&sb.config_path(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("keepnet-agent join"), "{err:#}");
}

#[tokio::test]
async fn hello_and_liveness() {
    let (_hub, _sb, agent, conn) = connected(None).await;
    assert_eq!(conn.hello.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        conn.hello.capabilities,
        [
            CAP_FS_READ,
            CAP_INDEX,
            CAP_FS_WRITE,
            CAP_HASH,
            CAP_PARTIALS,
            CAP_DETAILS
        ]
    );
    assert_eq!(conn.hello.os, std::env::consts::OS);
    assert_eq!(conn.hello.arch, std::env::consts::ARCH);
    assert_eq!(conn.hello.agent_version, keepnet_proto::VERSION);
    assert!(!conn.hello.hostname.is_empty());

    // The agent answers the hub's pings.
    conn.send(ToAgent::Ping);
    let deadline = Instant::now() + Duration::from_secs(5);
    while conn.pongs.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "no pong");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    agent.stop().await;
}

#[tokio::test]
async fn hello_carries_start_path_and_places() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    let data = sb.data();
    std::fs::create_dir_all(data.join("media")).unwrap();
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.start_path = Some(data.to_str().unwrap().to_string());
    cfg.default_places = false;
    cfg.places = vec![keepnet_agent::config::PlaceConfig {
        name: "Media".into(),
        path: data.join("media").to_str().unwrap().to_string(),
    }];
    cfg.save(&sb.config_path()).unwrap();
    let agent = spawn_agent(&sb, None);
    let conn = hub.accept().await;

    assert_eq!(conn.hello.start_path, Some(s(&data)));
    assert_eq!(conn.hello.places.len(), 1, "{:?}", conn.hello.places);
    assert_eq!(conn.hello.places[0].name, "Media");
    assert_eq!(conn.hello.places[0].path, s(&data.join("media")));
    assert_eq!(
        conn.hello.places[0].kind,
        keepnet_proto::fs::PlaceKind::Custom
    );
    agent.stop().await;
}

#[tokio::test]
async fn rejoin_keeps_start_path_and_places() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    // Native paths the OS accepts (they needn't exist).
    let data = sb.data();
    cfg.start_path = Some(data.to_str().unwrap().to_string());
    cfg.default_places = false;
    cfg.places = vec![keepnet_agent::config::PlaceConfig {
        name: "Media".into(),
        path: data.join("media").to_str().unwrap().to_string(),
    }];
    cfg.save(&sb.config_path()).unwrap();
    hub.set_credential("kac_node-1.secret-two");
    enroll(&hub, &sb).await;
    let after = AgentConfig::load(&sb.config_path()).unwrap();
    assert_eq!(after.start_path, cfg.start_path);
    assert_eq!(after.places, cfg.places);
    assert!(!after.default_places);
}

#[tokio::test]
async fn listing_stat_and_errors() {
    let (_hub, sb, agent, mut conn) = connected(None).await;
    let data = sb.data();
    std::fs::write(data.join("a.txt"), b"hello").unwrap();
    std::fs::write(data.join(".dot"), b"").unwrap();
    // On Windows a file is hidden by its attribute, not by a leading dot.
    #[cfg(windows)]
    assert!(
        std::process::Command::new("attrib")
            .arg("+h")
            .arg(data.join(".dot"))
            .status()
            .unwrap()
            .success()
    );
    std::fs::create_dir(data.join("sub")).unwrap();
    std::fs::write(data.join("sub").join("deep.mp4"), b"x").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(data.join("a.txt"), data.join("link")).unwrap();
        std::os::unix::fs::symlink(data.join("nowhere"), data.join("broken")).unwrap();
    }

    let chunks = conn.list(&s(&data)).await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert!(!chunks[0].0, "single chunk has more=false");
    let entries = &chunks[0].1;
    let get = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
    assert_eq!(get("a.txt").size, 5);
    assert_eq!(get("a.txt").kind, EntryKind::File);
    assert_eq!(get("a.txt").path, format!("{}/a.txt", s(&data)));
    assert!(get(".dot").hidden);
    assert_eq!(get("sub").kind, EntryKind::Dir);
    #[cfg(unix)]
    {
        assert!(get("link").is_symlink);
        assert_eq!(get("link").kind, EntryKind::File);
        assert_eq!(get("link").size, 5);
        assert!(get("broken").is_symlink);
        assert_eq!(get("broken").kind, EntryKind::Other);
    }

    let deep = conn.list_all(&format!("{}/sub", s(&data))).await;
    assert_eq!(deep.len(), 1);
    assert_eq!(deep[0].category, keepnet_proto::FileCategory::Video);

    let st = conn.stat(&format!("{}/a.txt", s(&data))).await.unwrap();
    assert_eq!((st.size, st.kind), (5, EntryKind::File));
    assert!(st.mtime_ms.is_some());
    let st = conn.stat(&s(&data)).await.unwrap();
    assert_eq!(st.kind, EntryKind::Dir);

    // Errors.
    let missing = format!("{}/missing", s(&data));
    assert_eq!(
        conn.stat(&missing).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        conn.list(&missing).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let file = format!("{}/a.txt", s(&data));
    assert_eq!(
        conn.list(&file).await.unwrap_err().code,
        ErrorCode::NotADirectory
    );
    for bad in ["relative/path", "/a/../b", "/a/./b", ""] {
        assert_eq!(
            conn.list(bad).await.unwrap_err().code,
            ErrorCode::InvalidRequest,
            "{bad:?}"
        );
        assert_eq!(
            conn.stat(bad).await.unwrap_err().code,
            ErrorCode::InvalidRequest,
            "{bad:?}"
        );
    }
    agent.stop().await;
}

#[tokio::test]
async fn big_listings_arrive_in_chunks() {
    let (_hub, sb, agent, mut conn) = connected(None).await;
    let dir = sb.data().join("big");
    std::fs::create_dir(&dir).unwrap();
    let total = DIR_CHUNK_ENTRIES * 2 + 500;
    for i in 0..total {
        std::fs::write(dir.join(format!("file-{i:05}.txt")), b"").unwrap();
    }
    let chunks = conn.list(&s(&dir)).await.unwrap();
    let sizes: Vec<_> = chunks.iter().map(|(_, e)| e.len()).collect();
    assert_eq!(sizes, [DIR_CHUNK_ENTRIES, DIR_CHUNK_ENTRIES, 500]);
    let flags: Vec<_> = chunks.iter().map(|(more, _)| *more).collect();
    assert_eq!(flags, [true, true, false]);
    let mut names: Vec<_> = chunks
        .into_iter()
        .flat_map(|(_, e)| e)
        .map(|e| e.name)
        .collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), total);

    // An empty folder is one empty, final chunk.
    let empty = sb.data().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let chunks = conn.list(&s(&empty)).await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert!(!chunks[0].0 && chunks[0].1.is_empty());
    agent.stop().await;
}

#[tokio::test]
async fn ten_thousand_entries_list_quickly() {
    let (_hub, sb, agent, mut conn) = connected(None).await;
    let dir = sb.data().join("ten-k");
    std::fs::create_dir(&dir).unwrap();
    for i in 0..10_000 {
        std::fs::write(dir.join(format!("photo-{i:05}.jpg")), b"x").unwrap();
    }
    // Warm the cache once, then time it.
    conn.list_all(&s(&dir)).await;
    let start = Instant::now();
    let entries = conn.list_all(&s(&dir)).await;
    let elapsed = start.elapsed();
    assert_eq!(entries.len(), 10_000);
    eprintln!("listing 10,000 entries took {elapsed:?}");
    // The product target is 300 ms in release builds; allow slack for debug.
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    agent.stop().await;
}

#[tokio::test]
async fn range_reads() {
    let (_hub, sb, agent, mut conn) = connected(None).await;
    let data: Vec<u8> = (0..=255u8).cycle().take(1_000_000).collect();
    let file = sb.data().join("blob.bin");
    std::fs::write(&file, &data).unwrap();
    let p = s(&file);

    // Whole file.
    let (started, got) = conn.read_range(&p, 0, None).await.unwrap();
    assert_eq!((started.size, started.length), (1_000_000, 1_000_000));
    assert!(started.mtime_ms.is_some());
    assert!(got.complete);
    assert_eq!(got.content_length, Some(1_000_000));
    assert_eq!(got.bytes, data);

    // Slices at several offsets.
    for (offset, length) in [
        (0u64, 1u64),
        (1, 10),
        (65_536, 300_000),
        (999_999, 1),
        (123_456, 7),
    ] {
        let (started, got) = conn.read_range(&p, offset, Some(length)).await.unwrap();
        assert_eq!(started.length, length);
        assert_eq!(got.content_length, Some(length));
        let o = offset as usize;
        assert_eq!(got.bytes, &data[o..o + length as usize], "offset {offset}");
    }

    // Open-ended from an offset, and a length longer than what's left.
    let (started, got) = conn.read_range(&p, 999_000, None).await.unwrap();
    assert_eq!(started.length, 1000);
    assert_eq!(got.bytes, &data[999_000..]);
    let (started, got) = conn.read_range(&p, 999_990, Some(5000)).await.unwrap();
    assert_eq!(started.length, 10);
    assert_eq!(got.bytes, &data[999_990..]);

    // Exactly at EOF: nothing to send.
    let (started, got) = conn.read_range(&p, 1_000_000, None).await.unwrap();
    assert_eq!(started.length, 0);
    assert!(got.bytes.is_empty());
    assert!(got.complete);

    // Out of range.
    let err = conn.read_range(&p, 1_000_001, None).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::RangeNotSatisfiable);

    // Other failures come back as errors, not uploads.
    let err = conn
        .read_range(&s(&sb.data()), 0, None)
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::IsADirectory);
    let err = conn
        .read_range(&format!("{}/nope", s(&sb.data())), 0, None)
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::NotFound);
    let err = conn
        .read_range("../etc/passwd", 0, None)
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::InvalidRequest);

    // An empty file.
    let empty = sb.data().join("empty.bin");
    std::fs::write(&empty, b"").unwrap();
    let (started, got) = conn.read_range(&s(&empty), 0, None).await.unwrap();
    assert_eq!((started.size, started.length), (0, 0));
    assert!(got.bytes.is_empty());
    agent.stop().await;
}

#[tokio::test]
async fn many_seeks_in_a_row() {
    let (_hub, sb, agent, mut conn) = connected(None).await;
    let data: Vec<u8> = (0..4_000_000u32).map(|i| (i % 251) as u8).collect();
    let file = sb.data().join("video.bin");
    std::fs::write(&file, &data).unwrap();
    for i in 0..40u64 {
        let offset = (i * 97_003) % 3_900_000;
        let (_, got) = conn
            .read_range(&s(&file), offset, Some(50_000))
            .await
            .unwrap();
        let o = offset as usize;
        assert_eq!(got.bytes, &data[o..o + 50_000]);
    }
    agent.stop().await;
}

#[tokio::test]
async fn a_slow_read_does_not_block_listing_and_can_be_cancelled() {
    let (hub, sb, agent, mut conn) = connected(None).await;
    // 32 MiB at 40 ms per 256 KiB chunk would take ~5 s if left alone.
    let file = sb.data().join("huge.bin");
    std::fs::write(&file, vec![7u8; 32 << 20]).unwrap();
    hub.shared.chunk_delay_ms.store(40, Ordering::SeqCst);

    let (read_id, pending) = conn.start_read(&s(&file), 0, None);
    let started = conn.next_frame().await;
    assert_eq!(started.id, read_id);

    // Listing is answered while the upload is still going.
    let t = Instant::now();
    let entries = conn.list_all(&s(&sb.data())).await;
    assert!(entries.iter().any(|e| e.name == "huge.bin"));
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    assert!(pending.progress.load(Ordering::SeqCst) < 32 << 20);

    // Cancel: the agent stops uploading and drops the connection.
    conn.send(ToAgent::Msg(HubMessage::Cancel { id: read_id }));
    let seen_at_cancel = pending.progress.load(Ordering::SeqCst);
    let result = tokio::time::timeout(Duration::from_secs(5), pending.rx).await;
    match result {
        Ok(Ok(r)) => assert!(!r.complete || (r.bytes.len() as u64) < 32 << 20),
        Ok(Err(_)) => {} // the handler was dropped with the connection
        Err(_) => panic!("the upload kept going after Cancel"),
    }
    assert!(seen_at_cancel < 32 << 20);

    // The connection is still healthy afterwards.
    assert!(conn.stat(&s(&file)).await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn a_reused_request_id_is_rejected_without_disturbing_the_first() {
    let (hub, sb, agent, mut conn) = connected(None).await;
    let file = sb.data().join("big.bin");
    std::fs::write(&file, vec![1u8; 8 << 20]).unwrap();
    hub.shared.chunk_delay_ms.store(30, Ordering::SeqCst);

    let (read_id, pending) = conn.start_read(&s(&file), 0, None);
    let started = conn.next_frame().await;
    assert_eq!(started.id, read_id);

    // The same id again while the first is still uploading.
    conn.send(ToAgent::Msg(HubMessage::Request(RequestFrame {
        id: read_id,
        request: AgentRequest::Stat {
            path: s(&sb.data()),
        },
    })));
    let rejected = conn.next_frame().await;
    assert_eq!((rejected.id, rejected.more), (read_id, false));
    match rejected.result {
        ResponseResult::Err(e) => assert_eq!(e.code, ErrorCode::InvalidRequest),
        other => panic!("expected InvalidRequest, got {other:?}"),
    }

    // The first request carries on and finishes.
    hub.shared.chunk_delay_ms.store(0, Ordering::SeqCst);
    let result = pending.finish().await;
    assert!(result.complete);
    assert_eq!(result.bytes.len(), 8 << 20);
    agent.stop().await;
}

#[tokio::test]
async fn hub_that_no_longer_wants_the_bytes_gets_no_error() {
    // 410 from the transfer endpoint: the agent logs it and carries on.
    let (_hub, sb, agent, mut conn) = connected(None).await;
    let file = sb.data().join("f.bin");
    std::fs::write(&file, b"abc").unwrap();
    // No transfer is registered, so the fake hub answers 410.
    let id = conn.start(AgentRequest::ReadRange {
        transfer_id: "unknown".into(),
        path: s(&file),
        offset: 0,
        length: None,
    });
    let frames = conn.collect(id).await;
    assert_eq!(frames.len(), 1);
    assert!(conn.stat(&s(&file)).await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn unknown_requests_get_unsupported() {
    let (_hub, _sb, agent, mut conn) = connected(None).await;
    conn.send(ToAgent::Raw(
        r#"{"type":"request","id":900,"request":{"op":"teleport","path":"/"}}"#.into(),
    ));
    let f = conn.next_frame().await;
    assert_eq!(f.id, 900);
    match f.result {
        keepnet_proto::agent::ResponseResult::Err(e) => assert_eq!(e.code, ErrorCode::Unsupported),
        other => panic!("{other:?}"),
    }
    // Unknown message types and garbage are ignored.
    conn.send(ToAgent::Raw(r#"{"type":"future_thing","x":1}"#.into()));
    conn.send(ToAgent::Raw("not json".into()));
    conn.send(ToAgent::Raw(
        r#"{"type":"request","request":{"op":"x"}}"#.into(),
    ));
    assert!(conn.stat("/").await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn volumes_request() {
    let (_hub, _sb, agent, mut conn) = connected(None).await;
    let volumes = conn.volumes().await;
    for v in &volumes {
        assert!(v.mount_point.starts_with('/'));
        assert!(v.total_bytes > 0);
        assert_eq!(v.used_bytes + v.free_bytes, v.total_bytes);
    }
    let mount_points: Vec<_> = volumes.iter().map(|v| v.mount_point.as_str()).collect();
    eprintln!("volumes: {mount_points:?}");
    for pseudo in ["/proc", "/sys", "/dev", "/run"] {
        assert!(!mount_points.contains(&pseudo), "{pseudo} listed");
    }
    let mut unique = mount_points.clone();
    unique.dedup();
    assert_eq!(unique.len(), mount_points.len(), "duplicate mount points");
    agent.stop().await;
}

#[tokio::test]
async fn reconnects_after_the_socket_drops() {
    let (hub, _sb, agent, conn) = connected(None).await;
    let started = Instant::now();
    conn.send(ToAgent::Drop);
    drop(conn);
    // Default backoff starts at 1 s (+-20 %).
    let mut again = hub
        .accept_within(Duration::from_secs(5))
        .await
        .expect("the agent didn't reconnect");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(700),
        "reconnected too fast: {waited:?}"
    );
    assert!(again.stat("/").await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn reconnect_rereads_the_config() {
    let (hub, sb, agent, conn) = connected(Some(fast_timings())).await;
    // Re-enroll: new credential, accepted by the hub from now on.
    hub.set_credential("kac_node-1.rotated");
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.credential = "kac_node-1.rotated".into();
    cfg.save(&sb.config_path()).unwrap();
    conn.send(ToAgent::Drop);
    drop(conn);
    let mut again = hub
        .accept_within(Duration::from_secs(5))
        .await
        .expect("no reconnect");
    assert!(again.stat("/").await.is_ok());
    assert_eq!(
        hub.shared.seen_credentials.lock().unwrap().last().unwrap(),
        "kac_node-1.rotated"
    );
    agent.stop().await;
}

#[tokio::test]
async fn rejected_credentials_are_retried() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    hub.shared.reject_next.store(3, Ordering::SeqCst);
    let agent = spawn_agent(&sb, Some(fast_timings()));
    let mut conn = hub
        .accept_within(Duration::from_secs(10))
        .await
        .expect("never connected");
    assert!(hub.shared.connect_attempts.load(Ordering::SeqCst) >= 4);
    assert!(conn.stat("/").await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn close_codes_lead_to_reconnects() {
    let (hub, _sb, agent, conn) = connected(Some(fast_timings())).await;
    let mut conn = conn;
    for code in [4003u16, 4001, 4002, 1012] {
        conn.send(ToAgent::Close(code));
        drop(conn);
        conn = hub
            .accept_within(Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("no reconnect after close code {code}"));
        assert!(conn.stat("/").await.is_ok());
    }
    agent.stop().await;
}

#[tokio::test]
async fn goodbye_then_close_is_understood() {
    let (hub, _sb, agent, conn) = connected(Some(fast_timings())).await;
    conn.send(ToAgent::Msg(HubMessage::Goodbye(
        keepnet_proto::ErrorBody::new(ErrorCode::Forbidden, "revoked"),
    )));
    conn.send(ToAgent::Close(4001));
    drop(conn);
    // Rejected: retried on the (shortened) rejected interval.
    let mut again = hub
        .accept_within(Duration::from_secs(5))
        .await
        .expect("no retry");
    assert!(again.stat("/").await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn silent_hub_is_dropped_after_the_idle_timeout() {
    let mut t = fast_timings();
    t.idle_timeout = Duration::from_millis(400);
    let (hub, _sb, agent, _conn) = connected(Some(t)).await;
    // The fake hub never pings, so the agent must give up and reconnect.
    let started = Instant::now();
    let mut again = hub
        .accept_within(Duration::from_secs(5))
        .await
        .expect("no reconnect");
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert!(again.stat("/").await.is_ok());
    agent.stop().await;
}

#[tokio::test]
async fn shutdown_closes_politely() {
    let (_hub, _sb, agent, mut conn) = connected(None).await;
    // Make sure the handshake is complete on the agent's side first.
    assert!(conn.stat("/").await.is_ok());
    let closed = conn.closed_by_agent.clone();
    let started = Instant::now();
    agent.stop().await;
    assert!(started.elapsed() < Duration::from_secs(3));
    let deadline = Instant::now() + Duration::from_secs(2);
    while closed.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the hub never saw a close frame");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn shutdown_while_the_hub_is_unreachable() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    drop(hub); // nothing listens any more
    let agent = spawn_agent(&sb, None);
    tokio::time::sleep(Duration::from_millis(300)).await;
    agent.stop().await;
}

#[tokio::test]
async fn volume_events_are_pushed_when_things_change() {
    // With a short interval the watcher runs; on a quiet machine nothing
    // changes, so an event is optional. This mostly proves the watcher keeps
    // the connection healthy.
    let mut t = fast_timings();
    t.volumes_interval = Duration::from_millis(100);
    let (_hub, _sb, agent, mut conn) = connected(Some(t)).await;
    let event = conn.next_event_within(Duration::from_millis(600)).await;
    if let Some(AgentMessage::Event(AgentEvent::Volumes { volumes })) = event {
        assert!(!volumes.is_empty());
    }
    assert!(conn.stat("/").await.is_ok());
    agent.stop().await;
}

/// The places the agent reports follow Full Disk Access while it stays
/// connected: protected folders are left out until the grant, then sent in a
/// `places` event, and again when the grant goes away. (The rules are macOS's;
/// the test forces them on any OS with a home folder of its own.)
#[tokio::test]
async fn places_are_sent_again_when_full_disk_access_changes() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    enroll(&hub, &sb).await;
    let home = std::fs::canonicalize(sb.data()).unwrap().join("home");
    let docs = home.join("Documents");
    let media = sb.data().join("media");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::create_dir_all(&media).unwrap();
    let wire = |p: &Path| {
        keepnet_agent::paths::native_to_wire(keepnet_agent::paths::Flavor::CURRENT, s(p)).unwrap()
    };
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.index.enabled = false;
    cfg.default_places = false;
    cfg.start_path = Some(s(&docs).to_string());
    cfg.places = vec![
        keepnet_agent::config::PlaceConfig {
            name: "Docs".into(),
            path: s(&docs).to_string(),
        },
        keepnet_agent::config::PlaceConfig {
            name: "Media".into(),
            path: s(&media).to_string(),
        },
    ];
    cfg.save(&sb.config_path()).unwrap();

    let guard = keepnet_agent::tcc::force_policy_for_tests(&home, false);
    let mut t = fast_timings();
    t.volumes_interval = Duration::from_millis(100);
    let agent = spawn_agent(&sb, Some(t));
    let mut conn = hub.accept().await;

    // The hello leaves the protected folder out.
    assert_eq!(conn.hello.start_path, None);
    let names: Vec<_> = conn.hello.places.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Media"]);

    // Nothing changed: nothing is sent, however often the watcher looks.
    assert!(
        conn.next_places_within(Duration::from_millis(500))
            .await
            .is_none()
    );

    // The grant appears.
    guard.set_granted(true);
    let (home_path, start_path, places) = conn
        .next_places_within(Duration::from_secs(5))
        .await
        .expect("no places event after the grant");
    assert_eq!(
        home_path, conn.hello.home_path,
        "the home folder is unchanged"
    );
    assert_eq!(start_path, Some(wire(&docs)));
    let got: Vec<_> = places
        .iter()
        .map(|p| (p.name.as_str(), p.path.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("Docs", wire(&docs).as_str()),
            ("Media", wire(&media).as_str())
        ]
    );
    assert!(
        conn.next_places_within(Duration::from_millis(500))
            .await
            .is_none(),
        "the same places are not sent twice"
    );

    // The grant is taken away: back to what the hello said.
    guard.set_granted(false);
    let (_, start_path, places) = conn
        .next_places_within(Duration::from_secs(5))
        .await
        .expect("no places event after the grant went away");
    assert_eq!(start_path, None);
    let names: Vec<_> = places.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Media"]);

    // The connection kept serving the whole time.
    assert!(conn.stat("/").await.is_ok());
    agent.stop().await;
    drop(guard);
}
