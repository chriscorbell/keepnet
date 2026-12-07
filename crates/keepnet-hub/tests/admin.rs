mod common;

use common::fake_agent::{FakeAgent, FakeOpts, volume};
use common::*;
use keepnet_proto::api::{
    AuditList, CreateJoinTokenRequest, JoinResponse, JoinTokenResponse, NodeList, NodeSummary,
    RenameNodeRequest,
};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::json;

fn token_req(name: Option<&str>, reenroll: Option<&str>) -> CreateJoinTokenRequest {
    CreateJoinTokenRequest {
        node_name: name.map(str::to_string),
        reenroll_node_id: reenroll.map(str::to_string),
    }
}

async fn nodes(hub: &Hub, cookie: &str) -> Vec<NodeSummary> {
    hub.get(routes::NODES, cookie)
        .await
        .json::<NodeList>()
        .await
        .unwrap()
        .nodes
}

#[tokio::test]
async fn join_token_lifecycle() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    // Token creation validates names and needs a session.
    let resp = hub
        .req(Method::POST, routes::ADMIN_JOIN_TOKENS, None)
        .json(&token_req(None, None))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let resp = hub
        .create_token(&cookie, &token_req(Some("Bad Name"), None))
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));
    let resp = hub
        .create_token(&cookie, &token_req(Some("a"), Some("b")))
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".to_string()));
    let resp = hub
        .create_token(&cookie, &token_req(None, Some("no-such-id")))
        .await;
    assert_eq!(error_code(resp).await, (404, "node_not_found".to_string()));

    let before = keepnet_hub::util::now_ms();
    let t: JoinTokenResponse = hub
        .create_token(&cookie, &token_req(Some("node-a"), None))
        .await
        .json()
        .await
        .unwrap();
    assert!(t.token.starts_with("kjt_") && t.token.len() > 40);
    assert!((before + 3_599_000..=before + 3_601_000 + 5_000).contains(&t.expires_at_ms));
    assert_eq!(
        t.join_command,
        format!(
            "keepnet-agent join http://127.0.0.1:7340 --token {} --allow-insecure-http",
            t.token
        ),
        "loopback http joins need the insecure flag"
    );
    // The token is stored hashed.
    let stored: String = hub
        .hub
        .state()
        .db
        .call(|c| c.query_row("SELECT token_hash FROM join_tokens", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_ne!(stored, t.token);
    assert_eq!(stored.len(), 64);

    // Join: works once.
    let resp = hub.join(&t.token, "My-Laptop.local").await;
    assert_eq!(resp.status(), 200);
    let joined: JoinResponse = resp.json().await.unwrap();
    assert_eq!(joined.node_name, "node-a");
    assert!(
        joined
            .credential
            .starts_with(&format!("kac_{}.", joined.node_id))
    );
    let resp = hub.join(&t.token, "My-Laptop.local").await;
    assert_eq!(
        error_code(resp).await,
        (401, "invalid_token".to_string()),
        "one use only"
    );
    let resp = hub.join("kjt_unknown", "x").await;
    assert_eq!(error_code(resp).await, (401, "invalid_token".to_string()));

    // Credentials are stored hashed too.
    let cred_hash: String = hub
        .hub
        .state()
        .db
        .call(|c| c.query_row("SELECT credential_hash FROM nodes", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_ne!(cred_hash, joined.credential);

    // The name is taken now.
    let resp = hub
        .create_token(&cookie, &token_req(Some("node-a"), None))
        .await;
    assert_eq!(error_code(resp).await, (409, "conflict".to_string()));

    // Nodes without a requested name get a slug of the hostname, de-duplicated.
    let mut names = Vec::new();
    for _ in 0..3 {
        let t: JoinTokenResponse = hub
            .create_token(&cookie, &token_req(None, None))
            .await
            .json()
            .await
            .unwrap();
        let j: JoinResponse = hub.join(&t.token, "Studio PC").await.json().await.unwrap();
        names.push(j.node_name);
    }
    assert_eq!(names, ["studio-pc", "studio-pc-2", "studio-pc-3"]);

    // Unsupported protocol versions are refused before the token is spent.
    let t: JoinTokenResponse = hub
        .create_token(&cookie, &token_req(None, None))
        .await
        .json()
        .await
        .unwrap();
    let resp = hub
        .http
        .post(hub.url(routes::AGENT_JOIN))
        .json(&json!({"token": t.token, "hostname": "h", "os": "linux", "arch": "x", "agent_version": "1", "protocol_version": 99}))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (501, "unsupported".to_string()));
    assert_eq!(
        hub.join(&t.token, "h").await.status(),
        200,
        "token still valid"
    );

    let audit: AuditList = hub
        .get(routes::ADMIN_AUDIT, &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.action == "node.enrolled" && e.target == "node-a")
    );
    hub.shutdown().await;
}

#[tokio::test]
async fn expired_join_tokens_are_rejected() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let t: JoinTokenResponse = hub
        .create_token(&cookie, &token_req(None, None))
        .await
        .json()
        .await
        .unwrap();
    hub.hub
        .state()
        .db
        .call(|c| c.execute("UPDATE join_tokens SET expires_at = 1", []))
        .await
        .unwrap();
    let resp = hub.join(&t.token, "h").await;
    assert_eq!(error_code(resp).await, (401, "invalid_token".to_string()));
    hub.shutdown().await;
}

#[tokio::test]
async fn rename_revoke_delete_and_reenroll() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let b = hub.enroll(&cookie, Some("node-b")).await;
    let root = tempfile::tempdir().unwrap();

    // Rename: validation, conflict, success.
    let rename = |id: &str, name: &str| {
        hub.req(
            Method::PATCH,
            &format!("/api/v1/admin/nodes/{id}"),
            Some(&cookie),
        )
        .json(&RenameNodeRequest { name: name.into() })
        .send()
    };
    assert_eq!(
        error_code(rename(&a.node_id, "Not Valid").await.unwrap())
            .await
            .1,
        "invalid_request"
    );
    assert_eq!(
        error_code(rename(&a.node_id, "node-b").await.unwrap()).await,
        (409, "conflict".to_string())
    );
    assert_eq!(
        error_code(rename("missing", "x").await.unwrap()).await,
        (404, "node_not_found".to_string())
    );
    let renamed: NodeSummary = rename(&a.node_id, "alpha")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed.name, "alpha");
    let list = nodes(&hub, &cookie).await;
    assert_eq!(
        list.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
        ["alpha", "node-b"]
    );

    // Revoke closes a live connection with 4001 and blocks reconnects.
    let agent = FakeAgent::connect(&hub, &a.credential, root.path(), FakeOpts::default()).await;
    eventually(5, "agent online", || {
        hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    assert!(nodes(&hub, &cookie).await[0].online);
    let revoked: NodeSummary = hub
        .req(
            Method::POST,
            &format!("/api/v1/admin/nodes/{}/revoke", a.node_id),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(revoked.revoked);
    assert_eq!(
        agent.closed(5).await,
        Some(keepnet_proto::agent::CLOSE_REVOKED)
    );
    assert_eq!(agent.shared.goodbyes.lock().unwrap().len(), 1);
    eventually(5, "agent offline", || {
        !hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    let denied =
        FakeAgent::try_connect(&hub, &a.credential, root.path(), FakeOpts::default()).await;
    assert!(denied.is_err(), "revoked credentials fail the upgrade");

    // Re-enroll: the old credential dies, the new one works, revocation clears.
    let t: JoinTokenResponse = hub
        .create_token(&cookie, &token_req(None, Some(&a.node_id)))
        .await
        .json()
        .await
        .unwrap();
    let again: JoinResponse = hub.join(&t.token, "other-host").await.json().await.unwrap();
    assert_eq!(again.node_id, a.node_id);
    assert_eq!(again.node_name, "alpha");
    assert_ne!(again.credential, a.credential);
    assert!(
        FakeAgent::try_connect(&hub, &a.credential, root.path(), FakeOpts::default())
            .await
            .is_err()
    );
    let agent = FakeAgent::connect(&hub, &again.credential, root.path(), FakeOpts::default()).await;
    eventually(5, "re-enrolled agent online", || {
        hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    assert!(!nodes(&hub, &cookie).await[0].revoked);

    // Re-enrolling a connected node disconnects the live (old) connection.
    let t: JoinTokenResponse = hub
        .create_token(&cookie, &token_req(None, Some(&a.node_id)))
        .await
        .json()
        .await
        .unwrap();
    let third: JoinResponse = hub.join(&t.token, "other-host").await.json().await.unwrap();
    assert_eq!(
        agent.closed(5).await,
        Some(keepnet_proto::agent::CLOSE_REPLACED)
    );
    assert_ne!(third.credential, again.credential);

    // Delete removes the node and closes its connection.
    let agent_b = FakeAgent::connect(&hub, &b.credential, root.path(), FakeOpts::default()).await;
    eventually(5, "b online", || {
        hub.hub.state().agents.is_online(&b.node_id)
    })
    .await;
    let resp = hub
        .req(
            Method::DELETE,
            &format!("/api/v1/admin/nodes/{}", b.node_id),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert_eq!(
        agent_b.closed(5).await,
        Some(keepnet_proto::agent::CLOSE_REVOKED)
    );
    assert_eq!(nodes(&hub, &cookie).await.len(), 1);
    let resp = hub
        .req(
            Method::DELETE,
            &format!("/api/v1/admin/nodes/{}", b.node_id),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    assert!(
        FakeAgent::try_connect(&hub, &b.credential, root.path(), FakeOpts::default())
            .await
            .is_err()
    );

    let audit: AuditList = hub
        .get(routes::ADMIN_AUDIT, &cookie)
        .await
        .json()
        .await
        .unwrap();
    let actions: Vec<_> = audit.entries.iter().map(|e| e.action.as_str()).collect();
    for expected in [
        "node.renamed",
        "node.revoked",
        "node.deleted",
        "node.enrolled",
        "node.reenroll_token",
    ] {
        assert!(actions.contains(&expected), "{expected} in {actions:?}");
    }
    hub.shutdown().await;
}

#[tokio::test]
async fn audit_paging() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    for _ in 0..4 {
        hub.login("owner", PASSWORD).await;
    }
    let all: AuditList = hub
        .get(routes::ADMIN_AUDIT, &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(all.entries.len(), 5);
    let page: AuditList = hub
        .get(&format!("{}?limit=2", routes::ADMIN_AUDIT), &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].id, all.entries[0].id, "newest first");
    let before = page.entries[1].id;
    let next: AuditList = hub
        .get(
            &format!("{}?limit=10&before={before}", routes::ADMIN_AUDIT),
            &cookie,
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(next.entries.len(), 3);
    assert!(next.entries.iter().all(|e| e.id < before));
    let bad = hub
        .get(&format!("{}?limit=abc", routes::ADMIN_AUDIT), &cookie)
        .await;
    assert_eq!(bad.status(), 400);
    hub.shutdown().await;
}

#[tokio::test]
async fn hello_updates_the_node_and_stores_volumes() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();

    let before = nodes(&hub, &cookie).await.remove(0);
    assert!(!before.online);
    assert!(before.volumes.is_empty());

    let opts = FakeOpts {
        hostname: "real-host".into(),
        volumes: vec![volume("/"), volume("/srv/data")],
        ..FakeOpts::default()
    };
    let agent = FakeAgent::connect(&hub, &a.credential, root.path(), opts).await;
    assert_eq!(agent.welcome.node_name, "node-a");
    assert_eq!(agent.welcome.node_id, a.node_id);
    assert_eq!(
        agent.welcome.protocol_version,
        keepnet_proto::PROTOCOL_VERSION
    );

    let n = loop {
        let n = nodes(&hub, &cookie).await.remove(0);
        if n.volumes.len() == 2 {
            break n;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert!(n.online);
    assert_eq!(n.hostname, "real-host");
    assert_eq!(n.agent_version, "0.0.0-fake");
    assert_eq!(n.os, "linux");
    assert!(n.last_seen_ms.is_some());

    // A volumes event replaces the stored list.
    agent.push_volumes(vec![volume("/mnt/usb")]);
    loop {
        let n = nodes(&hub, &cookie).await.remove(0);
        if n.volumes.len() == 1 && n.volumes[0].mount_point == "/mnt/usb" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Offline again: volumes and last seen are kept.
    agent.close();
    eventually(5, "offline", || {
        !hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    let n = nodes(&hub, &cookie).await.remove(0);
    assert!(!n.online);
    assert_eq!(n.volumes.len(), 1);
    assert!(n.last_seen_ms.unwrap() > before.enrolled_at_ms - 1);
    hub.shutdown().await;
}

fn place(name: &str, path: &str, kind: keepnet_proto::PlaceKind) -> keepnet_proto::Place {
    keepnet_proto::Place {
        name: name.into(),
        path: path.into(),
        kind,
    }
}

#[tokio::test]
async fn hello_stores_places_and_an_older_agent_clears_them() {
    use keepnet_proto::PlaceKind;
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();

    let before = nodes(&hub, &cookie).await.remove(0);
    assert_eq!(before.home_path, None);
    assert_eq!(before.start_path, None);
    assert!(before.places.is_empty());

    let opts = FakeOpts {
        home_path: Some("/home//alice/".into()),
        start_path: Some("/srv/data".into()),
        places: vec![
            place("Home", "/home/alice", PlaceKind::Home),
            place(
                "  Documents ",
                "/home/alice/Documents/",
                PlaceKind::Documents,
            ),
            place("Relative", "home/alice", PlaceKind::Custom),
            place("Traversal", "/home/../etc", PlaceKind::Custom),
            place("   ", "/srv/blank", PlaceKind::Custom),
            place("Data", "/srv/data", PlaceKind::Custom),
        ],
        ..FakeOpts::default()
    };
    let agent = FakeAgent::connect(&hub, &a.credential, root.path(), opts).await;
    let n = nodes(&hub, &cookie).await.remove(0);
    assert_eq!(n.home_path.as_deref(), Some("/home/alice"));
    assert_eq!(n.start_path.as_deref(), Some("/srv/data"));
    assert_eq!(
        n.places,
        [
            place("Home", "/home/alice", PlaceKind::Home),
            place("Documents", "/home/alice/Documents", PlaceKind::Documents),
            place("Data", "/srv/data", PlaceKind::Custom),
        ],
        "paths are normalized, names trimmed, invalid entries dropped"
    );

    // Offline: kept.
    agent.close();
    eventually(5, "offline", || {
        !hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    let n = nodes(&hub, &cookie).await.remove(0);
    assert!(!n.online);
    assert_eq!(n.home_path.as_deref(), Some("/home/alice"));
    assert_eq!(n.start_path.as_deref(), Some("/srv/data"));
    assert_eq!(n.places.len(), 3);

    // Back with an older agent that sends none: the stale values go.
    let agent = FakeAgent::connect(&hub, &a.credential, root.path(), FakeOpts::default()).await;
    let n = nodes(&hub, &cookie).await.remove(0);
    assert_eq!(n.home_path, None);
    assert_eq!(n.start_path, None);
    assert!(n.places.is_empty());
    drop(agent);
    hub.shutdown().await;
}

#[tokio::test]
async fn a_places_event_replaces_the_places_without_reconnecting() {
    use keepnet_proto::PlaceKind;
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    let opts = FakeOpts {
        hostname: "real-host".into(),
        volumes: vec![volume("/")],
        home_path: Some("/home/alice".into()),
        start_path: Some("/srv/data".into()),
        places: vec![place("Home", "/home/alice", PlaceKind::Home)],
        ..FakeOpts::default()
    };
    let agent = FakeAgent::connect(&hub, &a.credential, root.path(), opts).await;
    // Each wait below fails the test after 10 s instead of hanging it.
    let deadline = || tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    // The hub stores the volumes a moment after the handshake.
    let until = deadline();
    let before = loop {
        let n = nodes(&hub, &cookie).await.remove(0);
        if n.volumes.len() == 1 {
            break n;
        }
        assert!(tokio::time::Instant::now() < until, "timed out: {n:?}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(before.places.len(), 1);

    // The grant arrives: the protected folders appear, a bad entry is dropped
    // the way it would be from a hello, and the start folder is gone.
    agent.push_places(
        Some("/home//alice/"),
        None,
        vec![
            place("Home", "/home/alice", PlaceKind::Home),
            place(
                " Documents ",
                "/home/alice/Documents/",
                PlaceKind::Documents,
            ),
            place("Relative", "home/alice", PlaceKind::Custom),
        ],
    );
    let until = deadline();
    let n = loop {
        let n = nodes(&hub, &cookie).await.remove(0);
        if n.places.len() == 2 {
            break n;
        }
        assert!(tokio::time::Instant::now() < until, "timed out: {n:?}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert!(n.online, "no reconnect was needed");
    assert_eq!(n.home_path.as_deref(), Some("/home/alice"));
    assert_eq!(n.start_path, None, "the event replaces the hello's value");
    assert_eq!(
        n.places,
        [
            place("Home", "/home/alice", PlaceKind::Home),
            place("Documents", "/home/alice/Documents", PlaceKind::Documents),
        ]
    );
    // Other columns are untouched.
    assert_eq!(n.hostname, before.hostname);
    assert_eq!(n.agent_version, before.agent_version);
    assert_eq!(n.volumes.len(), 1);

    // A later event with nothing in it empties them.
    agent.push_places(None, None, vec![]);
    let until = deadline();
    loop {
        let n = nodes(&hub, &cookie).await.remove(0);
        if n.places.is_empty() && n.home_path.is_none() {
            break;
        }
        assert!(tokio::time::Instant::now() < until, "timed out: {n:?}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    hub.shutdown().await;
}

#[tokio::test]
async fn hello_places_are_capped_and_bad_paths_dropped() {
    use keepnet_proto::PlaceKind;
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    let mut places: Vec<_> = (0..100)
        .map(|i| place(&format!("p{i}"), &format!("/p/{i}"), PlaceKind::Custom))
        .collect();
    places[0].name = "n".repeat(500);
    let opts = FakeOpts {
        home_path: Some("not-absolute".into()),
        start_path: Some("/a/../b".into()),
        places,
        ..FakeOpts::default()
    };
    let _agent = FakeAgent::connect(&hub, &a.credential, root.path(), opts).await;
    let n = nodes(&hub, &cookie).await.remove(0);
    assert_eq!(n.home_path, None);
    assert_eq!(n.start_path, None);
    assert_eq!(n.places.len(), 64);
    assert_eq!(n.places[0].name.chars().count(), 100);
    assert_eq!(n.places[63].path, "/p/63");
    hub.shutdown().await;
}
