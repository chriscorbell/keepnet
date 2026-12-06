//! Shared setup for the file management tests: a hub, one real agent whose
//! index root is a temp folder (its trash sits next to it), and small
//! helpers for the JSON API.
#![allow(dead_code)]

use crate::common::Hub;
use crate::common::agent::{AgentSetup, RealAgent};
use crate::common::fake_agent::{FakeAgent, FakeOpts};
use keepnet_proto::agent::CAP_FS_READ;
use keepnet_proto::api::{
    AuditEntry, AuditList, BatchResponse, ConflictMode, ItemResult, ItemStatus, NodeList,
    NodeSummary, SearchResponse, TrashList,
};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Env {
    pub hub: Hub,
    pub cookie: String,
    pub agent: RealAgent,
    /// The temp folder holding `files/` and the agent's trash.
    pub work: tempfile::TempDir,
    pub files: PathBuf,
}

impl Env {
    pub async fn start() -> Env {
        Env::start_with(AgentSetup::default(), |_| {}).await
    }

    /// `setup` can use `{files}` in `extra_toml`: it is replaced by the
    /// files folder.
    pub async fn start_with(
        mut setup: AgentSetup,
        config: impl FnOnce(&mut keepnet_hub::Config),
    ) -> Env {
        let hub = Hub::start_with(config).await;
        let cookie = hub.setup_owner().await;
        let work = tempfile::tempdir().unwrap();
        let files = work.path().join("files");
        std::fs::create_dir_all(&files).unwrap();
        setup.extra_toml = setup.extra_toml.replace("{files}", files.to_str().unwrap());
        let agent = RealAgent::start(&hub, &cookie, "node-a", &files, setup).await;
        Env {
            hub,
            cookie,
            agent,
            work,
            files,
        }
    }

    /// The wire path of `rel` inside the files folder.
    pub fn p(&self, rel: &str) -> String {
        let base = self.files.to_str().unwrap();
        if rel.is_empty() {
            base.to_string()
        } else {
            format!("{base}/{rel}")
        }
    }

    pub fn disk(&self, rel: &str) -> PathBuf {
        self.files.join(rel)
    }

    pub fn write(&self, rel: &str, content: &str) {
        let path = self.disk(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.disk(rel)).unwrap_or_else(|e| panic!("reading {rel}: {e}"))
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.disk(rel).exists()
    }

    pub fn url(&self, template: &str) -> String {
        routes::fill(template, &[("node", "node-a")])
    }

    /// POST JSON with the cookie and CSRF header: (status, body).
    pub async fn post(&self, template: &str, body: Value) -> (u16, Value) {
        self.post_node(template, "node-a", body).await
    }

    pub async fn post_node(&self, template: &str, node: &str, body: Value) -> (u16, Value) {
        let url = routes::fill(template, &[("node", node)]);
        let resp = self.hub.post_json(&url, Some(&self.cookie), body).await;
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    /// POST that must answer 200 with a batch.
    pub async fn batch(&self, template: &str, body: Value) -> BatchResponse {
        let (status, v) = self.post(template, body).await;
        assert_eq!(status, 200, "{template}: {v}");
        serde_json::from_value(v).unwrap()
    }

    pub async fn delete(&self, route: &str) -> u16 {
        self.hub
            .req(Method::DELETE, route, Some(&self.cookie))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    pub async fn get_json(&self, route: &str) -> (u16, Value) {
        let resp = self.hub.get(route, &self.cookie).await;
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    pub async fn nodes(&self) -> Vec<NodeSummary> {
        let list: NodeList = self
            .hub
            .get(routes::NODES, &self.cookie)
            .await
            .json()
            .await
            .unwrap();
        list.nodes
    }

    pub async fn trash(&self) -> TrashList {
        let resp = self.hub.get(routes::TRASH, &self.cookie).await;
        assert_eq!(resp.status(), 200);
        resp.json().await.unwrap()
    }

    /// Trash items of `node-a`.
    pub async fn trash_items(&self) -> Vec<keepnet_proto::api::TrashItem> {
        let list = self.trash().await;
        list.nodes
            .into_iter()
            .find(|n| n.node == "node-a")
            .expect("node-a in the trash list")
            .items
    }

    pub async fn audit(&self, query: &[(&str, &str)]) -> Vec<AuditEntry> {
        let resp = self
            .hub
            .req(Method::GET, routes::AUDIT, Some(&self.cookie))
            .query(query)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let list: AuditList = resp.json().await.unwrap();
        list.entries
    }

    /// Audit rows of an action as `(target, result, detail)`, newest first.
    pub async fn audit_rows(&self, action: &str) -> Vec<(String, String, String)> {
        self.audit(&[("action", action)])
            .await
            .into_iter()
            .map(|e| (e.target, e.result, e.detail))
            .collect()
    }

    /// Names (not paths) of every search hit for `q`.
    pub async fn search(&self, q: &str) -> Vec<String> {
        let resp = self
            .hub
            .req(Method::GET, routes::SEARCH, Some(&self.cookie))
            .query(&[("q", q)])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let r: SearchResponse = resp.json().await.unwrap();
        r.hits.into_iter().map(|h| h.entry.path).collect()
    }

    /// Polls the search until it returns exactly `expected` paths (sorted).
    pub async fn search_eventually(&self, q: &str, expected: &[String]) {
        let mut want = expected.to_vec();
        want.sort();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut got = self.search(q).await;
            got.sort();
            if got == want {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "search {q:?} stayed at {got:?}, wanted {want:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until the agent's first index scan is in the hub's index
    /// (searching for something we put there before starting).
    pub async fn wait_indexed(&self, q: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.search(q).await.is_empty() {
            assert!(Instant::now() < deadline, "{q:?} was never indexed");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Enrolls another node, without connecting an agent.
    pub async fn enroll(&self, name: &str) -> String {
        self.hub.enroll(&self.cookie, Some(name)).await.credential
    }

    /// Enrolls `name` and connects a fake agent that only reads (no `fs.write`).
    pub async fn read_only_agent(&self, name: &str) -> FakeAgent {
        let credential = self.enroll(name).await;
        let opts = FakeOpts {
            capabilities: vec![CAP_FS_READ.to_string()],
            ..FakeOpts::default()
        };
        let agent = FakeAgent::connect(&self.hub, &credential, self.work.path(), opts).await;
        crate::common::agent::wait_online(&self.hub, &self.cookie, name).await;
        agent
    }

    pub async fn stop(self) {
        self.agent.stop().await;
        self.hub.shutdown().await;
    }
}

pub fn statuses(b: &BatchResponse) -> Vec<ItemStatus> {
    b.results.iter().map(|r| r.status).collect()
}

pub fn error_code(r: &ItemResult) -> String {
    let e = r.error.as_ref().expect("an error");
    serde_json::to_value(e.code)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

pub fn mode(m: ConflictMode) -> Value {
    serde_json::to_value(m).unwrap()
}

/// Entries of `dir` on disk, sorted, as a plain list of names.
pub fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

pub fn copy_body(sources: &[String], dest: &str, conflict: Option<ConflictMode>) -> Value {
    let mut v = json!({"sources": sources, "dest_dir": dest});
    if let Some(c) = conflict {
        v["conflict"] = mode(c);
    }
    v
}
