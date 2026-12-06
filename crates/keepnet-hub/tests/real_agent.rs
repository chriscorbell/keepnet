//! End to end with the real agent: enroll it through the admin API and
//! `keepnet_agent::join`, run it in-process, then browse, download with Range
//! requests and stream a zip through the hub. Revoking disconnects it.

mod common;

use common::{Hub, error_code, join_within, within};
use keepnet_agent::JoinOptions;
use keepnet_proto::api::{CreateJoinTokenRequest, JoinTokenResponse, ListResponse, NodeList};
use keepnet_proto::routes;
use reqwest::Method;
use std::io::Read;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct Agent {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

async fn enroll_and_run(hub: &Hub, cookie: &str, name: &str, dir: &std::path::Path) -> Agent {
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
    let config = dir.join(format!("{name}.toml"));
    let joined = within(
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
    assert_eq!(joined.node_name, name);
    // Never let a test agent index this machine's disk: its index roots are
    // the test's own temp folder.
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[index]\nroots = [{:?}]\n",
        dir.to_str().unwrap()
    ));
    std::fs::write(&config, text).unwrap();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { keepnet_agent::run(&config, shutdown).await }
    });
    Agent { shutdown, task }
}

async fn nodes(hub: &Hub, cookie: &str) -> NodeList {
    hub.get(routes::NODES, cookie).await.json().await.unwrap()
}

async fn wait_online(hub: &Hub, cookie: &str, name: &str, online: bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let list = nodes(hub, cookie).await;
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

fn raw_path(node: &str, wire: &str) -> String {
    let encoded: Vec<String> = keepnet_proto::path::segments(wire)
        .map(|s| {
            percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
        })
        .collect();
    format!("/api/v1/nodes/{node}/raw/{}", encoded.join("/"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_agent_browse_range_zip_and_revoke() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();

    // Files the agent will serve.
    let files = work.path().join("files");
    std::fs::create_dir_all(files.join("album/empty")).unwrap();
    let mut data = vec![0u8; 3 * 1024 * 1024 + 123];
    for (i, b) in data.iter_mut().enumerate() {
        *b = (i * 31 % 251) as u8;
    }
    std::fs::write(files.join("album/clip.bin"), &data).unwrap();
    std::fs::write(files.join("album/note é.txt"), b"hello").unwrap();
    let files_wire = files.to_str().unwrap().to_string();

    let agent = enroll_and_run(&hub, &cookie, "node-a", work.path()).await;
    wait_online(&hub, &cookie, "node-a", true).await;

    // Volumes arrive shortly after connect.
    let deadline = Instant::now() + Duration::from_secs(10);
    while nodes(&hub, &cookie).await.nodes[0].volumes.is_empty() {
        assert!(Instant::now() < deadline, "no volumes reported");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Browse.
    let list: ListResponse = hub
        .req(Method::GET, "/api/v1/nodes/node-a/list", Some(&cookie))
        .query(&[("path", format!("{files_wire}/album"))])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut names: Vec<_> = list.entries.iter().map(|e| e.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["clip.bin", "empty", "note é.txt"]);

    // Range relay at several offsets.
    let url = raw_path("node-a", &format!("{files_wire}/album/clip.bin"));
    let size = data.len();
    let full = hub.get(&url, &cookie).await;
    assert_eq!(full.status(), 200);
    assert_eq!(full.bytes().await.unwrap().as_ref(), &data[..]);
    for (range, start, end) in [
        ("bytes=0-0".to_string(), 0, 0),
        (
            format!("bytes={}-{}", 1_000_000, 1_999_999),
            1_000_000,
            1_999_999,
        ),
        ("bytes=-4096".to_string(), size - 4096, size - 1),
        (format!("bytes={}-", size - 10), size - 10, size - 1),
        ("bytes=2097152-".to_string(), 2_097_152, size - 1),
    ] {
        let resp = hub
            .req(Method::GET, &url, Some(&cookie))
            .header("range", &range)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 206, "{range}");
        assert_eq!(
            resp.headers()["content-range"],
            format!("bytes {start}-{end}/{size}").as_str(),
            "{range}"
        );
        assert_eq!(
            resp.bytes().await.unwrap().as_ref(),
            &data[start..=end],
            "{range}"
        );
    }
    let bad = hub
        .req(Method::GET, &url, Some(&cookie))
        .header("range", format!("bytes={}-", size + 1))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 416);

    // Zip of the folder, streamed.
    let zip = hub
        .req(Method::GET, "/api/v1/nodes/node-a/zip", Some(&cookie))
        .query(&[("path", format!("{files_wire}/album"))])
        .send()
        .await
        .unwrap();
    assert_eq!(zip.status(), 200);
    assert_eq!(zip.headers()["content-type"], "application/zip");
    let bytes = zip.bytes().await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut entries: Vec<String> = archive
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        ["album/clip.bin", "album/empty/", "album/note é.txt"]
    );
    let mut clip = Vec::new();
    archive
        .by_name("album/clip.bin")
        .unwrap()
        .read_to_end(&mut clip)
        .unwrap();
    assert_eq!(clip, data);

    // Revoke: the agent is disconnected and browsing reports it offline.
    let id = nodes(&hub, &cookie).await.nodes[0].id.clone();
    let resp = hub
        .req(
            Method::POST,
            &routes::fill(routes::ADMIN_NODE_REVOKE, &[("id", &id)]),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    wait_online(&hub, &cookie, "node-a", false).await;
    // A folder the index doesn't have can't be listed offline.
    let resp = hub
        .req(Method::GET, "/api/v1/nodes/node-a/list", Some(&cookie))
        .query(&[("path", "/not-in-the-index")])
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    // The index may already hold the test folder (its walk runs in the
    // background), in which case the listing is served from it, flagged.
    let resp = hub
        .req(Method::GET, "/api/v1/nodes/node-a/list", Some(&cookie))
        .query(&[("path", format!("{files_wire}/album"))])
        .send()
        .await
        .unwrap();
    if resp.status() == 200 {
        let cached: ListResponse = resp.json().await.unwrap();
        assert!(cached.cached);
    } else {
        assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    }

    agent.shutdown.cancel();
    join_within(30, "the agent to stop", agent.task).await;
    hub.shutdown().await;
}
