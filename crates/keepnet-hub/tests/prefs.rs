//! `GET` and `PATCH /api/v1/prefs`: defaults, merge semantics, validation,
//! limits, authentication and CSRF, and that preferences belong to a user
//! and outlive their sessions.

mod common;

use common::{Hub, PASSWORD, error_code, session_cookie};
use keepnet_proto::api::{
    PREFS_MAX_FOLDER_VIEWS, PREFS_MAX_START_FOLDERS, PrefSort, PrefSortDir, PrefSortKey, PrefTheme,
    PrefView, PrefsResponse,
};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::{Value, json};

async fn get(hub: &Hub, cookie: &str) -> PrefsResponse {
    let resp = hub.get(routes::PREFS, cookie).await;
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

async fn patch_raw(hub: &Hub, cookie: &str, body: Value) -> reqwest::Response {
    hub.req(Method::PATCH, routes::PREFS, Some(cookie))
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn patch(hub: &Hub, cookie: &str, body: Value) -> PrefsResponse {
    let resp = patch_raw(hub, cookie, body).await;
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

async fn invalid(hub: &Hub, cookie: &str, body: Value) {
    let resp = patch_raw(hub, cookie, body.clone()).await;
    assert_eq!(
        error_code(resp).await,
        (400, "invalid_request".to_string()),
        "{body}"
    );
}

#[tokio::test]
async fn defaults_until_something_is_set() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let r = get(&hub, &cookie).await;
    assert_eq!(r.updated_at_ms, 0);
    assert!(!r.prefs.show_hidden);
    assert_eq!(r.prefs.theme, None);
    assert_eq!(r.prefs.sort, None);
    assert_eq!(r.prefs.default_view, None);
    assert!(r.prefs.folder_views.is_empty() && r.prefs.start_folders.is_empty());
    // An empty patch changes nothing but still answers.
    let r = patch(&hub, &cookie, json!({})).await;
    assert!(!r.prefs.show_hidden);
    // A patch that changes nothing writes nothing: still "never set".
    assert_eq!(r.updated_at_ms, 0);
    let r = patch(&hub, &cookie, json!({"show_hidden": false, "theme": null})).await;
    assert_eq!(r.updated_at_ms, 0);
    let set = patch(&hub, &cookie, json!({"show_hidden": true})).await;
    assert!(set.updated_at_ms > 0);
    let again = patch(&hub, &cookie, json!({"show_hidden": true})).await;
    assert_eq!(again.updated_at_ms, set.updated_at_ms);
    hub.shutdown().await;
}

#[tokio::test]
async fn patch_merges_nulls_reset_and_absent_keeps() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    let r = patch(
        &hub,
        &cookie,
        json!({
            "show_hidden": true,
            "theme": "light",
            "sort": {"key": "size", "dir": "desc"},
            "default_view": "grid",
            "folder_views": [{"node_id": "n1", "path": "/pics", "view": "grid"}],
            "start_folders": {"n1": "/home/alice"}
        }),
    )
    .await;
    assert!(r.updated_at_ms > 0);
    assert!(r.prefs.show_hidden);
    assert_eq!(r.prefs.theme, Some(PrefTheme::Light));
    assert_eq!(
        r.prefs.sort,
        Some(PrefSort {
            key: PrefSortKey::Size,
            dir: PrefSortDir::Desc
        })
    );
    assert_eq!(r.prefs.default_view, Some(PrefView::Grid));
    assert_eq!(r.prefs.folder_views.len(), 1);
    assert_eq!(r.prefs.start_folders["n1"], "/home/alice");
    assert_eq!(get(&hub, &cookie).await, r, "GET returns what PATCH did");

    // Absent fields keep their value.
    let r2 = patch(&hub, &cookie, json!({"show_hidden": false})).await;
    assert!(!r2.prefs.show_hidden);
    assert_eq!(r2.prefs.theme, Some(PrefTheme::Light));
    assert_eq!(r2.prefs.default_view, Some(PrefView::Grid));
    assert_eq!(r2.prefs.folder_views, r.prefs.folder_views);
    assert_eq!(r2.prefs.start_folders, r.prefs.start_folders);

    // The Details pane switch is kept like the rest.
    let r3 = patch(&hub, &cookie, json!({"details_open": true})).await;
    assert!(r3.prefs.details_open);
    assert!(!r3.prefs.show_hidden);
    assert!(get(&hub, &cookie).await.prefs.details_open);

    // `null` resets theme, sort and default_view only.
    let r3 = patch(
        &hub,
        &cookie,
        json!({"theme": null, "sort": null, "default_view": null}),
    )
    .await;
    assert_eq!(r3.prefs.theme, None);
    assert_eq!(r3.prefs.sort, None);
    assert_eq!(r3.prefs.default_view, None);
    assert_eq!(r3.prefs.folder_views, r.prefs.folder_views);

    // Lists and maps are replaced whole; an empty one clears.
    let r4 = patch(
        &hub,
        &cookie,
        json!({
            "folder_views": [],
            "start_folders": {"n2": "/srv"}
        }),
    )
    .await;
    assert!(r4.prefs.folder_views.is_empty());
    assert_eq!(r4.prefs.start_folders.len(), 1);
    assert_eq!(r4.prefs.start_folders["n2"], "/srv");
    assert!(r4.updated_at_ms >= r.updated_at_ms);
    hub.shutdown().await;
}

#[tokio::test]
async fn validation() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let view = |node: &str, path: &str| json!({"node_id": node, "path": path, "view": "list"});

    invalid(
        &hub,
        &cookie,
        json!({"folder_views": [view("n1", "relative")]}),
    )
    .await;
    invalid(
        &hub,
        &cookie,
        json!({"folder_views": [view("n1", "/a/../b")]}),
    )
    .await;
    invalid(
        &hub,
        &cookie,
        json!({"folder_views": [view("n1", "/a\u{0}b")]}),
    )
    .await;
    invalid(&hub, &cookie, json!({"folder_views": [view("", "/a")]})).await;
    invalid(
        &hub,
        &cookie,
        json!({"folder_views": [view(&"n".repeat(65), "/a")]}),
    )
    .await;
    invalid(&hub, &cookie, json!({"start_folders": {"n1": "nope"}})).await;
    invalid(&hub, &cookie, json!({"start_folders": {"": "/a"}})).await;
    invalid(
        &hub,
        &cookie,
        json!({"start_folders": {"n".repeat(65): "/a"}}),
    )
    .await;
    // Unknown enum values, wrong types and non-JSON.
    invalid(&hub, &cookie, json!({"theme": "purple"})).await;
    invalid(&hub, &cookie, json!({"show_hidden": "yes"})).await;
    invalid(
        &hub,
        &cookie,
        json!({"sort": {"key": "color", "dir": "asc"}}),
    )
    .await;
    invalid(
        &hub,
        &cookie,
        json!({"folder_views": [{"node_id": "n1", "path": "/a", "view": "tiles"}]}),
    )
    .await;
    let resp = hub
        .req(Method::PATCH, routes::PREFS, Some(&cookie))
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));

    // A node id of exactly 64 characters is fine.
    let ok = patch(
        &hub,
        &cookie,
        json!({"start_folders": {"n".repeat(64): "/a"}}),
    )
    .await;
    assert_eq!(ok.prefs.start_folders.len(), 1);

    // Too many start folders.
    let many: serde_json::Map<String, Value> = (0..=PREFS_MAX_START_FOLDERS)
        .map(|i| (format!("n{i}"), json!("/a")))
        .collect();
    invalid(&hub, &cookie, json!({"start_folders": many})).await;

    // Nothing from the rejected requests was stored.
    let r = get(&hub, &cookie).await;
    assert!(r.prefs.folder_views.is_empty());
    assert_eq!(r.prefs.start_folders.len(), 1);
    assert_eq!(r.prefs.theme, None);
    hub.shutdown().await;
}

#[tokio::test]
async fn paths_are_normalized_folder_views_deduped_and_capped() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let view = |node: &str, path: &str, v: &str| json!({"node_id": node, "path": path, "view": v});

    let r = patch(
        &hub,
        &cookie,
        json!({
            "folder_views": [
                view("n1", "/a", "list"),
                view("n1", "/b//", "list"),
                view("n2", "/a", "list"),
                view("n1", "/a/", "grid"),
            ],
            "start_folders": {"n1": "/home//alice/", "n2": "/c:/Users"}
        }),
    )
    .await;
    let got: Vec<_> = r
        .prefs
        .folder_views
        .iter()
        .map(|v| (v.node_id.as_str(), v.path.as_str(), v.view))
        .collect();
    assert_eq!(
        got,
        [
            ("n1", "/b", PrefView::List),
            ("n2", "/a", PrefView::List),
            ("n1", "/a", PrefView::Grid),
        ],
        "the last choice for a folder wins and sits last"
    );
    assert_eq!(r.prefs.start_folders["n1"], "/home/alice");
    assert_eq!(r.prefs.start_folders["n2"], "/C:/Users");

    // More than the cap: the oldest (first) are dropped.
    let views: Vec<Value> = (0..PREFS_MAX_FOLDER_VIEWS + 25)
        .map(|i| view("n1", &format!("/d{i}"), "grid"))
        .collect();
    let r = patch(&hub, &cookie, json!({"folder_views": views})).await;
    assert_eq!(r.prefs.folder_views.len(), PREFS_MAX_FOLDER_VIEWS);
    assert_eq!(r.prefs.folder_views[0].path, "/d25");
    assert_eq!(
        r.prefs.folder_views.last().unwrap().path,
        format!("/d{}", PREFS_MAX_FOLDER_VIEWS + 24)
    );
    assert_eq!(
        get(&hub, &cookie).await.prefs.folder_views.len(),
        PREFS_MAX_FOLDER_VIEWS
    );
    hub.shutdown().await;
}

#[tokio::test]
async fn needs_a_session_and_the_csrf_header() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    // Signed out.
    let resp = hub
        .req(Method::GET, routes::PREFS, None)
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (401, "unauthorized".to_string()));
    let resp = hub
        .req(Method::PATCH, routes::PREFS, None)
        .json(&json!({"show_hidden": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (401, "unauthorized".to_string()));

    // Signed in, but no CSRF header on the PATCH.
    let resp = hub
        .http
        .patch(hub.url(routes::PREFS))
        .header("cookie", &cookie)
        .json(&json!({"show_hidden": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (403, "csrf_required".to_string()));
    assert!(!get(&hub, &cookie).await.prefs.show_hidden);
    hub.shutdown().await;
}

#[tokio::test]
async fn prefs_survive_logout_and_login() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    patch(
        &hub,
        &cookie,
        json!({"theme": "light", "start_folders": {"n1": "/srv"}}),
    )
    .await;

    let resp = hub
        .req(Method::POST, routes::LOGOUT_ALL, Some(&cookie))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert_eq!(hub.get(routes::PREFS, &cookie).await.status(), 401);

    let again = session_cookie(&hub.login("owner", PASSWORD).await).unwrap();
    let r = get(&hub, &again).await;
    assert_eq!(r.prefs.theme, Some(PrefTheme::Light));
    assert_eq!(r.prefs.start_folders["n1"], "/srv");
    assert!(r.updated_at_ms > 0);
    hub.shutdown().await;
}

#[tokio::test]
async fn prefs_belong_to_the_user() {
    use keepnet_hub::auth::session;
    let hub = Hub::start().await;
    let owner = hub.setup_owner().await;
    patch(&hub, &owner, json!({"show_hidden": true, "theme": "light"})).await;

    // A second account (there is no way to make one through the API, so it
    // is created directly) sees its own defaults and keeps its own changes.
    let token = hub
        .hub
        .state()
        .db
        .call(|c| {
            c.execute(
                "INSERT INTO users(username, password_hash, created_at) VALUES ('guest', 'x', 0)",
                [],
            )?;
            let id = c.last_insert_rowid();
            session::create(c, id, "test", "127.0.0.1", keepnet_hub::util::now_ms())
        })
        .await
        .unwrap();
    let guest = format!("{}={token}", routes::SESSION_COOKIE);
    let r = get(&hub, &guest).await;
    assert!(!r.prefs.show_hidden);
    assert_eq!(r.updated_at_ms, 0);
    patch(&hub, &guest, json!({"theme": "dark"})).await;

    let o = get(&hub, &owner).await;
    assert!(o.prefs.show_hidden);
    assert_eq!(o.prefs.theme, Some(PrefTheme::Light));
    let g = get(&hub, &guest).await;
    assert!(!g.prefs.show_hidden);
    assert_eq!(g.prefs.theme, Some(PrefTheme::Dark));
    hub.shutdown().await;
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    // Under the cap per entry, but far over the request size limit.
    let big: serde_json::Map<String, Value> = (0..PREFS_MAX_START_FOLDERS)
        .map(|i| (format!("n{i}"), json!(format!("/{}", "a".repeat(3000)))))
        .collect();
    let resp = patch_raw(&hub, &cookie, json!({"start_folders": big})).await;
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));
    assert!(get(&hub, &cookie).await.prefs.start_folders.is_empty());
    hub.shutdown().await;
}
