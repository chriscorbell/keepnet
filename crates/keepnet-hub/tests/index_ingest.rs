//! Change batches over the wire: application, acks, the change cursor
//! (duplicates, new epochs, gaps) and what an agent without `index` can't do.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts, idir, ifile, ilisting};
use common::*;
use keepnet_proto::agent::index::{
    IndexChange, IndexCursor, IndexEntry, IndexRequest, IndexSyncMode,
};
use keepnet_proto::{EntryKind, routes};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batches_are_applied_in_order_and_acked() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    // One listing spread over two batches, then a second folder.
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 5, vec![idir("srv")]),
            ilisting("/srv", 6, vec![idir("data")]),
            IndexChange::Listing {
                dir: "/srv/data".into(),
                dir_mtime_ms: Some(7),
                part: 0,
                last: false,
                entries: vec![ifile("a.txt", 3), ifile("Photo.JPG", 100)],
            },
        ],
    );
    env.agent.push_batch(
        "e1",
        2,
        vec![IndexChange::Listing {
            dir: "/srv/data".into(),
            dir_mtime_ms: Some(7),
            part: 1,
            last: true,
            entries: vec![
                idir("sub"),
                IndexEntry {
                    name: ".secret".into(),
                    kind: EntryKind::File,
                    size: 1,
                    mtime_ms: None,
                    symlink: true,
                    hidden: true,
                },
            ],
        }],
    );
    env.wait_ack(2).await;
    assert_eq!(env.agent.acks(), [1, 2], "acked once each, in order");
    assert_eq!(
        env.paths().await,
        [
            "/srv",
            "/srv/data",
            "/srv/data/.secret",
            "/srv/data/Photo.JPG",
            "/srv/data/a.txt",
            "/srv/data/sub"
        ]
    );
    // Status shows the cursor's effect: entry count and last update.
    let status = env.index_status().await;
    let n = &status.nodes[0];
    assert_eq!(n.entries, 6);
    assert!(n.last_update_ms.is_some());
    // Derived columns are right.
    let (ext, category): (String, i64) = env
        .store()
        .read(|c| {
            c.query_row(
                "SELECT ext, category FROM entries WHERE name = 'Photo.JPG'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .await
        .unwrap();
    assert_eq!((ext.as_str(), category), ("jpg", 1));
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relisting_removes_missing_children_with_their_subtrees() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 1, vec![idir("a"), idir("b"), ifile("keep.txt", 1)]),
            ilisting("/a", 1, vec![idir("deep"), ifile("x", 1)]),
            ilisting("/a/deep", 1, vec![ifile("y", 1)]),
            ilisting("/b", 1, vec![ifile("z", 1)]),
        ],
    );
    env.wait_ack(1).await;
    assert_eq!(env.paths().await.len(), 7);
    // "a" vanished from the root listing.
    env.agent.push_batch(
        "e1",
        2,
        vec![ilisting("/", 2, vec![idir("b"), ifile("keep.txt", 1)])],
    );
    env.wait_ack(2).await;
    assert_eq!(env.paths().await, ["/b", "/b/z", "/keep.txt"]);
    // The trigram index forgot them too.
    let hits: i64 = env
        .store()
        .read(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM entries_fts WHERE entries_fts MATCH '\"deep\"'",
                [],
                |r| r.get(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(hits, 0);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upsert_remove_and_clear() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 1, vec![idir("mnt"), idir("home")]),
            ilisting("/mnt", 1, vec![idir("share")]),
            ilisting("/mnt/share", 1, vec![ifile("one", 1), idir("d")]),
            ilisting("/home", 1, vec![ifile("old.txt", 1)]),
        ],
    );
    env.agent.push_batch(
        "e1",
        2,
        vec![
            IndexChange::Upsert {
                parent: "/home".into(),
                entry: ifile("new.txt", 2),
            },
            IndexChange::Remove {
                path: "/home/old.txt".into(),
            },
            IndexChange::Clear {
                dir: "/mnt/share".into(),
            },
        ],
    );
    env.wait_ack(2).await;
    assert_eq!(
        env.paths().await,
        ["/home", "/home/new.txt", "/mnt", "/mnt/share"]
    );
    // The cleared folder stays but is no longer "listed".
    let listed: i64 = env
        .store()
        .read(|c| {
            c.query_row(
                "SELECT listed FROM entries WHERE parent = '/mnt' AND name = 'share'",
                [],
                |r| r.get(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(listed, 0);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_batches_are_acked_and_skipped() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.agent.push_batch(
        "e1",
        2,
        vec![ilisting("/", 1, vec![ifile("a", 1), ifile("b", 1)])],
    );
    env.wait_ack(2).await;
    // The agent resends batch 2 with different content: acked, not applied.
    env.agent
        .push_batch("e1", 2, vec![ilisting("/", 1, vec![ifile("zzz", 1)])]);
    let agent = &env.agent;
    eventually(5, "the duplicate to be acked", || agent.acks() == [1, 2, 2]).await;
    assert_eq!(env.paths().await, ["/a", "/b"]);
    let cursor = keepnet_hub::index::ingest::cursor(env.store(), &env.node_id)
        .await
        .unwrap();
    assert_eq!(
        cursor,
        Some(IndexCursor {
            epoch: "e1".into(),
            seq: 2
        })
    );
    // No reconcile was started for a duplicate.
    assert!(
        !env.agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::DirStamps))
    );
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_epoch_replaces_the_cursor() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.agent.push_batch("e1", 2, vec![]);
    env.agent.push_batch("e1", 3, vec![]);
    env.wait_ack(3).await;
    // The agent restarted: epoch e2 starts at 1 again.
    env.agent.push_batch(
        "e2",
        1,
        vec![ilisting("/", 2, vec![ifile("a", 1), ifile("b", 1)])],
    );
    let agent = &env.agent;
    eventually(5, "the new epoch's batch to be acked", || {
        agent.acks().len() == 4
    })
    .await;
    assert_eq!(env.paths().await, ["/a", "/b"]);
    let cursor = keepnet_hub::index::ingest::cursor(env.store(), &env.node_id)
        .await
        .unwrap();
    assert_eq!(
        cursor,
        Some(IndexCursor {
            epoch: "e2".into(),
            seq: 1
        })
    );
    // A clean new epoch needs no reconcile.
    assert!(
        !env.agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::DirStamps))
    );
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gap_is_applied_and_starts_a_reconcile() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.wait_ack(1).await;
    // Batches 2..=4 are lost; 5 arrives.
    env.agent.push_batch(
        "e1",
        5,
        vec![ilisting("/", 2, vec![ifile("a", 1), ifile("late", 1)])],
    );
    env.wait_ack(5).await;
    assert_eq!(
        env.paths().await,
        ["/a", "/late"],
        "the batch is still applied"
    );
    let agent = &env.agent;
    eventually(5, "a DirStamps request", || {
        agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::DirStamps))
    })
    .await;
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_without_index_cannot_write_to_the_index() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    let agent =
        FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default()).await;
    agent.push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(agent.acks().is_empty());
    assert!(
        agent.index_requests().is_empty(),
        "no Start without the capability"
    );
    let n: i64 = hub
        .hub
        .state()
        .index
        .read(|c| c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(n, 0);
    // The connection is fine.
    assert!(hub.hub.state().agents.is_online(&joined.node_id));
    let status: keepnet_proto::api::IndexStatusList = hub
        .get(routes::INDEX_STATUS, &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(!status.nodes[0].supported);
    hub.shutdown().await;
}
