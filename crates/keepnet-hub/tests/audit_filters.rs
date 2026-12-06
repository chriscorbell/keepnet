//! `GET /api/v1/audit` with its filters, fed by real file operations.

mod common;
#[path = "fileops_env/mod.rs"]
mod env;

use common::agent::{AgentSetup, RealAgent};
use env::Env;
use keepnet_proto::api::AuditEntry;
use keepnet_proto::routes;
use serde_json::json;

fn actions(rows: &[AuditEntry]) -> Vec<&str> {
    rows.iter().map(|e| e.action.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filters_over_real_operations() {
    let env = Env::start_with(
        AgentSetup {
            extra_toml: "read_only_paths = [\"{files}/ro\"]".into(),
        },
        |_| {},
    )
    .await;
    // A second node whose name starts with the first's: `node-a` must not match `node-ab:`.
    let work_b = tempfile::tempdir().unwrap();
    let files_b = work_b.path().join("files");
    std::fs::create_dir_all(&files_b).unwrap();
    let agent_b = RealAgent::start(
        &env.hub,
        &env.cookie,
        "node-ab",
        &files_b,
        AgentSetup::default(),
    )
    .await;

    env.write("Report.txt", "r");
    env.write("ro/x.txt", "x");
    let (s, _) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("made")}))
        .await;
    assert_eq!(s, 200);
    let (s, _) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("made")}))
        .await;
    assert_eq!(s, 409);
    let (s, _) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("Report.txt"), "new_name": "Final.txt"}),
        )
        .await;
    assert_eq!(s, 200);
    let (s, _) = env
        .post(routes::NODE_DELETE, json!({"paths": [env.p("ro/x.txt")]}))
        .await;
    assert_eq!(s, 200);
    let (s, _) = env
        .post_node(
            routes::NODE_MKDIR,
            "node-ab",
            json!({"path": files_b.join("other").to_str().unwrap()}),
        )
        .await;
    assert_eq!(s, 200);
    let (s, _) = env
        .post(routes::NODE_TRASH, json!({"paths": [env.p("made")]}))
        .await;
    assert_eq!(s, 200);

    // Everything, newest first.
    let all = env.audit(&[]).await;
    assert!(all.windows(2).all(|w| w[0].id > w[1].id));
    assert!(all.iter().all(|e| !e.actor.is_empty()));

    // Exact action and prefix.
    let rows = env.audit(&[("action", "file.mkdir")]).await;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|e| e.action == "file.mkdir"));
    let rows = env.audit(&[("action", "file.")]).await;
    assert!(rows.len() >= 6 && rows.iter().all(|e| e.action.starts_with("file.")));
    assert!(env.audit(&[("action", "file")]).await.is_empty());

    // Node: exact node, not another node that shares its prefix.
    let rows = env.audit(&[("node", "node-ab")]).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].target.starts_with("node-ab:"));
    let rows = env.audit(&[("node", "node-a"), ("action", "file.")]).await;
    assert_eq!(rows.len(), 5, "{:?}", actions(&rows));
    assert!(rows.iter().all(|e| e.target.starts_with("node-a:")));

    // Result.
    let rows = env.audit(&[("result", "error"), ("action", "file.")]).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let mut codes: Vec<&str> = rows.iter().map(|e| e.result.as_str()).collect();
    codes.sort();
    assert_eq!(codes, ["conflict", "read_only_path"]);
    let rows = env.audit(&[("result", "ok"), ("action", "file.")]).await;
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|e| e.result == "ok"));
    let resp = env
        .hub
        .req(reqwest::Method::GET, routes::AUDIT, Some(&env.cookie))
        .query(&[("result", "maybe")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    // Text search in target or detail, any case.
    let rows = env.audit(&[("q", "FINAL.TXT")]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "file.rename");
    let rows = env.audit(&[("q", "report.txt")]).await;
    assert_eq!(rows.len(), 1, "matches the target");
    let rows = env.audit(&[("q", "trash entry")]).await;
    assert_eq!(actions(&rows), ["file.trash"], "matches the detail");
    let rows = env.audit(&[("q", "%")]).await;
    assert!(rows.is_empty(), "wildcards aren't special");

    // Paging with the cursor.
    let page1 = env.audit(&[("limit", "2"), ("action", "file.")]).await;
    assert_eq!(page1.len(), 2);
    let cursor = page1[1].id.to_string();
    let page2 = env
        .audit(&[("limit", "100"), ("action", "file."), ("before", &cursor)])
        .await;
    assert!(page2.iter().all(|e| e.id < page1[1].id));
    assert_eq!(page1.len() + page2.len(), 6);
    assert_eq!(env.audit(&[("limit", "0")]).await.len(), 1);

    // Setup noise (node enrollment) is in the same log.
    assert!(!env.audit(&[("action", "node.")]).await.is_empty());

    agent_b.stop().await;
    env.stop().await;
}
