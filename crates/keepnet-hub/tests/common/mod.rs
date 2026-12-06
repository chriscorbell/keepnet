//! Shared test helpers: an in-process hub, a small HTTP client and a fake
//! agent that speaks the real wire protocol over a WebSocket.
#![allow(dead_code)]

pub mod agent;
pub mod fake_agent;
pub mod transfers;

use keepnet_hub::{Config, RunningHub, start};
use keepnet_proto::api::{CreateJoinTokenRequest, JoinRequest, JoinResponse, JoinTokenResponse};
use keepnet_proto::routes;
use reqwest::{Method, Response};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::task::JoinHandle;

pub const PASSWORD: &str = "correct horse battery";

/// The whole-request bound of the test HTTP client: above the hub's own
/// longest preview timeout (an Office conversion, 120 s), so a request the
/// hub would answer is never cut short, yet a stuck one fails in minutes.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(180);

/// Awaits `fut`, panicking if it takes longer than `secs`: a stuck wait
/// fails the test with a message instead of hanging the run.
pub async fn within<T>(secs: u64, what: &str, fut: impl Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(v) => v,
        Err(_) => panic!("timed out after {secs}s waiting for {what}"),
    }
}

/// Waits for a task (an in-process agent told to shut down) to end; aborts it
/// and panics if it takes longer than `secs`. Its result is not checked.
pub async fn join_within<T>(secs: u64, what: &str, mut task: JoinHandle<T>) {
    if tokio::time::timeout(Duration::from_secs(secs), &mut task)
        .await
        .is_err()
    {
        task.abort();
        panic!("timed out after {secs}s waiting for {what}");
    }
}

pub struct Hub {
    pub hub: RunningHub,
    pub base: String,
    pub http: reqwest::Client,
    pub data: tempfile::TempDir,
}

pub fn client() -> reqwest::Client {
    // reqwest is built without a bundled TLS provider; the tests only speak
    // plain http but the client still wants one installed.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_TIMEOUT)
        .build()
        .expect("http client")
}

impl Hub {
    pub async fn start() -> Hub {
        Hub::start_with(|_| {}).await
    }

    pub async fn start_with(f: impl FnOnce(&mut Config)) -> Hub {
        let data = tempfile::tempdir().unwrap();
        let mut config = Config::for_tests(data.path());
        f(&mut config);
        let hub = within(30, "the hub to start", start(config))
            .await
            .expect("hub starts");
        let base = format!("http://{}", hub.addr);
        Hub {
            hub,
            base,
            http: client(),
            data,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    pub fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{}", self.hub.addr, path)
    }

    /// A request with the CSRF header and an optional session cookie.
    pub fn req(&self, method: Method, path: &str, cookie: Option<&str>) -> reqwest::RequestBuilder {
        let mut b = self
            .http
            .request(method, self.url(path))
            .header(routes::CSRF_HEADER, routes::CSRF_HEADER_VALUE);
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        b
    }

    pub async fn get(&self, path: &str, cookie: &str) -> Response {
        self.req(Method::GET, path, Some(cookie))
            .send()
            .await
            .unwrap()
    }

    pub async fn post_json(&self, path: &str, cookie: Option<&str>, body: Value) -> Response {
        self.req(Method::POST, path, cookie)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// Creates the owner and returns the session cookie (`name=value`).
    pub async fn setup_owner(&self) -> String {
        let resp = self
            .post_json(
                routes::SETUP,
                None,
                json!({"username": "owner", "password": PASSWORD}),
            )
            .await;
        assert_eq!(resp.status(), 200, "setup");
        session_cookie(&resp).expect("setup sets a cookie")
    }

    pub async fn login(&self, username: &str, password: &str) -> Response {
        self.post_json(
            routes::LOGIN,
            None,
            json!({"username": username, "password": password}),
        )
        .await
    }

    /// Creates a join token, returning the response.
    pub async fn create_token(&self, cookie: &str, req: &CreateJoinTokenRequest) -> Response {
        self.req(Method::POST, routes::ADMIN_JOIN_TOKENS, Some(cookie))
            .json(req)
            .send()
            .await
            .unwrap()
    }

    /// Enrolls a node the way `keepnet-agent join` does.
    pub async fn enroll(&self, cookie: &str, name: Option<&str>) -> JoinResponse {
        let t: JoinTokenResponse = self
            .create_token(
                cookie,
                &CreateJoinTokenRequest {
                    node_name: name.map(str::to_string),
                    reenroll_node_id: None,
                },
            )
            .await
            .json()
            .await
            .unwrap();
        self.join(&t.token, "test-host").await.json().await.unwrap()
    }

    pub async fn join(&self, token: &str, hostname: &str) -> Response {
        self.http
            .post(self.url(routes::AGENT_JOIN))
            .json(&JoinRequest {
                token: token.to_string(),
                hostname: hostname.to_string(),
                os: "linux".into(),
                arch: "x86_64".into(),
                agent_version: "0.0.0-test".into(),
                protocol_version: keepnet_proto::PROTOCOL_VERSION,
            })
            .send()
            .await
            .unwrap()
    }

    pub async fn shutdown(self) {
        within(30, "the hub to shut down", self.hub.shutdown()).await;
    }
}

/// `keepnet_session=<token>` from a `Set-Cookie` header, if present.
pub fn session_cookie(resp: &Response) -> Option<String> {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{}=", routes::SESSION_COOKIE)))
        .and_then(|v| v.split(';').next())
        .map(str::to_string)
        .filter(|c| !c.ends_with('='))
}

pub fn set_cookie_header(resp: &Response) -> String {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{}=", routes::SESSION_COOKIE)))
        .unwrap_or("")
        .to_string()
}

pub async fn error_code(resp: Response) -> (u16, String) {
    let status = resp.status().as_u16();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    (
        status,
        v["error"]["code"].as_str().unwrap_or("").to_string(),
    )
}

/// Polls until `f` is true (or panics after `secs`).
pub async fn eventually(secs: u64, what: &str, mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// --- Index test environment ----------------------------------------------------

use fake_agent::{FakeAgent, FakeOpts, IndexScript};
use keepnet_hub::index::IndexStore;
use keepnet_proto::agent::index::IndexSyncMode;

/// A hub with one node (`node-a`) and a fake agent that advertises `index`.
pub struct IndexEnv {
    pub hub: Hub,
    pub cookie: String,
    pub agent: FakeAgent,
    pub node_id: String,
    pub credential: String,
    pub root: tempfile::TempDir,
}

impl IndexEnv {
    /// `mode` is how the fake agent answers `Start`.
    pub async fn start(mode: IndexSyncMode) -> IndexEnv {
        let hub = Hub::start().await;
        let cookie = hub.setup_owner().await;
        let joined = hub.enroll(&cookie, Some("node-a")).await;
        let root = tempfile::tempdir().unwrap();
        let mut opts = FakeOpts::default().with_index();
        opts.index.mode = mode;
        let agent = FakeAgent::connect(&hub, &joined.credential, root.path(), opts).await;
        let env = IndexEnv {
            hub,
            cookie,
            agent,
            node_id: joined.node_id,
            credential: joined.credential,
            root,
        };
        env.wait_started(1).await;
        env
    }

    pub fn store(&self) -> &IndexStore {
        &self.hub.hub.state().index
    }

    /// Waits until the hub has sent `n` `Start` requests to the current agent.
    pub async fn wait_started(&self, n: usize) {
        let agent = &self.agent;
        eventually(5, "the hub to start the indexer", || {
            agent.starts().len() >= n
        })
        .await;
    }

    /// Waits until the hub has acknowledged batch `seq`.
    pub async fn wait_ack(&self, seq: u64) {
        let agent = &self.agent;
        eventually(5, "the hub to ack a batch", || agent.acks().contains(&seq)).await;
    }

    /// Drops the agent and connects a fresh one with the same credential.
    /// `mode` is how it answers `Start`.
    pub async fn reconnect(&mut self, mode: IndexSyncMode) {
        self.reconnect_scripted(IndexScript {
            mode,
            ..IndexScript::default()
        })
        .await;
    }

    /// Like [`IndexEnv::reconnect`], with the new agent's answers scripted
    /// from its first request on.
    pub async fn reconnect_scripted(&mut self, script: IndexScript) {
        self.agent.kill();
        let id = self.node_id.clone();
        eventually(5, "the node to go offline", || {
            !self.hub.hub.state().agents.is_online(&id)
        })
        .await;
        let mut opts = FakeOpts::default().with_index();
        opts.index = script;
        self.agent = FakeAgent::connect(&self.hub, &self.credential, self.root.path(), opts).await;
        self.wait_started(1).await;
    }

    /// Every stored path of the node (without the hidden root row), sorted.
    pub async fn paths(&self) -> Vec<String> {
        let id = self.node_id.clone();
        let read = self.store().read(move |c| {
            let mut stmt = c.prepare(
                "SELECT e.parent, e.name FROM entries e JOIN index_nodes n ON n.nkey = e.nkey \
                     WHERE n.node_id = ?1 AND e.parent != ''",
            )?;
            let rows: Vec<(String, String)> = stmt
                .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            let mut out: Vec<String> = rows
                .iter()
                .map(|(p, n)| keepnet_hub::index::store::join_path(p, n))
                .collect();
            out.sort();
            Ok(out)
        });
        within(30, "the index store to read", read).await.unwrap()
    }

    pub async fn list(&self, node: &str, path: &str) -> reqwest::Response {
        self.hub
            .req(
                Method::GET,
                &format!("/api/v1/nodes/{node}/list"),
                Some(&self.cookie),
            )
            .query(&[("path", path)])
            .send()
            .await
            .unwrap()
    }

    pub async fn put_json(&self, path: &str, body: Value) -> Response {
        self.hub
            .req(Method::PUT, path, Some(&self.cookie))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    pub async fn index_status(&self) -> keepnet_proto::api::IndexStatusList {
        self.hub
            .get(routes::INDEX_STATUS, &self.cookie)
            .await
            .json()
            .await
            .unwrap()
    }

    pub async fn audit_actions(&self) -> Vec<(String, String)> {
        let list: keepnet_proto::api::AuditList = self
            .hub
            .get(routes::ADMIN_AUDIT, &self.cookie)
            .await
            .json()
            .await
            .unwrap();
        list.entries
            .into_iter()
            .map(|e| (e.action, e.target))
            .collect()
    }
}
