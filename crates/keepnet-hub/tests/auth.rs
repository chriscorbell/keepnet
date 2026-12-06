mod common;

use common::*;
use keepnet_hub::auth::session::SESSION_MS;
use keepnet_hub::{Config, user};
use keepnet_proto::api::{AuditList, SessionInfo};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::json;

#[tokio::test]
async fn setup_works_once() {
    let hub = Hub::start().await;

    let info: SessionInfo = hub
        .http
        .get(hub.url(routes::SESSION))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(info.setup_required);
    assert!(info.user.is_none());
    assert!(!info.dev_mode);

    // Protected routes say "setup required" before there is an owner.
    let resp = hub.http.get(hub.url(routes::NODES)).send().await.unwrap();
    assert_eq!(error_code(resp).await, (428, "setup_required".to_string()));
    // Login before setup too.
    let resp = hub.login("owner", PASSWORD).await;
    assert_eq!(error_code(resp).await, (428, "setup_required".to_string()));

    // Validation.
    let resp = hub
        .post_json(
            routes::SETUP,
            None,
            json!({"username": "", "password": PASSWORD}),
        )
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));
    let resp = hub
        .post_json(
            routes::SETUP,
            None,
            json!({"username": "owner", "password": "short"}),
        )
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));
    let resp = hub.post_json(routes::SETUP, None, json!({"nope": 1})).await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));

    let cookie = hub.setup_owner().await;
    let resp = hub
        .post_json(
            routes::SETUP,
            None,
            json!({"username": "x", "password": PASSWORD}),
        )
        .await;
    assert_eq!(error_code(resp).await, (409, "already_set_up".to_string()));

    let info: SessionInfo = hub
        .get(routes::SESSION, &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(!info.setup_required);
    assert_eq!(info.user.unwrap().username, "owner");
    // Signed out, the session endpoint still answers.
    let info: SessionInfo = hub
        .http
        .get(hub.url(routes::SESSION))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!info.setup_required && info.user.is_none());

    hub.shutdown().await;
}

#[tokio::test]
async fn csrf_header_is_required_on_every_mutation_including_login() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    for (method, path) in [
        (Method::POST, routes::SETUP),
        (Method::POST, routes::LOGIN),
        (Method::POST, routes::LOGOUT),
        (Method::POST, routes::LOGOUT_ALL),
        (Method::POST, routes::ADMIN_JOIN_TOKENS),
        (Method::PATCH, "/api/v1/admin/nodes/x"),
        (Method::DELETE, "/api/v1/admin/nodes/x"),
        (Method::PUT, routes::NODES),
    ] {
        let resp = hub
            .http
            .request(method.clone(), hub.url(path))
            .header("cookie", &cookie)
            .json(&json!({"username": "owner", "password": PASSWORD}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            error_code(resp).await,
            (403, "csrf_required".to_string()),
            "{method} {path}"
        );
    }
    // A wrong value is no better than a missing header.
    let resp = hub
        .http
        .post(hub.url(routes::LOGIN))
        .header(routes::CSRF_HEADER, "0")
        .json(&json!({"username": "owner", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    // Reads don't need it.
    let resp = hub
        .http
        .get(hub.url(routes::NODES))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    hub.shutdown().await;
}

#[tokio::test]
async fn session_cookie_attributes() {
    // Loopback http: no Secure.
    let hub = Hub::start().await;
    let resp = hub
        .post_json(
            routes::SETUP,
            None,
            json!({"username": "owner", "password": PASSWORD}),
        )
        .await;
    let c = set_cookie_header(&resp);
    assert!(c.starts_with("keepnet_session="), "{c}");
    for attr in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=2592000"] {
        assert!(c.contains(attr), "{attr} in {c}");
    }
    assert!(!c.contains("Secure"), "{c}");
    // Login sets the same attributes.
    let resp = hub.login("owner", PASSWORD).await;
    assert_eq!(resp.status(), 200);
    let c = set_cookie_header(&resp);
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && !c.contains("Secure"));
    hub.shutdown().await;

    // An https public URL keeps Secure.
    let hub = Hub::start_with(|c| c.public_url = "https://hub.example.lan".into()).await;
    let resp = hub
        .post_json(
            routes::SETUP,
            None,
            json!({"username": "owner", "password": PASSWORD}),
        )
        .await;
    let c = set_cookie_header(&resp);
    assert!(c.contains("; Secure"), "{c}");
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict"));
    hub.shutdown().await;

    // insecure_cookies drops it again.
    let hub = Hub::start_with(|c| {
        c.public_url = "https://hub.example.lan".into();
        c.insecure_cookies = true;
    })
    .await;
    let resp = hub
        .post_json(
            routes::SETUP,
            None,
            json!({"username": "owner", "password": PASSWORD}),
        )
        .await;
    assert!(!set_cookie_header(&resp).contains("Secure"));
    hub.shutdown().await;
}

#[tokio::test]
async fn login_success_failure_and_audit() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    let resp = hub.login("owner", "wrong password").await;
    assert_eq!(error_code(resp).await, (401, "unauthorized".to_string()));
    let resp = hub.login("nobody", PASSWORD).await;
    assert_eq!(error_code(resp).await, (401, "unauthorized".to_string()));

    // Usernames are case-insensitive; the canonical name comes back.
    let resp = hub.login("OWNER", PASSWORD).await;
    assert_eq!(resp.status(), 200);
    let new_cookie = session_cookie(&resp).unwrap();
    assert_ne!(new_cookie, cookie, "each login gets its own session");
    let info: SessionInfo = resp.json().await.unwrap();
    assert_eq!(info.user.unwrap().username, "owner");

    let audit: AuditList = hub
        .get(routes::ADMIN_AUDIT, &new_cookie)
        .await
        .json()
        .await
        .unwrap();
    let actions: Vec<_> = audit.entries.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"auth.setup"));
    assert_eq!(
        actions
            .iter()
            .filter(|a| **a == "auth.login_failed")
            .count(),
        2
    );
    assert!(actions.contains(&"auth.login"));
    // Passwords never reach the log.
    assert!(
        !serde_json::to_string(&audit.entries)
            .unwrap()
            .contains(PASSWORD)
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn failed_logins_are_throttled() {
    let hub = Hub::start().await;
    hub.setup_owner().await;

    // Three failures are free (each still waits ~250 ms).
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let resp = hub.login("owner", "bad password").await;
        assert_eq!(resp.status(), 401);
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(240),
            "failure delay"
        );
    }
    // The fourth attempt is refused outright, even with the right password.
    let resp = hub.login("owner", PASSWORD).await;
    assert_eq!(resp.status(), 429);
    assert!(resp.headers().contains_key("retry-after"));
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "rate_limited");
    let wait = body["error"]["retry_after_ms"]
        .as_u64()
        .expect("retry_after_ms");
    assert!(
        (1..=1000).contains(&wait),
        "first wait is up to 1 s, got {wait}"
    );

    // After the wait the right password works and clears the counters.
    tokio::time::sleep(std::time::Duration::from_millis(wait + 100)).await;
    let resp = hub.login("owner", PASSWORD).await;
    assert_eq!(resp.status(), 200);
    let resp = hub.login("owner", "bad password").await;
    assert_eq!(resp.status(), 401, "counters were reset by the success");

    hub.shutdown().await;
}

#[tokio::test]
async fn protected_routes_need_a_session() {
    let hub = Hub::start().await;
    hub.setup_owner().await;
    for path in [
        routes::NODES.to_string(),
        routes::ADMIN_AUDIT.to_string(),
        "/api/v1/nodes/node-a/list?path=/".to_string(),
        "/api/v1/nodes/node-a/stat?path=/".to_string(),
        "/api/v1/nodes/node-a/raw/x".to_string(),
        "/api/v1/nodes/node-a/zip?path=/x".to_string(),
    ] {
        let resp = hub.http.get(hub.url(&path)).send().await.unwrap();
        assert_eq!(
            error_code(resp).await,
            (401, "unauthorized".to_string()),
            "{path}"
        );
    }
    // A made-up cookie is no session.
    let resp = hub.get(routes::NODES, "keepnet_session=forged").await;
    assert_eq!(resp.status(), 401);
    let resp = hub
        .req(Method::POST, routes::ADMIN_JOIN_TOKENS, None)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    // Unknown API paths answer JSON 404 rather than the web app.
    let resp = hub.http.get(hub.url("/api/v1/nope")).send().await.unwrap();
    assert_eq!(
        error_code(resp).await,
        (404, "not_found".to_string()),
        "unknown API paths are JSON 404s"
    );
    hub.shutdown().await;
}

#[tokio::test]
async fn logout_and_logout_all() {
    let hub = Hub::start().await;
    let first = hub.setup_owner().await;
    let second = session_cookie(&hub.login("owner", PASSWORD).await).unwrap();
    let third = session_cookie(&hub.login("owner", PASSWORD).await).unwrap();

    let resp = hub
        .req(Method::POST, routes::LOGOUT, Some(&second))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let cleared = set_cookie_header(&resp);
    assert!(
        cleared.contains("Max-Age=0") && cleared.contains("HttpOnly"),
        "{cleared}"
    );
    assert_eq!(hub.get(routes::NODES, &second).await.status(), 401);
    assert_eq!(hub.get(routes::NODES, &first).await.status(), 200);

    let resp = hub
        .req(Method::POST, routes::LOGOUT_ALL, Some(&third))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    for c in [&first, &third] {
        assert_eq!(hub.get(routes::NODES, c).await.status(), 401);
    }
    // Signing out twice is just unauthorized.
    let resp = hub
        .req(Method::POST, routes::LOGOUT, Some(&first))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    hub.shutdown().await;
}

#[tokio::test]
async fn sessions_renew_when_used_after_an_hour() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    // A fresh session is not re-sent.
    let resp = hub.get(routes::NODES, &cookie).await;
    assert!(resp.headers().get("set-cookie").is_none());

    // Age the session: it expires in 10 days, so its last extension was 20 days ago.
    let soon = keepnet_hub::util::now_ms() + 10 * 24 * 3600 * 1000;
    hub.hub
        .state()
        .db
        .call(move |c| c.execute("UPDATE sessions SET expires_at = ?1", [soon]))
        .await
        .unwrap();
    let resp = hub.get(routes::NODES, &cookie).await;
    assert_eq!(resp.status(), 200);
    let c = set_cookie_header(&resp);
    assert!(
        c.starts_with(&cookie) && c.contains("Max-Age=2592000"),
        "cookie is re-sent: {c}"
    );
    let expires: i64 = hub
        .hub
        .state()
        .db
        .call(|c| c.query_row("SELECT expires_at FROM sessions", [], |r| r.get(0)))
        .await
        .unwrap();
    let now = keepnet_hub::util::now_ms();
    assert!(expires > now + SESSION_MS - 60_000 && expires <= now + SESSION_MS);

    // Expired sessions are rejected.
    hub.hub
        .state()
        .db
        .call(|c| c.execute("UPDATE sessions SET expires_at = 1", []))
        .await
        .unwrap();
    assert_eq!(hub.get(routes::NODES, &cookie).await.status(), 401);
    hub.shutdown().await;
}

#[tokio::test]
async fn set_password_command_logic_signs_everyone_out() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    assert_eq!(hub.get(routes::NODES, &cookie).await.status(), 200);

    let mut config = Config::for_tests(hub.data.path());
    config.listen = hub.hub.addr;
    let out = user::set_owner_password(&config, None, "a brand new password")
        .await
        .unwrap();
    assert!(!out.created);
    assert_eq!(out.sessions_ended, 1);

    assert_eq!(
        hub.get(routes::NODES, &cookie).await.status(),
        401,
        "old session is gone"
    );
    assert_eq!(
        hub.login("owner", PASSWORD).await.status(),
        401,
        "old password no longer works"
    );
    let resp = hub.login("owner", "a brand new password").await;
    assert_eq!(resp.status(), 200);
    let new_cookie = session_cookie(&resp).unwrap();
    let audit: AuditList = hub
        .get(routes::ADMIN_AUDIT, &new_cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.actor == "cli" && e.action == "auth.password_set")
    );
    hub.shutdown().await;
}
