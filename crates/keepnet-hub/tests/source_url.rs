//! `GET /api/v1/session` carries the hub's source address (the AGPL source
//! link) when one is configured, signed in or not, and leaves it out when not.

mod common;

use common::*;
use keepnet_proto::api::SessionInfo;
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::Value;

const SOURCE: &str = "https://git.example.org/you/keepnet";

async fn session(hub: &Hub, cookie: Option<&str>) -> Value {
    hub.req(Method::GET, routes::SESSION, cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn session_reports_the_configured_source_url() {
    let hub = Hub::start_with(|c| c.source_url = Some(format!("  {SOURCE} "))).await;

    // Before setup, with no session: still there, like the version.
    let body = session(&hub, None).await;
    assert_eq!(body["source_url"], SOURCE);
    assert_eq!(body["setup_required"], true);

    // Signed in, and after a login.
    let cookie = hub.setup_owner().await;
    let info: SessionInfo = serde_json::from_value(session(&hub, Some(&cookie)).await).unwrap();
    assert_eq!(info.source_url.as_deref(), Some(SOURCE));
    assert!(info.user.is_some());
    let resp = hub.login("owner", PASSWORD).await;
    let info: SessionInfo = resp.json().await.unwrap();
    assert_eq!(info.source_url.as_deref(), Some(SOURCE));
    hub.shutdown().await;
}

#[tokio::test]
async fn session_omits_the_source_url_when_there_is_none() {
    let hub = Hub::start().await;
    let body = session(&hub, None).await;
    // A build with KEEPNET_SOURCE_URL set bakes an address in; this test
    // is about builds without one.
    if option_env!("KEEPNET_SOURCE_URL").is_none_or(|v| v.trim().is_empty()) {
        assert!(body.get("source_url").is_none(), "{body}");
    }
    // A blank configured value is no value.
    let hub2 = Hub::start_with(|c| c.source_url = Some("   ".into())).await;
    assert_eq!(
        session(&hub2, None).await.get("source_url").cloned(),
        hub.hub
            .state()
            .config
            .effective_source_url()
            .map(Value::from)
    );
    hub.shutdown().await;
    hub2.shutdown().await;
}
