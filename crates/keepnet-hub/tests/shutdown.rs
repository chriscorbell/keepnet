//! A clean shutdown waits (with a limit) for the file changes that are
//! already running: their node requests complete, their audit rows are
//! written. A change that hangs doesn't hold the shutdown forever. Uses the
//! fake agent with `fs.write` and a slow `Delete`; nothing touches the disk.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::{Hub, eventually, within};
use keepnet_proto::agent::write::WriteRequest;
use keepnet_proto::api::{BatchResponse, ItemStatus};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::json;
use std::time::{Duration, Instant};

/// A hub with one node (`node-a`) whose writes take `delay_ms` each.
async fn env(delay_ms: u64, grace_secs: u64) -> (Hub, String, FakeAgent, tempfile::TempDir) {
    let hub = Hub::start_with(move |c| c.shutdown_grace_secs = grace_secs).await;
    let cookie = hub.setup_owner().await;
    let root = tempfile::tempdir().unwrap();
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let agent = FakeAgent::connect(
        &hub,
        &joined.credential,
        root.path(),
        FakeOpts::default().with_writes(delay_ms),
    )
    .await;
    eventually(10, "the node to come online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    (hub, cookie, agent, root)
}

/// The audit rows of `action` in the hub's database, once the hub is gone.
fn audit_rows(data: &std::path::Path, action: &str) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(data.join("keepnet.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT target, result FROM audit_log WHERE action = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([action], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Sends `DELETE`s for `paths` in a task of its own and returns once the
/// first one has reached the node (so the change is surely running).
async fn start_delete(
    hub: &Hub,
    cookie: &str,
    agent: &FakeAgent,
    paths: &[&str],
) -> tokio::task::JoinHandle<reqwest::Result<reqwest::Response>> {
    let req = hub
        .req(
            Method::POST,
            &routes::fill(routes::NODE_DELETE, &[("node", "node-a")]),
            Some(cookie),
        )
        .json(&json!({ "paths": paths }));
    let task = tokio::spawn(req.send());
    eventually(10, "the delete to reach the node", || {
        agent
            .requests()
            .iter()
            .any(|r| matches!(r, keepnet_proto::agent::AgentRequest::Write(_)))
    })
    .await;
    task
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_change_finishes_and_is_audited_before_the_hub_stops() {
    let (hub, cookie, agent, _root) = env(400, 30).await;
    let request = start_delete(&hub, &cookie, &agent, &["/a", "/b", "/c"]).await;
    // The three deletes take ~1.2 s; the shutdown starts during the first.
    let Hub {
        hub: running, data, ..
    } = hub;
    let state = running.state().clone();
    let started = Instant::now();
    within(20, "the hub to shut down", running.shutdown()).await;
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(700),
        "the shutdown didn't wait for the change: {took:?}"
    );
    assert_eq!(state.work.running(), 0, "nothing is left running");

    // The browser still got its answer: every item went through.
    let resp = within(10, "the answer", request).await.unwrap().unwrap();
    assert_eq!(resp.status(), 200);
    let body: BatchResponse = resp.json().await.unwrap();
    assert_eq!(body.results.len(), 3, "{body:?}");
    assert!(
        body.results.iter().all(|r| r.status == ItemStatus::Done),
        "{body:?}"
    );
    assert_eq!(
        agent.writes_done(),
        ["/a", "/b", "/c"].map(|p| WriteRequest::Delete { path: p.into() }),
        "the whole batch ran, in order"
    );
    let rows = audit_rows(data.path(), "file.delete");
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|(_, r)| r == "ok"), "{rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_that_hangs_does_not_hold_the_shutdown_forever() {
    // The node never answers; the grace period is one second.
    let (hub, cookie, agent, _root) = env(600_000, 1).await;
    let request = start_delete(&hub, &cookie, &agent, &["/a"]).await;
    let Hub {
        hub: running, data, ..
    } = hub;
    let started = Instant::now();
    within(20, "the hub to shut down", running.shutdown()).await;
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(900),
        "it didn't wait for the grace period: {took:?}"
    );
    assert!(
        took < Duration::from_secs(12),
        "a hanging change held the shutdown: {took:?}"
    );
    // The change was stopped, not completed.
    assert!(agent.writes_done().is_empty());
    // Whatever the browser saw, it is not hanging.
    let _ = within(10, "the answer", request).await;
    let rows = audit_rows(data.path(), "file.delete");
    assert!(
        rows.iter().all(|(_, r)| r != "ok"),
        "the delete never completed: {rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_hub_shuts_down_at_once() {
    let (hub, _cookie, _agent, _root) = env(0, 30).await;
    let started = Instant::now();
    hub.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
