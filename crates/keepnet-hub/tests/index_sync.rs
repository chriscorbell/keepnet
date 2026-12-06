//! The start handshake, reconnect modes, reconcile by folder mtimes and
//! indexer status storage.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts, IndexScript, idir, ifile, ilisting, stamp};
use common::*;
use keepnet_proto::agent::index::{
    AgentIndexStatus, ExcludedMount, ExclusionReason, INDEX_WINDOW, IndexCursor, IndexPhase,
    IndexRequest, IndexSyncMode, NetworkMount, RESCAN_MAX_DIRS, WalkProgress,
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
async fn a_reconcile_cut_short_before_its_last_rescan_runs_again_after_a_journal_start() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;
    let stamps = vec![
        stamp("/", Some(10)),
        stamp("/a", Some(21)), // changed
        stamp("/b", Some(30)),
    ];
    let dir_stamps = |env: &IndexEnv| {
        env.agent
            .index_requests()
            .iter()
            .filter(|r| matches!(r, IndexRequest::DirStamps))
            .count()
    };
    // The agent restarted; the hub gets every stamp and asks for the
    // rescan, but the connection drops before the agent accepts it.
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Reconcile,
        epoch: "e2".into(),
        stamps: stamps.clone(),
        hold_rescans: true,
        ..IndexScript::default()
    })
    .await;
    let agent = &env.agent;
    eventually(5, "the rescan request", || !agent.rescans().is_empty()).await;
    assert!(
        keepnet_hub::index::ingest::reconcile_pending(env.store(), &env.node_id)
            .await
            .unwrap()
    );

    // Same agent process, so it resumes its journal: the hub still owes the
    // reconcile and runs it again.
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Journal,
        epoch: "e2".into(),
        stamps: stamps.clone(),
        ..IndexScript::default()
    })
    .await;
    let agent = &env.agent;
    eventually(5, "the rescan, again", || !agent.rescans().is_empty()).await;
    assert_eq!(env.agent.rescans(), [vec!["/a"]]);
    let store = env.store().clone();
    let id = env.node_id.clone();
    let mut cleared = false;
    for _ in 0..100 {
        if !keepnet_hub::index::ingest::reconcile_pending(&store, &id)
            .await
            .unwrap()
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert!(cleared, "the flag is cleared once the last rescan went out");

    // Carried through: the next journal start doesn't reconcile.
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Journal,
        epoch: "e2".into(),
        stamps,
        ..IndexScript::default()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(dir_stamps(&env), 0, "nothing owed");
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_start_settles_an_owed_reconcile() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    seed(&env).await;
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Reconcile,
        stamps: vec![stamp("/a", Some(21))],
        hold_rescans: true,
        ..IndexScript::default()
    })
    .await;
    let agent = &env.agent;
    eventually(5, "the rescan request", || !agent.rescans().is_empty()).await;
    env.reconnect(IndexSyncMode::Full).await;
    let store = env.store().clone();
    let id = env.node_id.clone();
    let mut cleared = false;
    for _ in 0..100 {
        if !keepnet_hub::index::ingest::reconcile_pending(&store, &id)
            .await
            .unwrap()
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert!(cleared, "a full walk lists everything");
    assert!(
        !env.agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::DirStamps))
    );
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

/// Holds the index writer for `ms` milliseconds from a background task.
fn hold_writer(env: &IndexEnv, ms: u64) -> tokio::task::JoinHandle<()> {
    let store = env.store().clone();
    tokio::spawn(async move {
        store
            .write(move |_| {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                Ok(())
            })
            .await
            .unwrap();
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_that_fails_for_good_starts_a_reconcile_even_if_nothing_follows() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.wait_ack(1).await;
    let stamps = |env: &IndexEnv| {
        env.agent
            .index_requests()
            .iter()
            .filter(|r| matches!(r, IndexRequest::DirStamps))
            .count()
    };
    assert_eq!(stamps(&env), 0);
    // Make every cursor update fail.
    env.store()
        .write(|c| {
            c.execute_batch(
                "CREATE TRIGGER boom BEFORE UPDATE ON index_nodes \
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
        })
        .await
        .unwrap();
    env.agent.push_batch(
        "e1",
        2,
        vec![ilisting("/", 2, vec![ifile("a", 1), ifile("b", 1)])],
    );
    // Three attempts (with backoff), no ack, and then the hub asks for the
    // folder stamps on its own: no later batch is needed to show the gap.
    let e = &env;
    eventually(10, "the reconcile", || stamps(e) >= 1).await;
    assert!(!env.agent.acks().contains(&2));
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_that_ignores_the_ack_window_is_disconnected_alone() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    // A second, well-behaved node.
    let other = env.hub.enroll(&env.cookie, Some("node-b")).await;
    let root = tempfile::tempdir().unwrap();
    let agent_b = FakeAgent::connect(
        &env.hub,
        &other.credential,
        root.path(),
        FakeOpts::default().with_index(),
    )
    .await;
    agent_b.push_batch("b1", 1, vec![ilisting("/", 1, vec![ifile("b", 1)])]);
    eventually(5, "node-b's first batch", || agent_b.acks() == [1]).await;

    // The writer is busy, and the agent keeps sending anyway.
    let hold = hold_writer(&env, 1500);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    for seq in 1..=200u64 {
        env.agent.push_batch("e1", seq, vec![]);
    }
    let code = env.agent.closed(5).await;
    assert_eq!(code, Some(1008), "the hub closes the connection");
    let goodbyes = env.agent.shared.goodbyes.lock().unwrap().clone();
    assert!(
        goodbyes
            .iter()
            .any(|g| g.message.contains("unacknowledged")),
        "{goodbyes:?}"
    );
    hold.await.unwrap();
    // node-b is untouched and keeps working.
    assert!(env.hub.hub.state().agents.is_online(&other.node_id));
    agent_b.push_batch("b1", 2, vec![]);
    eventually(5, "node-b's next batch", || agent_b.acks() == [1, 2]).await;
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn statuses_never_crowd_batches_out_of_the_queue() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    let status = |n: u64| AgentIndexStatus {
        phase: IndexPhase::Walking,
        watched_dirs: n,
        ..Default::default()
    };
    // The writer is busy (a long prune, say): the first batch waits for it,
    // and the agent keeps reporting its progress meanwhile.
    let hold = hold_writer(&env, 1500);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    env.agent.push_batch("e1", 1, vec![]);
    for n in 1..=200 {
        env.agent.push_index_status(status(n));
    }
    // The rest of the agent's window still fits.
    for seq in 2..=INDEX_WINDOW as u64 {
        env.agent.push_batch("e1", seq, vec![]);
    }
    hold.await.unwrap();
    env.wait_ack(INDEX_WINDOW as u64).await;
    assert!(env.hub.hub.state().agents.is_online(&env.node_id));
    // The newest status is the one that stays.
    let mut last = None;
    for _ in 0..100 {
        let s = env.index_status().await;
        last = s.nodes[0].agent.clone();
        if last.as_ref().is_some_and(|a| a.watched_dirs == 200) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert_eq!(last, Some(status(200)));
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replaced_connection_cannot_apply_what_it_still_had_queued() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.wait_ack(1).await;
    let hold = hold_writer(&env, 1000);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // The old process queues a batch ...
    env.agent.push_batch(
        "e1",
        2,
        vec![ilisting("/", 2, vec![ifile("a", 1), ifile("stale", 1)])],
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // ... and a newer process of the same node connects (its Start does not
    // need the busy writer).
    let mut opts = FakeOpts::default().with_index();
    opts.index.mode = IndexSyncMode::Full;
    let newer = FakeAgent::connect(&env.hub, &env.credential, env.root.path(), opts).await;
    eventually(5, "the new agent's Start", || !newer.starts().is_empty()).await;
    newer.push_batch("e2", 1, vec![ilisting("/x", 3, vec![ifile("fresh", 1)])]);
    hold.await.unwrap();
    eventually(5, "the new agent's batch", || newer.acks() == [1]).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        env.paths().await,
        ["/a", "/x", "/x/fresh"],
        "the old connection's queued batch was not applied"
    );
    let c = keepnet_hub::index::ingest::cursor(env.store(), &env.node_id)
        .await
        .unwrap();
    assert_eq!(
        c,
        Some(IndexCursor {
            epoch: "e2".into(),
            seq: 1
        }),
        "the cursor did not go back to the old epoch"
    );
    env.agent = newer;
    env.hub.shutdown().await;
}
