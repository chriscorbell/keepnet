//! The `keepnet-hub node` commands, run as the real binary against the
//! database of an in-process hub (and with no hub at all).

mod common;

use common::agent::{AgentSetup, RealAgent};
use common::{Hub, error_code, within};
use keepnet_proto::api::AuditList;
use keepnet_proto::routes;
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;

struct Out {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `keepnet-hub <args>` with no KEEPNET_* variables but the data dir.
async fn cli(data: &Path, args: &[&str]) -> Out {
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_keepnet-hub"))
        .args(args)
        .env_clear()
        .env("KEEPNET_DATA_DIR", data)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = within(60, "the command to finish", child)
        .await
        .expect("runs keepnet-hub");
    Out {
        success: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// The one-line token a successful `node join-token` prints.
fn token_of(out: &Out) -> String {
    assert!(out.success, "failed: {}", out.stderr);
    assert_eq!(out.stdout.lines().count(), 1, "stdout: {:?}", out.stdout);
    assert!(out.stdout.ends_with('\n'));
    let token = out.stdout.trim_end().to_string();
    assert!(token.starts_with("kjt_") && token.len() > 40, "{token}");
    token
}

fn assert_fails(out: &Out, stderr_has: &str) {
    assert!(!out.success, "should fail: {}", out.stdout);
    assert_ne!(out.code, Some(0));
    assert_eq!(out.stdout, "", "nothing on stdout when it fails");
    assert!(
        out.stderr.contains(stderr_has),
        "stderr {:?} lacks {stderr_has:?}",
        out.stderr
    );
}

async fn audit(hub: &Hub, cookie: &str) -> Vec<(String, String, String)> {
    let list: AuditList = hub
        .get(routes::ADMIN_AUDIT, cookie)
        .await
        .json()
        .await
        .unwrap();
    list.entries
        .into_iter()
        .map(|e| (e.actor, e.action, e.target))
        .collect()
}

async fn stored_expiry(hub: &Hub) -> (i64, i64) {
    hub.hub
        .state()
        .db
        .call(|c| {
            c.query_row(
                "SELECT created_at, expires_at FROM join_tokens ORDER BY created_at DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn cli_token_enrolls_a_real_agent_once() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let out = cli(hub.data.path(), &["node", "join-token", "--name", "node-a"]).await;
    let token = token_of(&out);
    assert!(out.stderr.contains("keepnet-agent join"), "{}", out.stderr);
    assert!(
        !out.stderr.contains(&token),
        "the token appears only on stdout"
    );

    let root = tempfile::tempdir().unwrap();
    let files = root.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    let agent = RealAgent::start_with_token(
        &hub,
        &hub.base,
        &cookie,
        "node-a",
        &token,
        &files,
        AgentSetup::default(),
    )
    .await;

    // Single use.
    let resp = hub.join(&token, "again").await;
    assert_eq!(error_code(resp).await, (401, "invalid_token".to_string()));

    // The audit log says who made it.
    let rows = audit(&hub, &cookie).await;
    assert!(
        rows.contains(&("cli".into(), "node.join_token".into(), "node-a".into())),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.1 == "node.enrolled" && r.2 == "node-a")
    );

    // `node list`: online, as JSON and as a table.
    let out = cli(hub.data.path(), &["node", "list", "--json"]).await;
    assert!(out.success, "{}", out.stderr);
    let list: Vec<Value> = serde_json::from_str(&out.stdout).expect("stdout is one JSON array");
    assert_eq!(list.len(), 1);
    let n = &list[0];
    assert_eq!(n["name"], "node-a");
    assert_eq!(n["online"], true);
    assert_eq!(n["revoked"], false);
    assert!(n["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(n["last_seen_ms"].as_i64().is_some());
    assert!(n["enrolled_at_ms"].as_i64().is_some());
    for key in ["os", "arch", "hostname", "agent_version"] {
        assert!(n[key].is_string(), "{key}");
    }
    // The places fields are always there (null or a list).
    for key in ["home_path", "start_path"] {
        assert!(n[key].is_null() || n[key].is_string(), "{key}: {}", n[key]);
    }
    assert!(n["places"].is_array(), "{}", n["places"]);
    let id = n["id"].as_str().unwrap().to_string();

    let out = cli(hub.data.path(), &["node", "list"]).await;
    assert!(out.success, "{}", out.stderr);
    let mut lines = out.stdout.lines();
    let header = lines.next().unwrap();
    for col in ["NAME", "ID", "STATUS", "OS", "AGENT"] {
        assert!(header.contains(col), "{header:?}");
    }
    let row = lines.next().unwrap();
    assert!(row.starts_with("node-a") && row.contains(&id) && row.contains("online"));
    assert_eq!(lines.next(), None);

    // Re-enrolling an existing node through the CLI, audited as such.
    let out = cli(hub.data.path(), &["node", "join-token", "--reenroll", &id]).await;
    token_of(&out);
    let rows = audit(&hub, &cookie).await;
    assert!(
        rows.contains(&("cli".into(), "node.reenroll_token".into(), "node-a".into())),
        "{rows:?}"
    );

    // Revoked nodes say so.
    let resp = hub
        .req(
            reqwest::Method::POST,
            &format!("/api/v1/admin/nodes/{id}/revoke"),
            Some(&cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let out = cli(hub.data.path(), &["node", "list", "--json"]).await;
    let list: Vec<Value> = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(list[0]["revoked"], true);
    assert_eq!(list[0]["online"], false);
    assert!(
        cli(hub.data.path(), &["node", "list"])
            .await
            .stdout
            .contains("revoked")
    );

    agent.stop().await;
    hub.shutdown().await;
}

#[tokio::test]
async fn cli_tokens_expire_and_keep_their_lifetime() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;

    // Default: the web UI's one hour.
    token_of(&cli(hub.data.path(), &["node", "join-token"]).await);
    let (created, expires) = stored_expiry(&hub).await;
    assert!((3_599_000..=3_601_000).contains(&(expires - created)));

    token_of(
        &cli(
            hub.data.path(),
            &["node", "join-token", "--expires-in", "2h"],
        )
        .await,
    );
    let (created, expires) = stored_expiry(&hub).await;
    assert!((7_199_000..=7_201_000).contains(&(expires - created)));

    // A short one, then pushed into the past: rejected.
    let token = token_of(
        &cli(
            hub.data.path(),
            &["node", "join-token", "--expires-in", "1m"],
        )
        .await,
    );
    let (created, expires) = stored_expiry(&hub).await;
    assert!(
        (59_000..=61_000).contains(&(expires - created)),
        "{}",
        expires - created
    );
    hub.hub
        .state()
        .db
        .call(|c| c.execute("UPDATE join_tokens SET expires_at = 1", []))
        .await
        .unwrap();
    let resp = hub.join(&token, "h").await;
    assert_eq!(error_code(resp).await, (401, "invalid_token".to_string()));
    let _ = cookie;
    hub.shutdown().await;
}

#[tokio::test]
async fn cli_works_with_no_hub_running() {
    let data = tempfile::tempdir().unwrap();
    // A fresh data dir: the command creates and migrates the database.
    let list = cli(data.path(), &["node", "list", "--json"]).await;
    assert!(list.success, "{}", list.stderr);
    assert_eq!(list.stdout.trim(), "[]");
    let plain = cli(data.path(), &["node", "list"]).await;
    assert!(
        plain.success && plain.stdout.starts_with("NAME"),
        "{plain:?}",
        plain = plain.stdout
    );

    let token = token_of(&cli(data.path(), &["node", "join-token", "--name", "node-a"]).await);

    // Start a hub on that directory; the token works.
    let dir = data.path().to_path_buf();
    let hub = Hub::start_with(move |c| c.data_dir = dir).await;
    let resp = hub.join(&token, "My-Laptop").await;
    assert_eq!(resp.status(), 200);
    let joined: keepnet_proto::api::JoinResponse = resp.json().await.unwrap();
    assert_eq!(joined.node_name, "node-a");

    // The CLI audit row is in the same database the hub serves.
    let cookie = hub.setup_owner().await;
    let rows = audit(&hub, &cookie).await;
    assert!(
        rows.contains(&("cli".into(), "node.join_token".into(), "node-a".into())),
        "{rows:?}"
    );

    // Enrolled but never connected: `never`.
    let out = cli(data.path(), &["node", "list"]).await;
    let row = out.stdout.lines().nth(1).unwrap();
    assert!(row.starts_with("node-a") && row.contains("never"), "{row}");
    hub.shutdown().await;
}

#[tokio::test]
async fn bad_requests_fail_with_nothing_on_stdout() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let data = hub.data.path();
    let enrolled = hub.enroll(&cookie, Some("node-a")).await;

    // The two are mutually exclusive.
    let out = cli(
        data,
        &[
            "node",
            "join-token",
            "--name",
            "node-b",
            "--reenroll",
            &enrolled.node_id,
        ],
    )
    .await;
    assert_fails(&out, "--reenroll");

    // Bad lifetimes.
    for bad in ["soon", "1.5h", "h"] {
        let out = cli(data, &["node", "join-token", "--expires-in", bad]).await;
        assert_fails(&out, "not a duration");
    }
    for (bad, why) in [
        ("30s", "at least 1 minute"),
        ("0", "at least 1 minute"),
        ("-5m", "at least 1 minute"),
        ("8d", "at most 7 days"),
    ] {
        // `=` so that "-5m" is a value, not a flag.
        let out = cli(
            data,
            &["node", "join-token", &format!("--expires-in={bad}")],
        )
        .await;
        assert_fails(&out, why);
    }

    // A taken name, an invalid name, an unknown node to re-enroll.
    let out = cli(data, &["node", "join-token", "--name", "node-a"]).await;
    assert_fails(&out, "already exists");
    let out = cli(data, &["node", "join-token", "--name", "Bad Name"]).await;
    assert_fails(&out, "node");
    let out = cli(data, &["node", "join-token", "--reenroll", "no-such-id"]).await;
    assert_fails(&out, "no such node");

    // None of those left a token behind.
    let n: i64 = hub
        .hub
        .state()
        .db
        .call(|c| c.query_row("SELECT COUNT(*) FROM join_tokens", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(n, 1, "only the API-made token for node-a");

    // `--help` documents the flags and says online is inferred.
    let out = cli(data, &["node", "join-token", "--help"]).await;
    for flag in ["--name", "--reenroll", "--expires-in"] {
        assert!(out.stdout.contains(flag), "{flag}");
    }
    let out = cli(data, &["node", "list", "--help"]).await;
    assert!(out.stdout.contains("--json") && out.stdout.contains("inferred"));
    hub.shutdown().await;
}
