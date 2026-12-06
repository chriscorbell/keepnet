//! The start handshake, reconnect modes, reconcile by folder mtimes and
//! indexer status storage.

mod common;

use common::fake_agent::{IndexScript, idir, ifile, ilisting, stamp};
use common::*;
use keepnet_proto::agent::index::{
    AgentIndexStatus, ExcludedMount, ExclusionReason, IndexCursor, IndexPhase, IndexRequest,
    IndexSyncMode, NetworkMount, RESCAN_MAX_DIRS, WalkProgress,
};
use keepnet_proto::ignore::DEFAULT_IGNORE;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_carries_settings_and_the_stored_cursor() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    // A first connection: no cursor, default settings.
    let starts = env.agent.starts();
    assert_eq!(starts.len(), 1);
    let (settings, cursor) = &starts[0];
    assert_eq!(cursor, &None);
    assert_eq!(
        settings.ignore,
        DEFAULT_IGNORE
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    );
    assert!(settings.network_mounts.is_empty());

    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.agent.push_batch("e1", 2, vec![]);
    env.wait_ack(2).await;

    // Reconnect in journal mode: the hub sends the stored cursor, and the
    // agent's resent batches (after the cursor) are applied.
    env.reconnect(IndexSyncMode::Journal).await;
    let (_, cursor) = &env.agent.starts()[0];
    assert_eq!(
        cursor,
        &Some(IndexCursor {
            epoch: "e1".into(),
            seq: 2
        })
    );
    env.agent.push_batch(
        "e1",
        3,
        vec![ilisting("/", 2, vec![ifile("a", 1), ifile("b", 1)])],
    );
    env.wait_ack(3).await;
    assert_eq!(env.paths().await, ["/a", "/b"]);
    assert!(
        !env.agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::DirStamps)),
        "journal mode needs no reconcile"
    );
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_agents_are_left_alone() {
    let env = IndexEnv::start(IndexSyncMode::Disabled).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(env.agent.index_requests().len(), 1, "only Start");
    env.hub.shutdown().await;
}

/// Builds the index the reconcile tests compare against: "/" (mtime 10),
/// "/a" (20), "/b" (30) were listed; "/c" is a known folder that was never
/// listed.
async fn seed(env: &IndexEnv) {
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 10, vec![idir("a"), idir("b"), idir("c")]),
            ilisting("/a", 20, vec![ifile("x", 1)]),
            ilisting("/b", 30, vec![ifile("y", 1)]),
        ],
    );
    env.wait_ack(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconcile_asks_for_exactly_the_changed_folders() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;
    // The agent restarted and can't replay its journal: it answers Start
    // with `reconcile`, and the hub compares folder mtimes.
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Reconcile,
        stamps: vec![
            stamp("/", Some(10)),  // unchanged
            stamp("/a", Some(21)), // newer
            stamp("/b", Some(30)), // unchanged
            stamp("/c", Some(5)),  // known folder, never listed
            stamp("/d", Some(40)), // unknown folder
            stamp("/e", None),     // mtime unknown: can't prove it unchanged
        ],
        stamps_chunk: 2,
        ..IndexScript::default()
    })
    .await;
    let agent = &env.agent;
    eventually(5, "the rescans", || !agent.rescans().is_empty()).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        env.agent.rescans(),
        [vec!["/a", "/c", "/d", "/e"]],
        "one group, only what differs, in stamp order"
    );
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missed_batch_triggers_the_same_comparison() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Full,
        stamps: vec![
            stamp("/", Some(10)),
            stamp("/a", Some(99)),
            stamp("/b", Some(30)),
        ],
        ..IndexScript::default()
    })
    .await;
    assert!(env.agent.rescans().is_empty());
    env.agent.push_batch("e9", 4, vec![]); // new epoch not starting at 1: a gap
    let agent = &env.agent;
    eventually(5, "the rescan", || !agent.rescans().is_empty()).await;
    assert_eq!(env.agent.rescans(), [vec!["/a"]]);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rescans_go_out_in_groups_of_at_most_500() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Reconcile,
        stamps: (0..1200)
            .map(|i| stamp(&format!("/new/d{i}"), Some(1)))
            .collect(),
        stamps_chunk: 300,
        ..IndexScript::default()
    })
    .await;
    let agent = &env.agent;
    eventually(5, "all rescans", || {
        agent.rescans().iter().map(Vec::len).sum::<usize>() == 1200
    })
    .await;
    let sizes: Vec<usize> = env.agent.rescans().iter().map(Vec::len).collect();
    assert!(sizes.iter().all(|n| *n <= RESCAN_MAX_DIRS), "{sizes:?}");
    assert_eq!(sizes, [500, 500, 200]);
    // Order is kept across groups.
    let flat: Vec<String> = env.agent.rescans().into_iter().flatten().collect();
    assert_eq!(flat.first().unwrap(), "/new/d0");
    assert_eq!(flat.last().unwrap(), "/new/d1199");
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_is_stored_served_and_kept_offline() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    let status = AgentIndexStatus {
        phase: IndexPhase::Walking,
        roots: vec!["/srv/data".into()],
        excluded: vec![ExcludedMount {
            mount_point: "/proc".into(),
            fs_type: "proc".into(),
            reason: ExclusionReason::Pseudo,
        }],
        network_mounts: vec![NetworkMount {
            mount_point: "/mnt/share".into(),
            fs_type: "nfs4".into(),
            enabled: false,
        }],
        watched_dirs: 12,
        unwatched_dirs: 3,
        walk: Some(WalkProgress {
            dirs: 4,
            entries: 40,
            started_ms: 1,
        }),
        ..Default::default()
    };
    env.agent.push_index_status(status.clone());
    env.agent.push_batch(
        "e1",
        1,
        vec![ilisting("/", 1, vec![ifile("a", 1), idir("b")])],
    );
    env.wait_ack(1).await;
    let cookie = env.cookie.clone();
    let got = {
        let mut got = None;
        for _ in 0..100 {
            let s = env.index_status().await;
            if s.nodes[0].agent.is_some() {
                got = Some(s);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        got.expect("status stored")
    };
    let n = &got.nodes[0];
    assert_eq!(n.node, "node-a");
    assert_eq!(n.node_id, env.node_id);
    assert!(n.online && n.supported);
    assert_eq!(n.entries, 2);
    assert!(n.last_update_ms.is_some());
    assert_eq!(n.agent.as_ref().unwrap(), &status);

    // Still there when the agent is gone.
    env.agent.kill();
    let (state, id) = (env.hub.hub.state().clone(), env.node_id.clone());
    eventually(5, "offline", || !state.agents.is_online(&id)).await;
    let after: keepnet_proto::api::IndexStatusList = env
        .hub
        .get(keepnet_proto::routes::INDEX_STATUS, &cookie)
        .await
        .json()
        .await
        .unwrap();
    let n = &after.nodes[0];
    assert!(!n.online);
    assert!(n.supported, "the flag is remembered");
    assert_eq!(n.entries, 2);
    assert_eq!(n.agent.as_ref().unwrap(), &status);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_endpoints_need_a_session() {
    let hub = Hub::start().await;
    let _cookie = hub.setup_owner().await;
    let resp = hub
        .req(
            reqwest::Method::GET,
            keepnet_proto::routes::INDEX_STATUS,
            None,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    hub.shutdown().await;
}
