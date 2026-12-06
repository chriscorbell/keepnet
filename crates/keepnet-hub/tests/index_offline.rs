//! Browsing an offline node from the index, and cleaning up when a node is
//! deleted.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts, idir, ifile, ilisting};
use common::*;
use keepnet_proto::agent::index::{IndexChange, IndexSyncMode};
use keepnet_proto::api::{ListResponse, StatResponse};
use keepnet_proto::{EntryKind, FileCategory, routes};
use reqwest::Method;

async fn offline(env: &IndexEnv) {
    env.agent.kill();
    let (state, id) = (env.hub.hub.state().clone(), env.node_id.clone());
    eventually(5, "the node to go offline", || !state.agents.is_online(&id)).await;
}

async fn seed(env: &IndexEnv) {
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 1, vec![idir("srv"), idir("mnt")]),
            ilisting("/srv", 1, vec![idir("data")]),
            ilisting(
                "/srv/data",
                1,
                vec![
                    ifile("a.txt", 12),
                    idir("empty"),
                    idir("sub"),
                    ifile("clip.mp4", 900),
                ],
            ),
            ilisting("/srv/data/empty", 1, vec![]),
            ilisting("/srv/data/sub", 1, vec![ifile("deep.md", 3)]),
            ilisting("/mnt", 1, vec![idir("share")]),
            IndexChange::Clear {
                dir: "/mnt/share".into(),
            },
        ],
    );
    env.wait_ack(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_nodes_list_from_the_index() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;

    // Online: answered by the agent, as before.
    std::fs::write(env.root.path().join("live.txt"), b"x").unwrap();
    let live: ListResponse = env.list("node-a", "/").await.json().await.unwrap();
    assert!(!live.cached);
    let names: Vec<_> = live.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["live.txt"]);

    offline(&env).await;

    // Offline: the cached listing, flagged.
    let resp = env.list("node-a", "/srv/data").await;
    assert_eq!(resp.status(), 200);
    let list: ListResponse = resp.json().await.unwrap();
    assert!(list.cached);
    assert_eq!(list.node, "node-a");
    assert_eq!(list.path, "/srv/data");
    let mut sorted = list.entries.clone();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let got: Vec<_> = sorted
        .iter()
        .map(|e| (e.name.as_str(), e.path.as_str(), e.kind, e.category, e.size))
        .collect();
    assert_eq!(
        got,
        [
            (
                "a.txt",
                "/srv/data/a.txt",
                EntryKind::File,
                FileCategory::Document,
                12
            ),
            (
                "clip.mp4",
                "/srv/data/clip.mp4",
                EntryKind::File,
                FileCategory::Video,
                900
            ),
            (
                "empty",
                "/srv/data/empty",
                EntryKind::Dir,
                FileCategory::Folder,
                0
            ),
            (
                "sub",
                "/srv/data/sub",
                EntryKind::Dir,
                FileCategory::Folder,
                0
            ),
        ]
    );
    assert!(
        list.entries
            .iter()
            .all(|e| e.mtime_ms == Some(1_700_000_000_000))
    );

    // The root lists its folders and never the hidden root row.
    let root: ListResponse = env.list("node-a", "/").await.json().await.unwrap();
    assert!(root.cached);
    let mut names: Vec<_> = root.entries.iter().map(|e| e.name.clone()).collect();
    names.sort();
    assert_eq!(names, ["mnt", "srv"]);

    // A listed, empty folder is an empty listing.
    let empty: ListResponse = env
        .list("node-a", "/srv/data/empty")
        .await
        .json()
        .await
        .unwrap();
    assert!(empty.cached);
    assert!(empty.entries.is_empty());

    // An indexed file isn't a folder, like online.
    let resp = env.list("node-a", "/srv/data/a.txt").await;
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "not_a_directory");

    // Not in the index: 503 with a message that says why.
    for missing in ["/nope", "/mnt/share"] {
        let resp = env.list("node-a", missing).await;
        let status = resp.status().as_u16();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(status, 503, "{missing}");
        assert_eq!(body["error"]["code"], "node_offline", "{missing}");
        assert_eq!(
            body["error"]["message"], "node-a is offline and this folder isn't in the index",
            "{missing}"
        );
    }
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_stat_answers_from_the_index_when_it_can() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;
    offline(&env).await;
    let stat = |path: &'static str| {
        env.hub
            .req(Method::GET, "/api/v1/nodes/node-a/stat", Some(&env.cookie))
            .query(&[("path", path)])
            .send()
    };
    let resp = stat("/srv/data/clip.mp4").await.unwrap();
    assert_eq!(resp.status(), 200);
    let s: StatResponse = resp.json().await.unwrap();
    assert_eq!(s.entry.size, 900);
    assert_eq!(s.entry.path, "/srv/data/clip.mp4");
    let resp = stat("/srv/data/sub").await.unwrap();
    let s: StatResponse = resp.json().await.unwrap();
    assert_eq!(s.entry.kind, EntryKind::Dir);
    // Not in the index: the usual offline error.
    let resp = stat("/nope").await.unwrap();
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_was_never_indexed_has_nothing_to_show() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let _ = hub.enroll(&cookie, Some("node-a")).await;
    let resp = hub
        .req(Method::GET, "/api/v1/nodes/node-a/list", Some(&cookie))
        .query(&[("path", "/")])
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_node_removes_its_index_only() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;

    // A second node with its own rows.
    let other = env.hub.enroll(&env.cookie, Some("node-b")).await;
    let root = tempfile::tempdir().unwrap();
    let agent_b = FakeAgent::connect(
        &env.hub,
        &other.credential,
        root.path(),
        FakeOpts::default().with_index(),
    )
    .await;
    agent_b.push_batch("b1", 1, vec![ilisting("/", 1, vec![ifile("b.txt", 1)])]);
    eventually(5, "node-b's batch", || agent_b.acks() == [1]).await;

    let count = |store: keepnet_hub::index::IndexStore, id: String| async move {
        store
            .read(move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM entries e JOIN index_nodes n ON n.nkey = e.nkey WHERE n.node_id = ?1",
                    [id],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
            .unwrap()
    };
    assert!(count(env.store().clone(), env.node_id.clone()).await > 5);

    let resp = env
        .hub
        .req(
            Method::DELETE,
            &routes::fill(routes::ADMIN_NODE, &[("id", &env.node_id)]),
            Some(&env.cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);

    // The rows go (in the background), the cursor row too; node-b stays.
    let (store, id) = (env.store().clone(), env.node_id.clone());
    let mut tries = 0;
    loop {
        let n = count(store.clone(), id.clone()).await;
        let cursor = keepnet_hub::index::ingest::cursor(&store, &id)
            .await
            .unwrap();
        if n == 0 && cursor.is_none() {
            break;
        }
        tries += 1;
        assert!(tries < 200, "the index of the deleted node never went away");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(count(env.store().clone(), other.node_id.clone()).await, 2);
    let status = env.index_status().await;
    assert_eq!(status.nodes.len(), 1);
    assert_eq!(status.nodes[0].node, "node-b");
    assert_eq!(status.nodes[0].entries, 1);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn index_data_of_vanished_nodes_is_purged() {
    use keepnet_hub::index::ingest::{ListingState, apply_batch, cursor};
    use keepnet_proto::agent::index::IndexBatch;
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    // Rows for a node the main database doesn't know (a removal that was
    // interrupted by a restart, say).
    let state = hub.hub.state().clone();
    apply_batch(
        &state.index,
        &state.index_counts,
        "ghost-node",
        ListingState::default(),
        IndexBatch {
            epoch: "e".into(),
            seq: 1,
            changes: vec![ilisting("/", 1, vec![ifile("ghost.txt", 1)])],
        },
    )
    .await
    .1
    .unwrap();
    assert!(cursor(&state.index, "ghost-node").await.unwrap().is_some());
    // The first index-capable agent to connect triggers the cleanup.
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    let agent = FakeAgent::connect(
        &hub,
        &joined.credential,
        root.path(),
        FakeOpts::default().with_index(),
    )
    .await;
    agent.push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    eventually(5, "the real node's batch", || agent.acks() == [1]).await;
    for _ in 0..200 {
        if cursor(&state.index, "ghost-node").await.unwrap().is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(cursor(&state.index, "ghost-node").await.unwrap().is_none());
    assert!(
        cursor(&state.index, &joined.node_id)
            .await
            .unwrap()
            .is_some()
    );
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_drive_rows_match_normalized_request_paths() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 1, vec![idir("c:"), ifile("readme", 1)]),
            ilisting("/c:", 1, vec![ifile("boot.ini", 3)]),
        ],
    );
    env.wait_ack(1).await;
    offline(&env).await;
    // The request path is normalized to "/C:", which must find the rows.
    let sub: ListResponse = env.list("node-a", "/c:").await.json().await.unwrap();
    let names: Vec<_> = sub.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, ["/C:/boot.ini"]);
    let top: ListResponse = env.list("node-a", "/").await.json().await.unwrap();
    let mut names: Vec<_> = top.entries.iter().map(|e| e.path.as_str()).collect();
    names.sort();
    assert_eq!(names, ["/C:", "/readme"]);
    env.hub.shutdown().await;
}

/// Batches that were queued when the node was deleted must not bring its
/// index back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_batches_of_a_deleted_node_leave_no_rows_behind() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.wait_ack(1).await;

    // Keep the index writer busy so batches pile up behind it.
    let store = env.store().clone();
    let hold = tokio::spawn(async move {
        store
            .write(|_| {
                std::thread::sleep(std::time::Duration::from_millis(800));
                Ok(())
            })
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    for seq in 2..=6u64 {
        env.agent.push_batch(
            "e1",
            seq,
            vec![ilisting(
                "/",
                seq as i64,
                vec![ifile(&format!("late{seq}"), 1)],
            )],
        );
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let resp = env
        .hub
        .req(
            Method::DELETE,
            &routes::fill(routes::ADMIN_NODE, &[("id", &env.node_id)]),
            Some(&env.cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    hold.await.unwrap().unwrap();

    // Give the apply task and the background removal time to settle.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let (rows, nodes): (i64, i64) = env
        .store()
        .read(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM index_nodes", [], |r| r.get(0))?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((rows, nodes), (0, 0), "no ghost rows, no ghost node row");
    env.hub.shutdown().await;
}
