//! `GET /api/v1/nodes/{node}/details`: the Details pane's data.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts, idir, ifile, ilisting};
use common::*;
use keepnet_proto::EntryKind;
use keepnet_proto::agent::AgentRequest;
use keepnet_proto::agent::index::IndexSyncMode;
use keepnet_proto::api::DetailsResponse;
use reqwest::Method;

struct Env {
    hub: Hub,
    cookie: String,
    agent: FakeAgent,
    _root: tempfile::TempDir,
}

async fn env_with(opts: FakeOpts) -> Env {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("hello.txt"), b"hello world\n").unwrap();
    std::fs::create_dir_all(root.path().join("docs/sub")).unwrap();
    std::fs::write(root.path().join("docs/a.md"), b"# a\n").unwrap();
    std::fs::write(root.path().join("docs/.hidden"), b"h").unwrap();
    let agent = FakeAgent::connect(&hub, &joined.credential, root.path(), opts).await;
    eventually(5, "agent online", || {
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

impl Env {
    async fn details(&self, path: &str) -> reqwest::Response {
        self.hub
            .req(
                Method::GET,
                "/api/v1/nodes/node-a/details",
                Some(&self.cookie),
            )
            .query(&[("path", path)])
            .send()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn an_online_agent_with_details_answers_them() {
    let e = env_with(FakeOpts::default().with_details()).await;

    let resp = e.details("/hello.txt").await;
    assert_eq!(resp.status(), 200);
    let d: DetailsResponse = resp.json().await.unwrap();
    assert_eq!(d.node, "node-a");
    assert_eq!(d.entry.path, "/hello.txt");
    assert_eq!(d.entry.size, 12);
    assert!(!d.cached);
    let details = d.details.expect("details");
    assert_eq!(details.owner.as_deref(), Some("alice"));
    assert_eq!(details.mode, Some(0o644));
    assert_eq!(details.item_count, None);

    // A folder carries its item count (hidden entries included); the path is
    // normalized like the other endpoints'.
    let d: DetailsResponse = e.details("/docs//").await.json().await.unwrap();
    assert_eq!(d.entry.kind, EntryKind::Dir);
    assert_eq!(d.entry.path, "/docs");
    assert_eq!(d.details.unwrap().item_count, Some(3));

    // The agent was asked for details, not for a stat.
    let reqs = e.agent.requests();
    assert!(reqs.contains(&AgentRequest::Details {
        path: "/hello.txt".into()
    }));
    assert!(reqs.contains(&AgentRequest::Details {
        path: "/docs".into()
    }));
    assert!(!reqs.iter().any(|r| matches!(r, AgentRequest::Stat { .. })));
    e.hub.shutdown().await;
}

#[tokio::test]
async fn an_older_agent_gets_the_entry_without_details() {
    let e = env_with(FakeOpts::default()).await;
    let resp = e.details("/hello.txt").await;
    assert_eq!(resp.status(), 200);
    let d: DetailsResponse = resp.json().await.unwrap();
    assert_eq!(d.entry.size, 12);
    assert_eq!(d.details, None);
    assert!(!d.cached);
    // `details` is present as null, not left out.
    let raw: serde_json::Value = e.details("/hello.txt").await.json().await.unwrap();
    assert!(raw["details"].is_null() && raw.get("details").is_some());
    let reqs = e.agent.requests();
    assert!(
        !reqs
            .iter()
            .any(|r| matches!(r, AgentRequest::Details { .. }))
    );
    assert!(reqs.iter().any(|r| matches!(r, AgentRequest::Stat { .. })));
    e.hub.shutdown().await;
}

#[tokio::test]
async fn errors_map_like_stat() {
    let e = env_with(FakeOpts::default().with_details()).await;
    let got = error_code(e.details("/missing").await).await;
    assert_eq!(got, (404, "not_found".to_string()));
    let got = error_code(e.details("relative").await).await;
    assert_eq!(got.0, 400);
    let resp = e
        .hub
        .get("/api/v1/nodes/ghost/details?path=/", &e.cookie)
        .await;
    assert_eq!(error_code(resp).await, (404, "node_not_found".to_string()));
    e.hub.shutdown().await;
}

#[tokio::test]
async fn details_need_a_session() {
    let e = env_with(FakeOpts::default().with_details()).await;
    let resp = e
        .hub
        .req(Method::GET, "/api/v1/nodes/node-a/details", None)
        .query(&[("path", "/hello.txt")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    e.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offline_node_answers_from_the_index_without_details() {
    let env = IndexEnv::start(IndexSyncMode::Full).await;
    env.agent.push_batch(
        "e1",
        1,
        vec![
            ilisting("/", 1, vec![idir("srv")]),
            ilisting("/srv", 1, vec![ifile("a.txt", 12), idir("sub")]),
            ilisting("/srv/sub", 1, vec![]),
        ],
    );
    env.wait_ack(1).await;
    env.agent.kill();
    let (state, id) = (env.hub.hub.state().clone(), env.node_id.clone());
    eventually(5, "the node to go offline", || !state.agents.is_online(&id)).await;

    let get = |path: &'static str| {
        env.hub
            .req(
                Method::GET,
                "/api/v1/nodes/node-a/details",
                Some(&env.cookie),
            )
            .query(&[("path", path)])
            .send()
    };
    let d: DetailsResponse = get("/srv/a.txt").await.unwrap().json().await.unwrap();
    assert!(d.cached);
    assert_eq!(d.details, None);
    assert_eq!(d.entry.size, 12);
    assert_eq!(d.entry.path, "/srv/a.txt");
    let d: DetailsResponse = get("/srv/sub").await.unwrap().json().await.unwrap();
    assert!(d.cached && d.details.is_none());
    assert_eq!(d.entry.kind, EntryKind::Dir);
    // Not in the index: the usual offline error.
    let resp = get("/nope").await.unwrap();
    assert_eq!(error_code(resp).await, (503, "node_offline".to_string()));
    env.hub.shutdown().await;
}
