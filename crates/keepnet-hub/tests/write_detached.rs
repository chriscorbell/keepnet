//! A browser that goes away mid-request must not stop a file change halfway:
//! the whole batch still runs, is audited, and updates pins. Uses the fake
//! agent with `fs.write` and a slow `Delete`; nothing touches the disk.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::{Hub, eventually};
use keepnet_proto::agent::write::WriteRequest;
use keepnet_proto::api::{AuditList, PinList};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::json;
use std::time::Duration;

const DELAY_MS: u64 = 400;

struct Env {
    hub: Hub,
    cookie: String,
    agent: FakeAgent,
    _root: tempfile::TempDir,
}

async fn env() -> Env {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let root = tempfile::tempdir().unwrap();
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let agent = FakeAgent::connect(
        &hub,
        &joined.credential,
        root.path(),
        FakeOpts::default().with_writes(DELAY_MS),
    )
    .await;
    eventually(10, "the node to come online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    Env {
        hub,
        cookie,
        agent,
        _root: root,
    }
}

async fn pin_paths(env: &Env) -> Vec<String> {
    let list: PinList = env
        .hub
        .get(routes::PINS, &env.cookie)
        .await
        .json()
        .await
        .unwrap();
    list.pins.into_iter().map(|p| p.path).collect()
}

async fn audit_rows(env: &Env, action: &str) -> Vec<(String, String)> {
    let list: AuditList = env
        .hub
        .get(routes::ADMIN_AUDIT, &env.cookie)
        .await
        .json()
        .await
        .unwrap();
    list.entries
        .into_iter()
        .filter(|e| e.action == action)
        .map(|e| (e.target, e.result))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_browser_request_does_not_stop_a_batch() {
    let env = env().await;
    for path in ["/a", "/b", "/c"] {
        let resp = env
            .hub
            .post_json(
                routes::PINS,
                Some(&env.cookie),
                json!({"node": "node-a", "path": path}),
            )
            .await;
        assert_eq!(resp.status(), 200);
    }

    // The browser gives up after 150 ms; the three deletes take ~1.2 s.
    let err = env
        .hub
        .req(
            Method::POST,
            &routes::fill(routes::NODE_DELETE, &[("node", "node-a")]),
            Some(&env.cookie),
        )
        .timeout(Duration::from_millis(150))
        .json(&json!({"paths": ["/a", "/b", "/c"]}))
        .send()
        .await
        .expect_err("the client should time out");
    assert!(err.is_timeout(), "{err}");

    let agent = &env.agent;
    eventually(15, "every delete to reach the agent", || {
        agent.writes_done().len() == 3
    })
    .await;
    assert_eq!(
        agent.writes_done(),
        ["/a", "/b", "/c"].map(|p| WriteRequest::Delete { path: p.into() }),
        "the batch ran in full and in order"
    );
    assert!(
        agent.shared.cancels.lock().unwrap().is_empty(),
        "nothing was cancelled on the agent"
    );

    // Audited and cleaned up, even though nobody was waiting.
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = audit_rows(&env, "file.delete").await;
        if rows.len() == 3 && pin_paths(&env).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|(_, r)| r == "ok"), "{rows:?}");
    assert!(pin_paths(&env).await.is_empty(), "pins follow the deletes");
    env.hub.shutdown().await;
}
