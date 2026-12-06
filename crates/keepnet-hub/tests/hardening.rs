//! Regression tests for review findings: login bursts, logout cookies,
//! handshake/revoke races and revoke responses.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::*;
use futures_util::{SinkExt, StreamExt};
use keepnet_hub::auth::ratelimit::FREE_FAILURES;
use keepnet_proto::agent::{AgentMessage, CLOSE_REVOKED, Hello, HubMessage};
use keepnet_proto::api::NodeSummary;
use keepnet_proto::routes;
use reqwest::Method;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::test]
async fn a_parallel_burst_of_wrong_passwords_is_throttled() {
    let hub = Hub::start().await;
    hub.setup_owner().await;

    let tasks: Vec<_> = (0..40)
        .map(|_| {
            let (client, url) = (hub.http.clone(), hub.url(routes::LOGIN));
            tokio::spawn(async move {
                client
                    .post(url)
                    .header(routes::CSRF_HEADER, routes::CSRF_HEADER_VALUE)
                    .json(&serde_json::json!({"username": "owner", "password": "bad password"}))
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16()
            })
        })
        .collect();
    let mut statuses = Vec::new();
    for t in tasks {
        statuses.push(t.await.unwrap());
    }
    let unauthorized = statuses.iter().filter(|s| **s == 401).count();
    let limited = statuses.iter().filter(|s| **s == 429).count();
    assert_eq!(
        unauthorized, FREE_FAILURES as usize,
        "only the free attempts reach the password check: {statuses:?}"
    );
    assert_eq!(limited, 40 - unauthorized, "{statuses:?}");

    // The right password is still refused until the wait is over.
    assert_eq!(hub.login("owner", PASSWORD).await.status(), 429);
    hub.shutdown().await;
}

#[tokio::test]
async fn logout_sets_exactly_one_session_cookie_even_when_renewal_is_due() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    // Make the session due for renewal (last extended 20 days ago).
    let soon = keepnet_hub::util::now_ms() + 10 * 24 * 3600 * 1000;
    hub.hub
        .state()
        .db
        .call(move |c| c.execute("UPDATE sessions SET expires_at = ?1", [soon]))
        .await
        .unwrap();

    let resp = hub
        .req(Method::POST, routes::LOGOUT, Some(&cookie))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let session_cookies: Vec<String> = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter(|v| v.starts_with(&format!("{}=", routes::SESSION_COOKIE)))
        .map(str::to_string)
        .collect();
    assert_eq!(session_cookies.len(), 1, "{session_cookies:?}");
    assert!(
        session_cookies[0].contains("Max-Age=0"),
        "{session_cookies:?}"
    );
    assert!(session_cookies[0].starts_with(&format!("{}=;", routes::SESSION_COOKIE)));
    hub.shutdown().await;
}

#[tokio::test]
async fn revoked_while_connecting_never_goes_online() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;

    // Authenticate the socket, then revoke before saying hello.
    let mut req = hub
        .ws_url(routes::AGENT_CONNECT)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", joined.credential).parse().unwrap(),
    );
    let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    let resp = hub
        .req(
            Method::POST,
            &format!("/api/v1/admin/nodes/{}/revoke", joined.node_id),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let hello = AgentMessage::Hello(Hello {
        protocol_version: keepnet_proto::PROTOCOL_VERSION,
        agent_version: "0.0.0-fake".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        hostname: "fake-host".into(),
        capabilities: vec![],
        read_only_paths: vec![],
        home_path: None,
        start_path: None,
        places: vec![],
    });
    sink.send(Message::text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();

    let mut goodbye = false;
    let mut close = None;
    let mut welcome = false;
    while let Ok(Some(Ok(msg))) =
        tokio::time::timeout(std::time::Duration::from_secs(5), stream.next()).await
    {
        match msg {
            Message::Text(t) => match serde_json::from_str::<HubMessage>(&t).unwrap() {
                HubMessage::Goodbye(_) => goodbye = true,
                HubMessage::Welcome(_) => welcome = true,
                _ => {}
            },
            Message::Close(f) => {
                close = f.map(|f| u16::from(f.code));
                break;
            }
            _ => {}
        }
    }
    assert!(!welcome, "a revoked node is not welcomed");
    assert!(goodbye, "the agent is told why");
    assert_eq!(close, Some(CLOSE_REVOKED));
    assert!(!hub.hub.state().agents.is_online(&joined.node_id));
    hub.shutdown().await;
}

#[tokio::test]
async fn revoke_answers_with_the_node_already_offline() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    let agent =
        FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default()).await;
    eventually(5, "agent online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;

    let resp = hub
        .req(
            Method::POST,
            &format!("/api/v1/admin/nodes/{}/revoke", joined.node_id),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let summary: NodeSummary = resp.json().await.unwrap();
    assert!(summary.revoked);
    assert!(!summary.online, "no stale online flag");
    assert_eq!(agent.closed(5).await, Some(CLOSE_REVOKED));
    hub.shutdown().await;
}
