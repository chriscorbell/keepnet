//! `fs.write` end to end: the real agent library against the fake hub, with
//! every file operation inside a temp folder. Uploads and quick edits pull
//! their bytes from the hub, which the shared fake hub doesn't serve; they
//! are covered next to the code (`ops::write::upload`). What this file
//! checks is the wiring: the `Hello`, requests over the socket, the
//! read-only rules, and that the hub's index follows the agent's own writes.

mod support;

use keepnet_agent::{AgentConfig, JoinOptions, Timings};
use keepnet_proto::agent::index::{IndexPhase, IndexSettings, IndexSyncMode};
use keepnet_proto::agent::write::{CAP_FS_WRITE, WriteRequest, WriteResponse};
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, names};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use support::mirror::{Mirror, disk_tree};
use support::{AgentConn, FakeHub, JOIN_TOKEN, Sandbox};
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

struct Env {
    _hub: FakeHub,
    _sb: Sandbox,
    root: PathBuf,
    agent: Option<RunningAgent>,
    conn: AgentConn,
}

/// An enrolled agent whose index root and trash both live in temp folders.
async fn setup(tweak: impl FnOnce(&Path, &mut AgentConfig)) -> Env {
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
    let trash = sb.data().join("trash");
    std::fs::create_dir_all(&trash).unwrap();
    let mut cfg = AgentConfig::load(&sb.config_path()).unwrap();
    cfg.index.roots = vec![native(&root)];
    cfg.trash_roots = vec![native(&trash)];
    cfg.trash_roots_only = true;
    tweak(&root, &mut cfg);
    cfg.save(&sb.config_path()).unwrap();
    let shutdown = CancellationToken::new();
    let (path, token) = (sb.config_path(), shutdown.clone());
    let task =
        tokio::spawn(
            async move { keepnet_agent::run_with_timings(&path, token, fast_timings()).await },
        );
    let conn = hub.accept().await;
    Env {
        _hub: hub,
        _sb: sb,
        root,
        agent: Some(RunningAgent { shutdown, task }),
        conn,
    }
}

/// A native path as the agent config spells it.
fn native(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// The wire path of a native one (`/C:/Users/...` on Windows).
/// A link to a folder (Windows tells folder links from file links).
fn symlink_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}

fn s(p: &Path) -> String {
    keepnet_agent::paths::native_to_wire(keepnet_agent::paths::Flavor::CURRENT, &native(p)).unwrap()
}

async fn write(conn: &mut AgentConn, req: WriteRequest) -> Result<WriteResponse, ErrorBody> {
    match conn.call(AgentRequest::Write(req)).await? {
        AgentResponse::Write(r) => Ok(r),
        other => panic!("unexpected {other:?}"),
    }
}

fn is_internal(rel: &str) -> bool {
    rel.split('/').any(names::is_internal_name)
}

/// What the index should hold: the tree on disk without Keepnet's own names.
fn expected(root: &Path) -> BTreeMap<String, (EntryKind, u64)> {
    disk_tree(root, &[])
        .into_iter()
        .filter(|(k, _)| !is_internal(k))
        .collect()
}

const WAIT: Duration = Duration::from_secs(20);

async fn first_sync(env: &mut Env, mirror: &mut Mirror) {
    let settings = IndexSettings {
        ignore: vec![],
        network_mounts: vec![],
    };
    let (_, mode) = env.conn.index_start(settings, None).await;
    assert_eq!(mode, IndexSyncMode::Full);
    let ok = env
        .conn
        .sync_until(mirror, WAIT, |_, st| {
            st.is_some_and(|s| s.phase == IndexPhase::Watching && s.last_full_scan_ms.is_some())
        })
        .await;
    assert!(ok, "never reached the watching phase");
}

async fn converge(env: &mut Env, mirror: &mut Mirror, what: &str) {
    let root = env.root.clone();
    let ok = env
        .conn
        .sync_until(mirror, WAIT, |m, _| m.under(&root) == expected(&root))
        .await;
    assert!(
        ok,
        "the index never caught up after {what}: index {:?}, disk {:?}",
        mirror.under(&root),
        expected(&root)
    );
}

#[tokio::test]
async fn hello_advertises_fs_write_and_the_read_only_paths_as_wire_paths() {
    let env = setup(|root, cfg| {
        cfg.read_only_paths = vec![format!("{}//ro/", root.display()), "/srv/archive".into()];
    })
    .await;
    assert!(
        env.conn
            .hello
            .capabilities
            .iter()
            .any(|c| c == CAP_FS_WRITE)
    );
    assert_eq!(
        env.conn.hello.read_only_paths,
        [format!("{}/ro", s(&env.root)), "/srv/archive".to_string()]
    );
    env.agent.unwrap().stop().await;
}

#[tokio::test]
async fn folder_operations_run_over_the_socket() {
    let mut env = setup(|_, _| {}).await;
    let dir = s(&env.root.join("docs"));
    match write(&mut env.conn, WriteRequest::Mkdir { path: dir.clone() })
        .await
        .unwrap()
    {
        WriteResponse::Done { entry } => assert_eq!(
            (entry.kind, entry.path.as_str()),
            (EntryKind::Dir, dir.as_str())
        ),
        other => panic!("{other:?}"),
    }
    let err = write(&mut env.conn, WriteRequest::Mkdir { path: dir.clone() })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);

    let renamed = write(
        &mut env.conn,
        WriteRequest::Rename {
            path: dir.clone(),
            new_name: "papers".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(renamed, WriteResponse::Done { .. }));
    assert!(env.root.join("papers").is_dir() && !env.root.join("docs").exists());

    let gone = write(
        &mut env.conn,
        WriteRequest::Delete {
            path: s(&env.root.join("papers")),
        },
    )
    .await
    .unwrap();
    assert_eq!(gone, WriteResponse::Ack);
    assert!(!env.root.join("papers").exists());

    // Reserved names and the root can't be targeted.
    for path in [
        s(&env.root.join(".keepnet-trash")),
        "/".to_string(),
        format!("{}/x/../y", s(&env.root)),
    ] {
        let err = write(&mut env.conn, WriteRequest::Mkdir { path: path.clone() })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{path}");
    }
    env.agent.unwrap().stop().await;
}

#[tokio::test]
async fn read_only_paths_refuse_changes_from_the_hub() {
    let mut env = setup(|root, cfg| {
        std::fs::create_dir_all(root.join("ro")).unwrap();
        std::fs::write(root.join("ro/keep.txt"), b"keep").unwrap();
        symlink_dir(&root.join("ro"), &root.join("alias"));
        cfg.read_only_paths = vec![s(&root.join("ro"))];
    })
    .await;
    let root = env.root.clone();
    for req in [
        WriteRequest::Mkdir {
            path: s(&root.join("ro/new")),
        },
        WriteRequest::Mkdir {
            path: s(&root.join("alias/new")),
        },
        WriteRequest::Delete {
            path: s(&root.join("ro/keep.txt")),
        },
        WriteRequest::Delete {
            path: s(&root.join("alias/keep.txt")),
        },
        WriteRequest::Delete {
            path: s(&root.join("ro")),
        },
        WriteRequest::Rename {
            path: s(&root.join("ro/keep.txt")),
            new_name: "other".into(),
        },
    ] {
        let err = write(&mut env.conn, req.clone()).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ReadOnlyPath, "{req:?}");
    }
    assert_eq!(std::fs::read(root.join("ro/keep.txt")).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(root.join("ro")).unwrap().count(), 1);
    // The link itself isn't read-only content: it can be removed.
    write(
        &mut env.conn,
        WriteRequest::Delete {
            path: s(&root.join("alias")),
        },
    )
    .await
    .unwrap();
    assert!(root.join("ro/keep.txt").exists());
    env.agent.unwrap().stop().await;
}

#[tokio::test]
async fn live_listings_leave_out_keepnet_names() {
    let mut env = setup(|root, _| {
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::create_dir(root.join(".keepnet-trash")).unwrap();
        std::fs::write(root.join(".keepnet-partial-0123456789abcdef"), b"p").unwrap();
    })
    .await;
    let entries = env.conn.list_all(&s(&env.root)).await;
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a.txt"]);
    env.agent.unwrap().stop().await;
}

#[tokio::test]
async fn the_index_follows_the_agents_own_writes_and_never_holds_internal_names() {
    let mut env = setup(|root, _| {
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        // Already on disk before the first walk.
        std::fs::create_dir_all(root.join(".keepnet-trash/1-abcdef01")).unwrap();
        std::fs::write(root.join(".keepnet-trash/1-abcdef01/x.txt"), b"x").unwrap();
        std::fs::write(root.join("docs/.keepnet-partial-0123456789abcdef"), b"p").unwrap();
    })
    .await;
    let mut mirror = Mirror::new();
    first_sync(&mut env, &mut mirror).await;
    converge(&mut env, &mut mirror, "the first walk").await;
    assert!(!mirror.under(&env.root).keys().any(|k| is_internal(k)));

    let root = env.root.clone();
    write(
        &mut env.conn,
        WriteRequest::Mkdir {
            path: s(&root.join("docs/new")),
        },
    )
    .await
    .unwrap();
    converge(&mut env, &mut mirror, "mkdir").await;
    assert_eq!(mirror.under(&root)["docs/new"].0, EntryKind::Dir);

    write(
        &mut env.conn,
        WriteRequest::Rename {
            path: s(&root.join("a.txt")),
            new_name: "b.txt".into(),
        },
    )
    .await
    .unwrap();
    converge(&mut env, &mut mirror, "rename").await;
    let under = mirror.under(&root);
    assert!(under.contains_key("b.txt") && !under.contains_key("a.txt"));

    // A partial file appearing and going away isn't indexed either.
    std::fs::write(root.join(".keepnet-partial-ffffffffffffffff"), b"p").unwrap();
    write(
        &mut env.conn,
        WriteRequest::Delete {
            path: s(&root.join("docs")),
        },
    )
    .await
    .unwrap();
    converge(&mut env, &mut mirror, "delete").await;
    assert!(!mirror.under(&root).keys().any(|k| k.starts_with("docs")));
    assert!(!mirror.under(&root).keys().any(|k| is_internal(k)));
    env.agent.unwrap().stop().await;
}
