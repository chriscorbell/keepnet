//! The indexer end to end: the real agent library against the fake hub, always
//! with `[index] roots` pointing into a temp dir (never the real filesystem).

mod support;

use keepnet_agent::index::test_hooks;
use keepnet_agent::{AgentConfig, JoinOptions, Timings};
use keepnet_proto::EntryKind;
use keepnet_proto::agent::index::{
    DIR_STAMPS_CHUNK, INDEX_WINDOW, IndexChange, IndexCursor, IndexPhase, IndexRequest,
    IndexResponse, IndexSettings, IndexSyncMode,
};
use keepnet_proto::agent::{AgentRequest, CAP_INDEX, ResponseResult};
use keepnet_proto::{ErrorCode, FileEntry};
use std::path::{Path, PathBuf};
use std::time::Duration;
use support::mirror::{Mirror, disk_tree};
use support::{AgentConn, FakeHub, JOIN_TOKEN, Sandbox, ToAgent};
use tokio_util::sync::CancellationToken;

struct RunningAgent {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl RunningAgent {
    async fn stop(self) {
        self.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("run() did not stop after shutdown")
            .unwrap()
            .unwrap();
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

fn spawn_agent(sb: &Sandbox) -> RunningAgent {
    let shutdown = CancellationToken::new();
    let (path, token) = (sb.config_path(), shutdown.clone());
    let task =
        tokio::spawn(
            async move { keepnet_agent::run_with_timings(&path, token, fast_timings()).await },
        );
    RunningAgent { shutdown, task }
}

struct Env {
    hub: FakeHub,
    sb: Sandbox,
    root: PathBuf,
    agent: Option<RunningAgent>,
    conn: AgentConn,
}

/// Enrolls an agent whose index root is a fresh folder filled by `populate`.
async fn setup_with(populate: impl FnOnce(&Path), tweak: impl FnOnce(&mut AgentConfig)) -> Env {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), opts)
        .await
        .unwrap();
    let root = sb.data().join("tree");
    std::fs::create_dir_all(&root).unwrap();
    populate(&root);
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.index.roots = vec![root.to_str().unwrap().to_string()];
    tweak(&mut cfg);
    cfg.save(&sb.config_path()).unwrap();
    let agent = Some(spawn_agent(&sb));
    let conn = hub.accept().await;
    Env {
        hub,
        sb,
        root,
        agent,
        conn,
    }
}

async fn setup(populate: impl FnOnce(&Path)) -> Env {
    setup_with(populate, |_| {}).await
}

fn settings(ignore: &[&str]) -> IndexSettings {
    IndexSettings {
        ignore: ignore.iter().map(|s| s.to_string()).collect(),
        network_mounts: vec![],
    }
}

/// The wire path of a native one (`/C:/Users/...` on Windows).
fn s(p: &Path) -> String {
    keepnet_agent::paths::native_to_wire(keepnet_agent::paths::Flavor::CURRENT, p.to_str().unwrap())
        .unwrap()
}

fn write(p: &Path, body: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn small_tree(root: &Path) {
    write(&root.join("a.txt"), b"hello");
    write(&root.join("docs/b.md"), b"# b");
    write(&root.join("docs/2024/c.csv"), b"1,2,3");
    write(&root.join("node_modules/pkg/x.js"), b"x");
    std::fs::create_dir_all(root.join("empty")).unwrap();
}

/// How long a wait may last before the test calls it a hang. Far beyond what
/// a slow machine needs: the waits end when the thing they wait for happens,
/// not when a budget runs out.
const WAIT: Duration = Duration::from_secs(60);

/// A short window for checks that something does *not* happen. A slow machine
/// can only make these pass, never fail, and each is preceded by a wait that
/// proves the agent had every chance to do it.
const QUIET: Duration = Duration::from_millis(300);

/// Waits until `seen` holds (polling; `WAIT` is a hang).
async fn until(what: &str, seen: impl Fn() -> bool) {
    let limit = tokio::time::Instant::now() + WAIT;
    while !seen() {
        assert!(tokio::time::Instant::now() < limit, "never saw {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Applies batches until the mirror equals the folder on disk.
async fn converge(env: &mut Env, mirror: &mut Mirror, ignore: &[&str]) {
    let root = env.root.clone();
    let ok = env
        .conn
        .sync_until(mirror, WAIT, |m, _| {
            m.under(&root) == disk_tree(&root, ignore)
        })
        .await;
    if !ok {
        let want = disk_tree(&root, ignore);
        let got = mirror.under(&root);
        let missing: Vec<_> = want.keys().filter(|k| !got.contains_key(*k)).collect();
        let extra: Vec<_> = got.keys().filter(|k| !want.contains_key(*k)).collect();
        let differ: Vec<_> = want
            .iter()
            .filter(|(k, v)| got.get(*k).is_some_and(|g| g != *v))
            .map(|(k, _)| k)
            .collect();
        panic!(
            "index never matched the disk: missing {missing:?}, extra {extra:?}, differ {differ:?}"
        );
    }
}

/// `Start` with no cursor, then walk until the mirror matches and the agent
/// reports it is watching.
async fn first_sync(env: &mut Env, mirror: &mut Mirror, ignore: &[&str]) -> String {
    let (epoch, mode) = env.conn.index_start(settings(ignore), None).await;
    assert_eq!(mode, IndexSyncMode::Full);
    converge(env, mirror, ignore).await;
    let ok = env
        .conn
        .sync_until(mirror, WAIT, |_, st| {
            st.is_some_and(|s| s.phase == IndexPhase::Watching && s.last_full_scan_ms.is_some())
        })
        .await;
    assert!(
        ok,
        "never reached the watching phase: {:?}",
        env.conn.status
    );
    epoch
}

/// Acknowledges what arrives until `done` says the changes so far are enough.
async fn changes_until(
    conn: &mut AgentConn,
    mut done: impl FnMut(&[IndexChange]) -> bool,
) -> Vec<IndexChange> {
    let mut out = Vec::new();
    while !done(&out) {
        let b = conn
            .next_batch(WAIT)
            .await
            .unwrap_or_else(|| panic!("the changes never came: {out:?}"));
        conn.ack(b.seq);
        out.extend(b.changes);
    }
    out
}

/// The folders the changes list, in order.
fn listed_dirs(changes: &[IndexChange]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| match c {
            IndexChange::Listing { dir, .. } => Some(dir.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn advertises_the_index_capability() {
    let env = setup(|_| {}).await;
    assert!(env.conn.hello.capabilities.iter().any(|c| c == CAP_INDEX));
}

#[tokio::test]
async fn a_full_start_streams_batches_that_match_the_tree() {
    let mut env = setup(|root| {
        small_tree(root);
        // More than one listing part in one folder.
        for i in 0..2105 {
            write(&root.join(format!("big/f{i:05}.txt")), b"x");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("docs"), root.join("link-to-docs")).unwrap();
            std::os::unix::fs::symlink(root.join("nowhere"), root.join("dangling")).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(root.join("docs"), root.join("link-to-docs"))
                .unwrap();
            std::os::windows::fs::symlink_file(root.join("nowhere"), root.join("dangling"))
                .unwrap();
        }
    })
    .await;
    let mut mirror = Mirror::new();
    let epoch = first_sync(&mut env, &mut mirror, &["node_modules"]).await;

    assert_eq!(epoch.len(), 32, "{epoch}");
    let (e, seq) = mirror.cursor.clone().unwrap();
    assert_eq!(e, epoch);
    assert!(seq >= 3, "{seq}");
    assert_eq!(mirror.batches, seq, "seq numbers run 1, 2, 3, ...");
    assert!(mirror.gaps.is_empty(), "{:?}", mirror.gaps);
    // Ignored names are absent; links are entries, never descended.
    let under = mirror.under(&env.root);
    assert!(!under.keys().any(|k| k.contains("node_modules")));
    assert_eq!(under["link-to-docs"], (EntryKind::Dir, 0));
    assert!(!under.keys().any(|k| k.starts_with("link-to-docs/")));
    assert_eq!(under["dangling"].0, EntryKind::Other);
    assert!(mirror.entries[&s(&env.root.join("link-to-docs"))].symlink);
    // Folders were marked as listed, with the mtime read before the listing.
    assert!(mirror.listed[&s(&env.root)].is_some());
    assert!(mirror.listed.contains_key(&s(&env.root.join("big"))));
    // The ancestors of the root are there so offline browsing can reach it.
    let mut p = env.root.parent();
    while let Some(dir) = p {
        if dir == Path::new("/") {
            break;
        }
        assert!(
            mirror.entries.contains_key(&s(dir)),
            "missing ancestor {dir:?}"
        );
        assert!(
            !mirror.listed.contains_key(&s(dir)),
            "ancestors aren't listed"
        );
        p = dir.parent();
    }
    // The status says what the agent covers.
    let st = env.conn.status.clone().unwrap();
    assert_eq!(st.roots, [s(&env.root)]);
    assert!(st.errors.is_empty(), "{:?}", st.errors);
    #[cfg(target_os = "linux")]
    assert!(st.watched_dirs >= 5, "{st:?}");
    assert!(st.next_rescan_ms.is_some());
}

#[tokio::test]
async fn unacknowledged_batches_stop_at_the_window() {
    let mut env = setup(|root| {
        for i in 0..30_000 {
            write(&root.join(format!("many/f{i:06}")), b"");
        }
    })
    .await;
    let (epoch, mode) = env.conn.index_start(settings(&[]), None).await;
    assert_eq!(mode, IndexSyncMode::Full);
    let first = env.conn.batches_until(INDEX_WINDOW).await;
    let seqs: Vec<u64> = first.iter().map(|b| b.seq).collect();
    assert_eq!(seqs, (1..=INDEX_WINDOW as u64).collect::<Vec<_>>());
    // The walk has a ninth batch ready and is refused room for it: from here
    // a window that let it through would send it at once.
    until("the walk waiting with a full window", || {
        test_hooks::walk_waited_for_acks_at(&epoch, INDEX_WINDOW as u64)
    })
    .await;
    let stray = env.conn.batches_within(QUIET).await;
    assert!(stray.is_empty(), "no acks, no more: {stray:?}");
    // Acknowledging three opens room for exactly three more.
    env.conn.ack(3);
    let more = env.conn.batches_until(3).await;
    let seqs: Vec<u64> = more.iter().map(|b| b.seq).collect();
    assert_eq!(seqs, [9, 10, 11]);
    until("the walk waiting with a full window again", || {
        test_hooks::walk_waited_for_acks_at(&epoch, 11)
    })
    .await;
    let stray = env.conn.batches_within(QUIET).await;
    assert!(stray.is_empty(), "no more room, no more: {stray:?}");
    // Then acknowledge everything and let it finish.
    let mut mirror = Mirror::new();
    for b in first.iter().chain(more.iter()) {
        mirror.apply(b);
    }
    env.conn.ack(11);
    converge(&mut env, &mut mirror, &[]).await;
    assert!(mirror.gaps.is_empty());
}

#[tokio::test]
async fn dir_stamps_stream_every_folder_in_chunks() {
    let mut env = setup(|root| {
        small_tree(root);
        for i in 0..2100 {
            std::fs::create_dir_all(root.join(format!("many/d{i}"))).unwrap();
        }
    })
    .await;
    let mut mirror = Mirror::new();
    first_sync(&mut env, &mut mirror, &["node_modules"]).await;

    let id = env.conn.start(AgentRequest::Index(IndexRequest::DirStamps));
    let frames = env.conn.collect(id).await;
    assert!(frames[..frames.len() - 1].iter().all(|f| f.more));
    assert!(!frames.last().unwrap().more);
    let mut stamps = Vec::new();
    // An empty chunk before the last is a keepalive (sent when the walker
    // is slow), so only the full ones are counted.
    let mut filled = 0;
    for f in &frames {
        match &f.result {
            ResponseResult::Ok(keepnet_proto::agent::AgentResponse::Index(
                IndexResponse::DirStamps { stamps: chunk },
            )) => {
                assert!(chunk.len() <= DIR_STAMPS_CHUNK);
                if !chunk.is_empty() {
                    filled += 1;
                }
                stamps.extend(chunk.clone());
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert!(filled >= 2, "{filled} chunks with stamps");
    // Every listed folder is stamped with the mtime its listing recorded.
    let stamped: std::collections::BTreeSet<_> = stamps.iter().map(|s| s.path.clone()).collect();
    assert_eq!(stamped.len(), stamps.len());
    let listed: std::collections::BTreeSet<_> = mirror.listed.keys().cloned().collect();
    assert_eq!(stamped, listed);
    for st in &stamps {
        assert_eq!(st.mtime_ms, mirror.listed[&st.path], "{}", st.path);
    }
    assert!(!stamped.iter().any(|p| p.contains("node_modules")));
}

#[tokio::test]
async fn rescan_sends_fresh_listings_for_the_folders_asked_for() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    first_sync(&mut env, &mut mirror, &["node_modules"]).await;
    let docs = s(&env.root.join("docs"));

    let r = env
        .conn
        .index_call(IndexRequest::Rescan {
            dirs: vec![docs.clone()],
            recursive: false,
        })
        .await;
    assert_eq!(r, IndexResponse::Ack);
    let changes = changes_until(&mut env.conn, |c| !listed_dirs(c).is_empty()).await;
    assert_eq!(listed_dirs(&changes), std::slice::from_ref(&docs));

    // The next request's listings follow the first one's in the stream, so
    // collecting until all of them are in also shows the first request
    // listed nothing else.
    env.conn
        .index_call(IndexRequest::Rescan {
            dirs: vec![s(&env.root)],
            recursive: true,
        })
        .await;
    let changes = changes_until(&mut env.conn, |c| listed_dirs(c).len() >= 4).await;
    let mut listed = listed_dirs(&changes);
    listed.sort();
    let mut expect = vec![
        s(&env.root),
        s(&env.root.join("docs")),
        s(&env.root.join("docs/2024")),
        s(&env.root.join("empty")),
    ];
    expect.sort();
    assert_eq!(listed, expect);

    // A folder that is gone is removed; one outside the roots is ignored.
    let gone = s(&env.root.join("never-was"));
    env.conn
        .index_call(IndexRequest::Rescan {
            dirs: vec![gone.clone(), s(env.sb.dir.path())],
            recursive: false,
        })
        .await;
    // The walker takes the requests in order, so the root's listing for this
    // one comes after everything the one above produced.
    let root = s(&env.root);
    env.conn
        .index_call(IndexRequest::Rescan {
            dirs: vec![root.clone()],
            recursive: false,
        })
        .await;
    let changes = changes_until(&mut env.conn, |c| listed_dirs(c).contains(&root)).await;
    let others: Vec<_> = changes
        .into_iter()
        .filter(|c| !matches!(c, IndexChange::Listing { dir, .. } if *dir == root))
        .collect();
    assert_eq!(others, [IndexChange::Remove { path: gone }]);

    // Garbage from the hub is refused, not obeyed.
    let err = env
        .conn
        .call(AgentRequest::Index(IndexRequest::Rescan {
            dirs: vec!["relative/path".into()],
            recursive: false,
        }))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn the_watcher_keeps_the_index_current() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    first_sync(&mut env, &mut mirror, &ignore).await;
    let root = env.root.clone();

    // A new file.
    write(&root.join("new.txt"), b"fresh");
    converge(&mut env, &mut mirror, &ignore).await;
    // A bigger file.
    write(&root.join("a.txt"), b"hello, much longer now");
    converge(&mut env, &mut mirror, &ignore).await;
    assert_eq!(mirror.under(&root)["a.txt"].1, 22);
    // A deleted file.
    std::fs::remove_file(root.join("docs/b.md")).unwrap();
    converge(&mut env, &mut mirror, &ignore).await;
    // A renamed file.
    std::fs::rename(root.join("a.txt"), root.join("renamed.txt")).unwrap();
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(!mirror.under(&root).contains_key("a.txt"));
    // A new folder with files already in it.
    write(&root.join("fresh/inner/one.txt"), b"1");
    write(&root.join("fresh/two.txt"), b"22");
    converge(&mut env, &mut mirror, &ignore).await;
    // ...which is watched from then on (this file appears without a rescan).
    write(&root.join("fresh/inner/late.txt"), b"333");
    converge(&mut env, &mut mirror, &ignore).await;
    // A renamed folder.
    std::fs::rename(root.join("fresh"), root.join("fresh2")).unwrap();
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(mirror.under(&root).contains_key("fresh2/inner/late.txt"));
    // A folder moved in from elsewhere.
    let staging = env.sb.dir.path().join("staging");
    write(&staging.join("moved/deep/m.txt"), b"moved");
    std::fs::rename(staging.join("moved"), root.join("moved")).unwrap();
    converge(&mut env, &mut mirror, &ignore).await;
    // A deleted folder.
    std::fs::remove_dir_all(root.join("fresh2")).unwrap();
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(!mirror.under(&root).keys().any(|k| k.starts_with("fresh2")));

    // Ignored paths never show up.
    write(&root.join("node_modules/pkg/new.js"), b"x");
    write(&root.join("docs/also-ignored/x"), b"x");
    // The watcher drops an ignored path's event as it arrives, and events
    // arrive in the order of the changes: once a change made after them is
    // in the index, theirs would be too.
    write(&root.join("docs/after-the-ignored.txt"), b"x");
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(
        !mirror
            .under(&root)
            .keys()
            .any(|k| k.contains("node_modules"))
    );
    assert!(mirror.gaps.is_empty(), "{:?}", mirror.gaps);
}

#[tokio::test]
async fn a_reconnect_with_a_cursor_resumes_from_the_journal() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    let epoch = first_sync(&mut env, &mut mirror, &ignore).await;
    let (_, acked) = mirror.cursor.clone().unwrap();

    // The hub drops; the agent keeps watching and journaling.
    env.conn.send(ToAgent::Drop);
    let away = s(&env.root.join("while-away.txt"));
    let folder = s(&env.root);
    write(&env.root.join("while-away.txt"), b"offline change");
    // Journaled directly, or (when a job happened to be running) queued as a
    // fresh listing of its folder behind that job: either way it is held for
    // the hub before it comes back.
    until("the watcher taking in the change made while away", || {
        test_hooks::paths_journaled_by_the_watcher().contains(&away)
            || test_hooks::folders_relisted_behind_a_walk().contains(&folder)
    })
    .await;
    let mut conn = env.hub.accept().await;
    let cursor = IndexCursor {
        epoch: epoch.clone(),
        seq: acked,
    };
    let (epoch2, mode) = conn.index_start(settings(&ignore), Some(cursor)).await;
    assert_eq!(
        (epoch2.as_str(), mode),
        (epoch.as_str(), IndexSyncMode::Journal)
    );
    env.conn = conn;
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(mirror.under(&env.root).contains_key("while-away.txt"));
    assert!(mirror.gaps.is_empty());
    let (_, now) = mirror.cursor.clone().unwrap();
    assert!(now > acked);

    // A hub whose cursor is older than what the agent kept needs a reconcile.
    env.conn.send(ToAgent::Drop);
    let mut conn = env.hub.accept().await;
    let stale = IndexCursor {
        epoch: epoch.clone(),
        seq: 0,
    };
    let (_, mode) = conn.index_start(settings(&ignore), Some(stale)).await;
    assert_eq!(mode, IndexSyncMode::Reconcile);

    // A hub that lost its rows gets everything again, under a fresh epoch.
    conn.send(ToAgent::Drop);
    let mut conn = env.hub.accept().await;
    let (epoch3, mode) = conn.index_start(settings(&ignore), None).await;
    assert_eq!(mode, IndexSyncMode::Full);
    assert_ne!(epoch3, epoch, "the journal was thrown away");
    env.conn = conn;
    let mut fresh = Mirror::new();
    converge(&mut env, &mut fresh, &ignore).await;
    assert_eq!(fresh.cursor.as_ref().unwrap().0, epoch3);
    assert!(fresh.gaps.is_empty());

    // Different settings than the index was built with: a full walk too.
    env.conn.send(ToAgent::Drop);
    let mut conn = env.hub.accept().await;
    let cursor = fresh
        .cursor
        .clone()
        .map(|(epoch, seq)| IndexCursor { epoch, seq });
    let (_, mode) = conn
        .index_start(settings(&["node_modules", "*.csv"]), cursor)
        .await;
    assert_eq!(mode, IndexSyncMode::Full);
}

#[tokio::test]
async fn a_restarted_agent_asks_the_hub_to_reconcile() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    let epoch = first_sync(&mut env, &mut mirror, &ignore).await;
    let cursor = mirror
        .cursor
        .clone()
        .map(|(epoch, seq)| IndexCursor { epoch, seq });

    env.agent.take().unwrap().stop().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let state = env.sb.config_path().with_file_name("index-state.json");
        let mode = std::fs::metadata(&state).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // Changes made while the agent is down are found by the reconcile.
    write(&env.root.join("while-down.txt"), b"x");
    env.agent = Some(spawn_agent(&env.sb));
    let mut conn = env.hub.accept().await;
    let (epoch2, mode) = conn.index_start(settings(&ignore), cursor).await;
    assert_eq!(mode, IndexSyncMode::Reconcile);
    assert_ne!(epoch2, epoch, "a new process has a new epoch");
    env.conn = conn;

    // The hub compares folder stamps; the folder that changed has a new mtime.
    let id = env.conn.start(AgentRequest::Index(IndexRequest::DirStamps));
    let frames = env.conn.collect(id).await;
    let mut stamps = Vec::new();
    for f in frames {
        if let ResponseResult::Ok(keepnet_proto::agent::AgentResponse::Index(
            IndexResponse::DirStamps { stamps: c },
        )) = f.result
        {
            stamps.extend(c);
        }
    }
    let root_stamp = stamps.iter().find(|st| st.path == s(&env.root)).unwrap();
    assert_ne!(
        root_stamp.mtime_ms,
        mirror.listed[&s(&env.root)],
        "the root folder changed"
    );
    let unchanged = stamps
        .iter()
        .find(|st| st.path == s(&env.root.join("docs")))
        .unwrap();
    assert_eq!(unchanged.mtime_ms, mirror.listed[&unchanged.path]);
    env.conn
        .index_call(IndexRequest::Rescan {
            dirs: vec![s(&env.root)],
            recursive: false,
        })
        .await;
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(mirror.under(&env.root).contains_key("while-down.txt"));

    // The stamp walk set up the watches: later changes arrive by themselves.
    write(&env.root.join("docs/after-restart.txt"), b"y");
    converge(&mut env, &mut mirror, &ignore).await;
}

#[tokio::test]
async fn a_due_full_scan_or_new_settings_force_a_full_walk() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    first_sync(&mut env, &mut mirror, &ignore).await;
    env.agent.take().unwrap().stop().await;

    // Pretend the last complete walk was three days ago.
    let state_path = env.sb.config_path().with_file_name("index-state.json");
    let mut state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state["last_full_scan_ms"].as_i64().unwrap() > 0);
    assert!(state["built_with"].is_object());
    state["last_full_scan_ms"] = serde_json::json!(1_000);
    std::fs::write(&state_path, state.to_string()).unwrap();

    env.agent = Some(spawn_agent(&env.sb));
    let mut conn = env.hub.accept().await;
    let cursor = mirror
        .cursor
        .clone()
        .map(|(epoch, seq)| IndexCursor { epoch, seq });
    let (_, mode) = conn.index_start(settings(&ignore), cursor).await;
    assert_eq!(mode, IndexSyncMode::Full, "the daily full walk is due");

    // A walk that never finished (state without `built_with`) is redone.
    env.conn = conn;
    let mut again = Mirror::new();
    converge(&mut env, &mut again, &ignore).await;
    let ok = env
        .conn
        .sync_until(&mut again, WAIT, |_, st| {
            st.is_some_and(|s| s.phase == IndexPhase::Watching)
        })
        .await;
    assert!(ok);
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state["last_full_scan_ms"].as_i64().unwrap() > 1_000_000_000_000);
}

#[tokio::test]
async fn indexing_can_be_turned_off() {
    let mut env = setup_with(small_tree, |c| c.index.enabled = false).await;
    let (_, mode) = env.conn.index_start(settings(&[]), None).await;
    assert_eq!(mode, IndexSyncMode::Disabled);
    assert!(
        env.conn
            .batches_within(Duration::from_millis(1200))
            .await
            .is_empty()
    );
    assert_eq!(
        env.conn.status.as_ref().unwrap().phase,
        IndexPhase::Disabled
    );
    // Everything else about the connection still works.
    let list: Vec<FileEntry> = env.conn.list_all(&s(&env.root)).await;
    assert!(!list.is_empty());
    let r = env.conn.index_call(IndexRequest::FullRescan).await;
    assert_eq!(r, IndexResponse::Ack);
    assert!(
        env.conn
            .batches_within(Duration::from_millis(500))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn new_settings_trigger_rescans() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    first_sync(&mut env, &mut mirror, &["node_modules"]).await;
    assert!(mirror.under(&env.root).contains_key("docs/2024/c.csv"));

    // A changed ignore list: everything is walked again and `c.csv` goes.
    let r = env
        .conn
        .index_call(IndexRequest::Settings {
            settings: settings(&["node_modules", "*.csv"]),
        })
        .await;
    assert_eq!(r, IndexResponse::Ack);
    converge(&mut env, &mut mirror, &["node_modules", "c.csv"]).await;
    let ok = env
        .conn
        .sync_until(&mut mirror, WAIT, |_, st| {
            st.is_some_and(|s| s.phase == IndexPhase::Watching)
        })
        .await;
    assert!(ok);

    // Opting a mount in rescans it; opting out clears it.
    let docs = s(&env.root.join("docs"));
    let mut with_mount = settings(&["node_modules", "*.csv"]);
    with_mount.network_mounts = vec![docs.clone()];
    env.conn
        .index_call(IndexRequest::Settings {
            settings: with_mount,
        })
        .await;
    let changes = changes_until(&mut env.conn, |c| listed_dirs(c).contains(&docs)).await;
    assert!(!changes.is_empty());
    env.conn
        .index_call(IndexRequest::Settings {
            settings: settings(&["node_modules", "*.csv"]),
        })
        .await;
    let clear = IndexChange::Clear { dir: docs };
    changes_until(&mut env.conn, |c| c.contains(&clear)).await;
}

#[tokio::test]
async fn a_folder_deleted_and_recreated_in_one_debounce_window_is_watched_again() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    first_sync(&mut env, &mut mirror, &ignore).await;
    let root = env.root.clone();

    // Gone and back before the agent looks: the kernel's watch on the old
    // folder died with it.
    std::fs::remove_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    write(&root.join("docs/fresh.txt"), b"fresh");
    converge(&mut env, &mut mirror, &ignore).await;
    // A file created in the new folder later needs that folder's new watch.
    write(&root.join("docs/late.txt"), b"late and longer");
    converge(&mut env, &mut mirror, &ignore).await;
    assert!(mirror.under(&root).contains_key("docs/late.txt"));
    // The same for a folder that is replaced by moving another one over it.
    write(&env.sb.dir.path().join("swap/s.txt"), b"s");
    std::fs::remove_dir_all(root.join("empty")).unwrap();
    std::fs::rename(env.sb.dir.path().join("swap"), root.join("empty")).unwrap();
    converge(&mut env, &mut mirror, &ignore).await;
    write(&root.join("empty/after-swap.txt"), b"after");
    converge(&mut env, &mut mirror, &ignore).await;
}

#[tokio::test]
async fn a_change_during_a_stalled_walk_is_not_overwritten_by_an_older_listing() {
    // 30 folders of 1000 files: the walk fills the window and stalls, holding
    // listings it has already read.
    let mut env = setup(|root| {
        for d in 0..30 {
            for f in 0..1000 {
                write(&root.join(format!("d{d:02}/f{f:04}")), b"x");
            }
        }
    })
    .await;
    let (epoch, mode) = env.conn.index_start(settings(&[]), None).await;
    assert_eq!(mode, IndexSyncMode::Full);
    // The walk fills the window and stops there: 30,000 entries are more
    // than the window holds, and nothing is acknowledged.
    let first = env.conn.batches_until(INDEX_WINDOW).await;
    // The walk has handed over eight batches but may still be reading the
    // folders for the ninth. Wait until it is stuck holding one it has read:
    // that is the folder the watcher has an event for below.
    until("the walk stuck at the full window", || {
        test_hooks::walks_waiting_for_acks().contains(&epoch)
    })
    .await;
    let mut mirror = Mirror::new();
    for b in &first {
        mirror.apply(b);
    }
    // Change a file in every folder the hub hasn't been sent yet. Some of
    // those the walker has read already (it is waiting to hand them over),
    // the rest it reads later; all must end up current at the hub.
    let sent: std::collections::BTreeSet<String> = mirror.listed.keys().cloned().collect();
    let mut changed = 0;
    for d in 0..30 {
        let dir = env.root.join(format!("d{d:02}"));
        if !sent.contains(&s(&dir)) {
            write(&dir.join("f0000"), b"changed to something much longer");
            changed += 1;
        }
    }
    assert!(changed >= 10, "{changed}");
    // Wait for the watcher's debounce round to run while the walk is still
    // stalled, and to queue a changed folder's relisting behind the walk (a
    // folder it hasn't watched yet gives no event on every system, hence
    // "one of them"). Only then let the walk go on: the final state must show
    // the change, not the older listing the walk was holding.
    let changed_dirs: Vec<String> = (0..30)
        .map(|d| s(&env.root.join(format!("d{d:02}"))))
        .filter(|d| !sent.contains(d))
        .collect();
    until("a changed folder queued behind the stalled walk", || {
        let queued = test_hooks::folders_relisted_behind_a_walk();
        changed_dirs.iter().any(|d| queued.contains(d))
    })
    .await;
    env.conn.ack(INDEX_WINDOW as u64);
    converge(&mut env, &mut mirror, &[]).await;
    assert!(mirror.gaps.is_empty(), "{:?}", mirror.gaps);
}

#[tokio::test]
async fn a_reconnect_during_a_full_walk_resumes_it_from_the_journal() {
    let mut env = setup(|root| {
        for d in 0..20 {
            for f in 0..1000 {
                write(&root.join(format!("d{d:02}/f{f:04}")), b"x");
            }
        }
    })
    .await;
    let (epoch, mode) = env.conn.index_start(settings(&[]), None).await;
    assert_eq!(mode, IndexSyncMode::Full);
    // 20,000 entries are more than the window holds: the walk is still
    // running when the connection drops.
    let first = env.conn.batches_until(INDEX_WINDOW).await;
    let mut mirror = Mirror::new();
    for b in first.iter().take(3) {
        mirror.apply(b);
    }

    // The hub applied three batches and the connection dropped mid-walk.
    env.conn.send(ToAgent::Drop);
    let mut conn = env.hub.accept().await;
    let cursor = IndexCursor {
        epoch: epoch.clone(),
        seq: 3,
    };
    let (again, mode) = conn.index_start(settings(&[]), Some(cursor)).await;
    assert_eq!(
        (again.as_str(), mode),
        (epoch.as_str(), IndexSyncMode::Journal),
        "the walk goes on under the same epoch"
    );
    env.conn = conn;
    converge(&mut env, &mut mirror, &[]).await;
    assert!(mirror.gaps.is_empty(), "{:?}", mirror.gaps);
    assert_eq!(mirror.cursor.as_ref().unwrap().0, epoch);
}

#[tokio::test]
async fn a_root_that_is_no_longer_configured_is_removed_from_the_index() {
    let mut env = setup_with(small_tree, |cfg| {
        let second = Path::new(&cfg.index.roots[0])
            .parent()
            .unwrap()
            .join("tree2");
        write(&second.join("old/kept.txt"), b"x");
        cfg.index.roots.push(second.to_str().unwrap().to_string());
    })
    .await;
    let second = env.root.parent().unwrap().join("tree2");
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    first_sync(&mut env, &mut mirror, &ignore).await;
    assert!(
        mirror
            .entries
            .contains_key(&s(&second.join("old/kept.txt")))
    );
    let cursor = mirror
        .cursor
        .clone()
        .map(|(epoch, seq)| IndexCursor { epoch, seq });

    // The owner drops the second root from the config and restarts the agent.
    env.agent.take().unwrap().stop().await;
    let mut cfg = AgentConfig::load(&env.sb.config_path()).unwrap();
    cfg.index.roots = vec![env.root.to_str().unwrap().to_string()];
    cfg.save(&env.sb.config_path()).unwrap();
    env.agent = Some(spawn_agent(&env.sb));
    let mut conn = env.hub.accept().await;
    let (_, mode) = conn.index_start(settings(&ignore), cursor).await;
    assert_eq!(mode, IndexSyncMode::Full, "different roots, different walk");
    env.conn = conn;
    let ok = env
        .conn
        .sync_until(&mut mirror, WAIT, |m, st| {
            !m.entries.keys().any(|k| k.starts_with(&s(&second)))
                && st.is_some_and(|s| s.phase == IndexPhase::Watching)
        })
        .await;
    assert!(ok, "the dropped root is still in the index");
    converge(&mut env, &mut mirror, &ignore).await;
}

#[tokio::test]
async fn a_reconcile_the_hub_never_carried_out_is_asked_for_again() {
    let mut env = setup(small_tree).await;
    let mut mirror = Mirror::new();
    let ignore = ["node_modules"];
    first_sync(&mut env, &mut mirror, &ignore).await;
    let cursor = mirror
        .cursor
        .clone()
        .map(|(epoch, seq)| IndexCursor { epoch, seq });
    env.agent.take().unwrap().stop().await;
    env.agent = Some(spawn_agent(&env.sb));
    let mut conn = env.hub.accept().await;
    let (epoch, mode) = conn.index_start(settings(&ignore), cursor).await;
    assert_eq!(mode, IndexSyncMode::Reconcile);

    // The connection drops before the hub asked for the folder stamps. The
    // hub's cursor now names this epoch: that must not read as "in sync".
    conn.send(ToAgent::Drop);
    let mut conn = env.hub.accept().await;
    let here = IndexCursor {
        epoch: epoch.clone(),
        seq: 0,
    };
    let (epoch2, mode) = conn
        .index_start(settings(&ignore), Some(here.clone()))
        .await;
    assert_eq!(
        (epoch2.as_str(), mode),
        (epoch.as_str(), IndexSyncMode::Reconcile)
    );

    // The stamps arrive in full: the reconcile is under the hub's control.
    let id = conn.start(AgentRequest::Index(IndexRequest::DirStamps));
    let frames = conn.collect(id).await;
    assert!(!frames.last().unwrap().more);
    // The agent settles the reconcile once it has handed over the last chunk,
    // a moment after the hub has it.
    until("the agent settling the reconcile", || {
        test_hooks::settled_reconciles().contains(&epoch)
    })
    .await;
    conn.send(ToAgent::Drop);
    let mut conn = env.hub.accept().await;
    let (epoch3, mode) = conn.index_start(settings(&ignore), Some(here)).await;
    assert_eq!(
        (epoch3.as_str(), mode),
        (epoch.as_str(), IndexSyncMode::Journal)
    );
}
