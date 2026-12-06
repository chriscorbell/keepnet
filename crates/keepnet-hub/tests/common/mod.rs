//! Shared test helpers: an in-process hub, a small HTTP client and a fake
//! agent that speaks the real wire protocol over a WebSocket.
#![allow(dead_code)]

pub mod fake_agent;

use keepnet_hub::{Config, RunningHub, start};
use keepnet_proto::api::{CreateJoinTokenRequest, JoinRequest, JoinResponse, JoinTokenResponse};
use keepnet_proto::routes;
use reqwest::{Method, Response};
use serde_json::{Value, json};
use std::time::Duration;

pub const PASSWORD: &str = "correct horse battery";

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
        let hub = start(config).await.expect("hub starts");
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
        self.hub.shutdown().await;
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
