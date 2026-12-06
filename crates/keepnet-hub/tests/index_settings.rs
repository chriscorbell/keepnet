//! Index settings, network-mount opt-ins and rescans over the HTTP API.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts, IndexScript, ifile, ilisting};
use common::*;
use keepnet_proto::agent::index::{
    AgentIndexStatus, IndexPhase, IndexRequest, IndexSyncMode, NetworkMount,
};
use keepnet_proto::api::IndexSettingsView;
use keepnet_proto::ignore::DEFAULT_IGNORE;
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::json;

fn mounts_path(id: &str) -> String {
    routes::fill(routes::INDEX_NODE_NETWORK_MOUNTS, &[("id", id)])
}

fn rescan_path(id: &str) -> String {
    routes::fill(routes::INDEX_NODE_RESCAN, &[("id", id)])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_start_with_the_defaults() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    let view: IndexSettingsView = env
        .hub
        .get(routes::INDEX_SETTINGS, &env.cookie)
        .await
        .json()
        .await
        .unwrap();
    let defaults: Vec<String> = DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect();
    assert_eq!(view.ignore, defaults);
    assert_eq!(view.default_ignore, defaults);
    assert_eq!(view.nodes.len(), 1);
    assert_eq!(view.nodes[0].node, "node-a");
    assert!(view.nodes[0].network_mounts.is_empty());
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ignore_list_is_validated_saved_pushed_and_audited() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;

    // Invalid patterns are refused and change nothing.
    for bad in [
        json!({"ignore": ["**/x"]}),
        json!({"ignore": ["a/b"]}),
        json!({"ignore": ["ok", "/"]}),
        json!({"ignore": (0..501).map(|i| format!("p{i}")).collect::<Vec<_>>()}),
    ] {
        let resp = env.put_json(routes::INDEX_IGNORE, bad.clone()).await;
        assert_eq!(
            error_code(resp).await,
            (400, "invalid_request".into()),
            "{bad}"
        );
    }
    assert!(
        env.agent
            .index_requests()
            .iter()
            .all(|r| !matches!(r, IndexRequest::Settings { .. }))
    );

    // A good list is stored, answered with the full view and pushed.
    let resp = env
        .put_json(
            routes::INDEX_IGNORE,
            json!({"ignore": ["*.tmp", "/srv/skip/", "# note"]}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let view: IndexSettingsView = resp.json().await.unwrap();
    assert_eq!(view.ignore, ["*.tmp", "/srv/skip/", "# note"]);
    assert_eq!(view.default_ignore.len(), DEFAULT_IGNORE.len());
    let agent = &env.agent;
    eventually(5, "settings pushed", || {
        agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::Settings { .. }))
    })
    .await;
    let pushed: Vec<_> = env
        .agent
        .index_requests()
        .into_iter()
        .filter_map(|r| match r {
            IndexRequest::Settings { settings } => Some(settings),
            _ => None,
        })
        .collect();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].ignore, ["*.tmp", "/srv/skip/", "# note"]);

    // The next connection gets it in Start; an empty list is allowed.
    env.reconnect(IndexSyncMode::Full).await;
    assert_eq!(
        env.agent.starts()[0].0.ignore,
        ["*.tmp", "/srv/skip/", "# note"]
    );
    let resp = env
        .put_json(routes::INDEX_IGNORE, json!({"ignore": []}))
        .await;
    assert_eq!(resp.status(), 200);

    let actions = env.audit_actions().await;
    assert!(
        actions
            .iter()
            .any(|(a, t)| a == "index.settings_changed" && t == "ignore"),
        "{actions:?}"
    );
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_made_while_offline_arrive_with_the_next_start() {
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent.kill();
    let (state, id) = (env.hub.hub.state().clone(), env.node_id.clone());
    eventually(5, "offline", || !state.agents.is_online(&id)).await;
    let resp = env
        .put_json(routes::INDEX_IGNORE, json!({"ignore": ["only-this/"]}))
        .await;
    assert_eq!(resp.status(), 200);
    let resp = env
        .put_json(
            &mounts_path(&env.node_id),
            json!({"enabled": ["/mnt/share"]}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    env.reconnect(IndexSyncMode::Full).await;
    let (settings, _) = &env.agent.starts()[0];
    assert_eq!(settings.ignore, ["only-this/"]);
    assert_eq!(settings.network_mounts, ["/mnt/share"]);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_mount_opt_ins() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    // The agent reports two network mounts.
    env.agent.push_index_status(AgentIndexStatus {
        phase: IndexPhase::Watching,
        network_mounts: vec![
            NetworkMount {
                mount_point: "/mnt/a".into(),
                fs_type: "nfs4".into(),
                enabled: false,
            },
            NetworkMount {
                mount_point: "/mnt/b".into(),
                fs_type: "cifs".into(),
                enabled: false,
            },
        ],
        ..Default::default()
    });
    let view = loop {
        let v: IndexSettingsView = env
            .hub
            .get(routes::INDEX_SETTINGS, &env.cookie)
            .await
            .json()
            .await
            .unwrap();
        if !v.nodes[0].network_mounts.is_empty() {
            break v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    };
    let shown: Vec<_> = view.nodes[0]
        .network_mounts
        .iter()
        .map(|m| (m.mount_point.as_str(), m.fs_type.as_str(), m.enabled))
        .collect();
    assert_eq!(
        shown,
        [("/mnt/a", "nfs4", false), ("/mnt/b", "cifs", false)]
    );

    // Opt in to /mnt/b (and a mount the agent doesn't report).
    let resp = env
        .put_json(
            &mounts_path(&env.node_id),
            json!({"enabled": ["/mnt/b", "/mnt//old/"]}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let view: IndexSettingsView = resp.json().await.unwrap();
    let shown: Vec<_> = view.nodes[0]
        .network_mounts
        .iter()
        .map(|m| (m.mount_point.as_str(), m.enabled))
        .collect();
    assert_eq!(
        shown,
        [("/mnt/a", false), ("/mnt/b", true), ("/mnt/old", true)]
    );
    let agent = &env.agent;
    eventually(5, "mounts pushed", || {
        agent.index_requests().iter().any(|r| {
            matches!(r, IndexRequest::Settings { settings }
                if settings.network_mounts == ["/mnt/b", "/mnt/old"])
        })
    })
    .await;

    // Validation and unknown nodes.
    let resp = env
        .put_json(
            &mounts_path(&env.node_id),
            json!({"enabled": ["relative/path"]}),
        )
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    let resp = env
        .put_json(&mounts_path("no-such-node"), json!({"enabled": ["/mnt/x"]}))
        .await;
    assert_eq!(error_code(resp).await, (404, "node_not_found".into()));
    assert!(
        env.audit_actions()
            .await
            .iter()
            .any(|(a, t)| a == "index.settings_changed" && t == "node-a")
    );
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn index_mutations_need_the_csrf_header_and_a_session() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    // No CSRF header.
    let resp = env
        .hub
        .http
        .put(env.hub.url(routes::INDEX_IGNORE))
        .header("cookie", &env.cookie)
        .json(&json!({"ignore": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (403, "csrf_required".into()));
    // No session.
    let resp = env
        .hub
        .req(Method::PUT, routes::INDEX_IGNORE, None)
        .json(&json!({"ignore": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let resp = env
        .hub
        .req(Method::POST, &rescan_path(&env.node_id), None)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rescan_endpoint() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    let resp = env
        .hub
        .req(Method::POST, &rescan_path(&env.node_id), Some(&env.cookie))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert!(
        env.agent
            .index_requests()
            .iter()
            .any(|r| matches!(r, IndexRequest::FullRescan))
    );
    assert!(
        env.audit_actions()
            .await
            .iter()
            .any(|(a, t)| a == "index.rescan" && t == "node-a")
    );

    // Unknown node.
    let resp = env
        .hub
        .req(Method::POST, &rescan_path("nope"), Some(&env.cookie))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (404, "node_not_found".into()));

    // An agent without the capability.
    let joined = env.hub.enroll(&env.cookie, Some("node-old")).await;
    let root = tempfile::tempdir().unwrap();
    let _old = FakeAgent::connect(
        &env.hub,
        &joined.credential,
        root.path(),
        FakeOpts::default(),
    )
    .await;
    let state = env.hub.hub.state().clone();
    let id = joined.node_id.clone();
    eventually(5, "old agent online", || state.agents.is_online(&id)).await;
    let resp = env
        .hub
        .req(
            Method::POST,
            &rescan_path(&joined.node_id),
            Some(&env.cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (501, "unsupported".into()));

    // Offline.
    env.agent.kill();
    let state = env.hub.hub.state().clone();
    let id = env.node_id.clone();
    eventually(5, "offline", || !state.agents.is_online(&id)).await;
    let resp = env
        .hub
        .req(Method::POST, &rescan_path(&env.node_id), Some(&env.cookie))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_survive_the_node_going_through_other_modes() {
    // A smoke test that a Journal-mode reconnect still carries the settings.
    let mut env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent
        .push_batch("e1", 1, vec![ilisting("/", 1, vec![ifile("a", 1)])]);
    env.wait_ack(1).await;
    env.put_json(routes::INDEX_IGNORE, json!({"ignore": ["x"]}))
        .await;
    env.reconnect_scripted(IndexScript {
        mode: IndexSyncMode::Journal,
        ..IndexScript::default()
    })
    .await;
    let (settings, cursor) = &env.agent.starts()[0];
    assert_eq!(settings.ignore, ["x"]);
    assert_eq!(cursor.as_ref().unwrap().seq, 1);
    env.hub.shutdown().await;
}
