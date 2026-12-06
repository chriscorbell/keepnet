//! macOS privacy protection, end to end: while Full Disk Access isn't
//! detected, every request that would open a protected location (Desktop,
//! Documents, iCloud Drive, other apps' data, ...) is answered with
//! `PermissionDenied` and the way to grant access, and the folders next to
//! them keep working. The tests run on any OS: `force_policy_for_tests` makes
//! the process behave like a Mac, with a temp folder as the home folder.

mod support;

use keepnet_agent::tcc::force_policy_for_tests;
use keepnet_agent::{JoinOptions, Timings};
use keepnet_proto::agent::hash::HashRequest;
use keepnet_proto::agent::write::WriteRequest;
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode};
use std::path::PathBuf;
use std::time::Duration;
use support::{AgentConn, FakeHub, JOIN_TOKEN, Sandbox};
use tokio_util::sync::CancellationToken;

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
    home: PathBuf,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    conn: AgentConn,
}

impl Env {
    async fn stop(self) {
        self.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("run() did not stop after shutdown")
            .unwrap()
            .unwrap();
    }
}

/// An enrolled agent (indexing off: this is about requests) and a "home
/// folder" with protected and ordinary folders in it.
async fn setup() -> Env {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), opts)
        .await
        .unwrap();
    let home = std::fs::canonicalize(sb.data()).unwrap().join("home");
    for dir in [
        "Documents",
        "Desktop/sub",
        "Library/Mobile Documents",
        "Library/Application Support/Code",
        "projects",
    ] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    for file in [
        "Documents/a.txt",
        "Desktop/sub/b.txt",
        "projects/c.txt",
        "Library/Application Support/Code/d.txt",
    ] {
        std::fs::write(home.join(file), b"hello").unwrap();
    }
    let mut cfg = keepnet_agent::AgentConfig::load(&sb.config_path()).unwrap();
    cfg.index.enabled = false;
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
        home,
        shutdown,
        task,
        conn,
    }
}

/// The wire path of a native one (`/C:/Users/...` on Windows).
fn w(p: &std::path::Path) -> String {
    keepnet_agent::paths::native_to_wire(keepnet_agent::paths::Flavor::CURRENT, p.to_str().unwrap())
        .unwrap()
}

fn assert_refused(err: ErrorBody, what: &str) {
    assert_eq!(err.code, ErrorCode::PermissionDenied, "{what}: {err:?}");
    assert!(
        err.message
            .contains("Full Disk Access isn't granted to keepnet-agent"),
        "{what}: {}",
        err.message
    );
    assert!(
        err.message.contains("System Settings"),
        "{what}: {}",
        err.message
    );
    assert!(
        err.message.contains("within a minute"),
        "{what}: {}",
        err.message
    );
}

#[tokio::test]
async fn protected_locations_answer_permission_denied_until_the_grant_appears() {
    // The policy needs the home folder, which exists once the agent is set up.
    let mut env = setup().await;
    // The policy names the home folder as a wire path.
    let guard = force_policy_for_tests(std::path::Path::new(&w(&env.home)), false);
    let home = env.home.clone();
    let docs = home.join("Documents");

    // Browsing.
    assert_refused(env.conn.list(&w(&docs)).await.unwrap_err(), "list");
    assert_refused(
        env.conn
            .list(&w(&home.join("Desktop/sub")))
            .await
            .unwrap_err(),
        "list deep",
    );
    assert_refused(env.conn.stat(&w(&docs)).await.unwrap_err(), "stat");
    assert_refused(
        env.conn.stat(&w(&docs.join("a.txt"))).await.unwrap_err(),
        "stat file",
    );
    assert_refused(
        env.conn
            .read_range(&w(&docs.join("a.txt")), 0, None)
            .await
            .map(|_| ())
            .unwrap_err(),
        "read",
    );
    let hash = env
        .conn
        .call(AgentRequest::Hash(HashRequest::File {
            path: w(&docs.join("a.txt")),
            length: None,
            expect: None,
        }))
        .await;
    assert_refused(hash.unwrap_err(), "hash");
    // Changing things there.
    for (what, request) in [
        (
            "mkdir",
            WriteRequest::Mkdir {
                path: w(&docs.join("new")),
            },
        ),
        (
            "delete",
            WriteRequest::Delete {
                path: w(&docs.join("a.txt")),
            },
        ),
        (
            "rename",
            WriteRequest::Rename {
                path: w(&docs.join("a.txt")),
                new_name: "z.txt".into(),
            },
        ),
    ] {
        let err = env
            .conn
            .call(AgentRequest::Write(request))
            .await
            .unwrap_err();
        assert_refused(err, what);
    }
    assert!(docs.join("a.txt").exists());
    assert!(!docs.join("new").exists());

    // The home folder lists, with the protected folders as plain entries
    // (nothing is opened to produce them); its ordinary folders work.
    let entries = env.conn.list_all(&w(&home)).await;
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    for want in ["Documents", "Desktop", "Library", "projects"] {
        assert!(names.contains(&want), "{names:?}");
    }
    let documents = entries.iter().find(|e| e.name == "Documents").unwrap();
    assert_eq!(documents.kind, EntryKind::Dir);
    assert!(!documents.unreadable);
    assert_eq!(env.conn.list_all(&w(&home.join("projects"))).await.len(), 1);
    env.conn
        .stat(&w(&home.join("projects/c.txt")))
        .await
        .unwrap();
    let lib = env.conn.list_all(&w(&home.join("Library"))).await;
    assert!(lib.iter().any(|e| e.name == "Application Support"));
    assert_refused(
        env.conn
            .list(&w(&home.join("Library/Mobile Documents")))
            .await
            .unwrap_err(),
        "iCloud Drive",
    );
    env.conn
        .list(&w(&home.join("Library/Application Support/Code")))
        .await
        .unwrap();

    // Writes next to them are fine.
    let ok = env
        .conn
        .call(AgentRequest::Write(WriteRequest::Mkdir {
            path: w(&home.join("projects/new")),
        }))
        .await;
    assert!(matches!(ok, Ok(AgentResponse::Write(_))), "{ok:?}");

    // A symlink in an ordinary folder that leads into a protected one is
    // listed (as unreadable, without looking at the target) and refused.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&docs, home.join("projects/to-docs")).unwrap();
        let entries = env.conn.list_all(&w(&home.join("projects"))).await;
        let link = entries.iter().find(|e| e.name == "to-docs").unwrap();
        assert!(link.is_symlink && link.unreadable, "{link:?}");
        assert_refused(
            env.conn
                .list(&w(&home.join("projects/to-docs")))
                .await
                .unwrap_err(),
            "list through a link",
        );
        assert_refused(
            env.conn
                .stat(&w(&home.join("projects/to-docs/a.txt")))
                .await
                .unwrap_err(),
            "stat through a link",
        );
    }

    // The grant appears: the same requests work, no restart.
    guard.set_granted(true);
    let listed = env.conn.list_all(&w(&docs)).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "a.txt");
    env.conn.stat(&w(&docs.join("a.txt"))).await.unwrap();
    env.conn
        .read_range(&w(&docs.join("a.txt")), 0, None)
        .await
        .unwrap();
    // And is taken away again.
    guard.set_granted(false);
    assert_refused(env.conn.list(&w(&docs)).await.unwrap_err(), "list again");

    drop(guard);
    env.stop().await;
}
