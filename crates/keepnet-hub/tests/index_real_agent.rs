//! End to end with the real agent: it indexes a small tree (its `[index]
//! roots` is a temp folder, never this machine's disk), the hub stores the
//! index, and after the agent stops the hub serves cached listings. A
//! restarted agent catches up on what changed while it was away.

mod common;

use common::{Hub, join_within, within};
use keepnet_agent::JoinOptions;
use keepnet_hub::index::store::join_path;
use keepnet_proto::agent::index::IndexPhase;
use keepnet_proto::api::{
    CreateJoinTokenRequest, IndexStatusList, JoinTokenResponse, ListResponse, NodeList,
};
use keepnet_proto::routes;
use reqwest::Method;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct Agent {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Agent {
    async fn stop(self) {
        self.shutdown.cancel();
        join_within(30, "the agent to stop", self.task).await;
    }
}

fn run_agent(config: &Path) -> Agent {
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let (shutdown, config) = (shutdown.clone(), config.to_path_buf());
        async move { keepnet_agent::run(&config, shutdown).await }
    });
    Agent { shutdown, task }
}

/// Enrolls a node, points its index at `root` and runs it.
async fn enroll_and_run(
    hub: &Hub,
    cookie: &str,
    name: &str,
    work: &Path,
    root: &Path,
) -> (Agent, PathBuf) {
    let token: JoinTokenResponse = hub
        .create_token(
            cookie,
            &CreateJoinTokenRequest {
                node_name: Some(name.into()),
                reenroll_node_id: None,
            },
        )
        .await
        .json()
        .await
        .unwrap();
    let config = work.join(format!("{name}.toml"));
    within(
        30,
        "the agent to join",
        keepnet_agent::join(
            &hub.base,
            &token.token,
            &config,
            JoinOptions {
                allow_insecure_http: true,
                ca_cert: None,
            },
        ),
    )
    .await
    .expect("agent joins");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[index]\nroots = [{:?}]\n",
        root.to_str().unwrap()
    ));
    std::fs::write(&config, text).unwrap();
    (run_agent(&config), config)
}

async fn node_id(hub: &Hub, cookie: &str, name: &str) -> String {
    let list: NodeList = hub.get(routes::NODES, cookie).await.json().await.unwrap();
    list.nodes.into_iter().find(|n| n.name == name).unwrap().id
}

async fn wait_online(hub: &Hub, cookie: &str, name: &str, online: bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let list: NodeList = hub.get(routes::NODES, cookie).await.json().await.unwrap();
        if list
            .nodes
            .iter()
            .any(|n| n.name == name && n.online == online)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{name} never became online={online}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn row_exists(hub: &Hub, node_id: &str, path: &str) -> bool {
    let (parent, name) = keepnet_hub::index::store::split_path(path);
    let id = node_id.to_string();
    let read = hub.hub.state().index.read(move |c| {
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries e JOIN index_nodes x ON x.nkey = e.nkey \
             WHERE x.node_id = ?1 AND e.parent = ?2 AND e.name = ?3)",
            [id, parent, name],
            |r| r.get(0),
        )
    });
    within(30, "the index store to read", read).await.unwrap()
}

/// Waits (up to `secs`) until the node's index does (or doesn't) contain `path`.
async fn wait_for_row_state(hub: &Hub, node_id: &str, path: &str, present: bool, secs: u64) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while row_exists(hub, node_id, path).await != present {
        assert!(
            Instant::now() < deadline,
            "{path} never {} the index",
            if present { "appeared in" } else { "left" }
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_row(hub: &Hub, node_id: &str, path: &str, secs: u64) {
    wait_for_row_state(hub, node_id, path, true, secs).await;
}

async fn cached_names(hub: &Hub, cookie: &str, node: &str, path: &str) -> Vec<String> {
    let resp = hub
        .req(
            Method::GET,
            &format!("/api/v1/nodes/{node}/list"),
            Some(cookie),
        )
        .query(&[("path", path)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{path}");
    let list: ListResponse = resp.json().await.unwrap();
    assert!(list.cached, "{path}");
    let mut names: Vec<String> = list.entries.into_iter().map(|e| e.name).collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_agent_index_offline_browse_and_catch_up() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();

    let files = work.path().join("files");
    std::fs::create_dir_all(files.join("docs/sub")).unwrap();
    std::fs::create_dir_all(files.join("pics")).unwrap();
    std::fs::write(files.join("top.txt"), b"top").unwrap();
    std::fs::write(files.join("docs/readme.md"), b"# hi").unwrap();
    std::fs::write(files.join("docs/sub/deep.txt"), b"deep").unwrap();
    std::fs::write(files.join("pics/cat.jpg"), b"jpg").unwrap();
    // Matches the default ignore list: never indexed.
    std::fs::create_dir_all(files.join("node_modules/pkg")).unwrap();
    std::fs::write(files.join("node_modules/pkg/x.js"), b"x").unwrap();
    let files_wire = files.to_str().unwrap().to_string();

    let (agent, config) = enroll_and_run(&hub, &cookie, "node-a", work.path(), &files).await;
    wait_online(&hub, &cookie, "node-a", true).await;
    let id = node_id(&hub, &cookie, "node-a").await;

    wait_for_row(&hub, &id, &join_path(&files_wire, "docs/sub/deep.txt"), 20).await;
    wait_for_row(&hub, &id, &join_path(&files_wire, "pics/cat.jpg"), 20).await;

    // The agent reports its status; the walk ends in the watching phase.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status: IndexStatusList = hub
            .get(routes::INDEX_STATUS, &cookie)
            .await
            .json()
            .await
            .unwrap();
        let n = &status.nodes[0];
        if n.agent
            .as_ref()
            .is_some_and(|a| a.phase == IndexPhase::Watching)
        {
            assert!(n.supported && n.online);
            assert!(n.entries >= 8, "entries: {}", n.entries);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the indexer never reached watching"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // A change made while the agent watches reaches the hub.
    std::fs::write(files.join("docs/live.txt"), b"live").unwrap();
    wait_for_row(&hub, &id, &join_path(&files_wire, "docs/live.txt"), 20).await;

    // Stop the agent: the hub serves the cached tree, from `/` down.
    agent.stop().await;
    wait_online(&hub, &cookie, "node-a", false).await;
    assert_eq!(
        cached_names(&hub, &cookie, "node-a", &format!("{files_wire}/docs")).await,
        ["live.txt", "readme.md", "sub"]
    );
    assert_eq!(
        cached_names(&hub, &cookie, "node-a", &files_wire).await,
        ["docs", "pics", "top.txt"],
        "ignored folders are not in the index"
    );
    let first_segment = files_wire.split('/').nth(1).unwrap().to_string();
    assert!(
        cached_names(&hub, &cookie, "node-a", "/")
            .await
            .contains(&first_segment),
        "offline browsing reaches the root from `/`"
    );

    // Changes made while the agent is away are found when it returns.
    std::fs::write(files.join("pics/new.jpg"), b"new").unwrap();
    std::fs::remove_file(files.join("top.txt")).unwrap();
    let agent = run_agent(&config);
    wait_online(&hub, &cookie, "node-a", true).await;
    wait_for_row(&hub, &id, &join_path(&files_wire, "pics/new.jpg"), 30).await;
    wait_for_row_state(&hub, &id, &join_path(&files_wire, "top.txt"), false, 30).await;
    agent.stop().await;
    hub.shutdown().await;
}
