//! `agent-status.json`: the running agent keeps it current, and `healthcheck`
//! reads it.

mod support;

use keepnet_agent::status::{
    AgentStatus, ConnState, Health, STATUS_FILE, health, read_status, status_path,
};
use keepnet_agent::{JoinOptions, Timings};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use support::{FakeHub, JOIN_TOKEN, Sandbox, ToAgent, within};
use tokio_util::sync::CancellationToken;

/// Retries are slow enough (1.5 s) that each failure state can be seen.
fn slow_retry() -> Timings {
    let retry = Duration::from_millis(1500);
    Timings {
        backoff_min: retry,
        backoff_max: retry,
        stable_after: Duration::from_secs(30),
        rejected_retry: retry,
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(60),
        volumes_interval: Duration::from_secs(60),
        partial_grace: keepnet_agent::ops::write::partials::GRACE,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

async fn wait_status(config: &Path, what: &str, ok: impl Fn(&AgentStatus) -> bool) -> AgentStatus {
    within(15, what, async {
        loop {
            if let Some(st) = read_status(config).filter(&ok) {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

fn verdict(config: &Path) -> Health {
    health(read_status(config).as_ref(), now_ms())
}

#[tokio::test]
async fn the_status_file_follows_the_connection() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &config, opts)
        .await
        .unwrap();
    assert!(read_status(&config).is_none());
    assert!(!verdict(&config).is_healthy());

    let shutdown = CancellationToken::new();
    let task = {
        let (path, token) = (config.clone(), shutdown.clone());
        tokio::spawn(
            async move { keepnet_agent::run_with_timings(&path, token, slow_retry()).await },
        )
    };

    // Connected, with who and where.
    let mut conn = hub.accept().await;
    let up = wait_status(&config, "the connected state", |s| {
        s.state == ConnState::Connected
    })
    .await;
    assert_eq!(up.pid, std::process::id());
    assert_eq!(up.hub_url, hub.url());
    assert_eq!(up.agent_version, env!("CARGO_PKG_VERSION"));
    assert!(up.last_error.is_none());
    assert!(up.index.is_some());
    assert!(up.updated_ms >= up.since_ms);
    assert!(verdict(&config).is_healthy(), "{:?}", verdict(&config));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(status_path(&config))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(conn.stat("/").await.is_ok());

    // The connection drops: disconnected, but still healthy (reconnecting).
    conn.send(ToAgent::Close(1011));
    drop(conn);
    let down = wait_status(&config, "the disconnected state", |s| {
        s.state == ConnState::Disconnected
    })
    .await;
    assert!(
        down.last_error
            .as_deref()
            .is_some_and(|e| e.contains("1011")),
        "{:?}",
        down.last_error
    );
    assert!(verdict(&config).is_healthy());
    let conn = hub.accept().await;
    let again = wait_status(&config, "the reconnect", |s| {
        s.state == ConnState::Connected && s.since_ms > down.since_ms
    })
    .await;
    assert!(again.last_error.is_none());

    // The hub can't work with this agent.
    conn.send(ToAgent::Close(4002));
    drop(conn);
    wait_status(&config, "the incompatible state", |s| {
        s.state == ConnState::Incompatible
    })
    .await;
    let h = verdict(&config);
    assert!(!h.is_healthy());
    assert!(h.message().contains("version mismatch"), "{}", h.message());
    let conn = hub.accept().await;
    wait_status(&config, "recovery from incompatible", |s| {
        s.state == ConnState::Connected
    })
    .await;

    // The credential is revoked: rejected, and stays so while the hub
    // refuses it.
    let credential = hub.shared.credential.lock().unwrap().clone();
    hub.set_credential("kac_node-1.rotated");
    conn.send(ToAgent::Close(4001));
    drop(conn);
    let rejected = wait_status(&config, "the rejected state", |s| {
        s.state == ConnState::Rejected
    })
    .await;
    let h = verdict(&config);
    assert!(!h.is_healthy());
    assert!(h.message().contains("re-enroll"), "{}", h.message());
    let attempts = hub
        .shared
        .connect_attempts
        .load(std::sync::atomic::Ordering::SeqCst);
    within(10, "a retry with the rejected credential", async {
        while hub
            .shared
            .connect_attempts
            .load(std::sync::atomic::Ordering::SeqCst)
            == attempts
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(
        read_status(&config).unwrap().state,
        ConnState::Rejected,
        "a refused retry stays rejected"
    );
    assert_eq!(
        read_status(&config).unwrap().since_ms,
        rejected.since_ms,
        "and keeps the time it began"
    );

    // The hub accepts the credential again: back to connected.
    hub.set_credential(&credential);
    let _conn = hub.accept().await;
    wait_status(&config, "recovery from rejected", |s| {
        s.state == ConnState::Connected
    })
    .await;

    // Shutdown leaves a stopped agent, written before `run` returns.
    shutdown.cancel();
    within(10, "the agent to stop", task)
        .await
        .unwrap()
        .unwrap();
    let last = read_status(&config).unwrap();
    assert_eq!(last.state, ConnState::Stopped);
    assert_eq!(
        verdict(&config),
        Health::Unhealthy("the agent stopped".into())
    );
    for entry in std::fs::read_dir(config.parent().unwrap()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp-"), "left behind: {name}");
    }
}

#[tokio::test]
async fn an_unreachable_hub_reads_as_reconnecting_then_stopped() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let opts = JoinOptions {
        allow_insecure_http: true,
        ca_cert: None,
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &config, opts)
        .await
        .unwrap();
    drop(hub); // nothing listens on the hub's port any more

    let shutdown = CancellationToken::new();
    let task = {
        let (path, token) = (config.clone(), shutdown.clone());
        tokio::spawn(
            async move { keepnet_agent::run_with_timings(&path, token, slow_retry()).await },
        )
    };
    let st = wait_status(&config, "a failed attempt", |s| {
        s.state == ConnState::Disconnected
    })
    .await;
    assert!(st.last_error.is_some());
    assert!(verdict(&config).is_healthy(), "within the grace period");
    shutdown.cancel();
    within(10, "the agent to stop", task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read_status(&config).unwrap().state, ConnState::Stopped);
}

fn write_status(config: &Path, state: ConnState, since_ago_ms: i64, updated_ago_ms: i64) {
    let now = now_ms();
    let status = AgentStatus {
        state,
        since_ms: now - since_ago_ms,
        updated_ms: now - updated_ago_ms,
        pid: 1,
        agent_version: "0.1.0".into(),
        hub_url: "https://hub.example.lan".into(),
        last_error: None,
        index: None,
        full_disk_access: None,
    };
    let path = status_path(config);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string(&status).unwrap()).unwrap();
}

fn healthcheck(config: &Path) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_keepnet-agent"))
        .arg("--config")
        .arg(config)
        .arg("healthcheck")
        .env_remove("KEEPNET_AGENT_CONFIG")
        .output()
        .unwrap();
    (
        out.status.code().expect("the process was killed"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn the_healthcheck_command_reads_the_status_file() {
    let sb = Sandbox::new();
    let config = sb.config_path();

    let (code, out) = healthcheck(&config);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("no status file"), "{out}");

    write_status(&config, ConnState::Connected, 5_000, 1_000);
    let (code, out) = healthcheck(&config);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("healthy"), "{out}");

    write_status(&config, ConnState::Connected, 600_000, 400_000);
    let (code, out) = healthcheck(&config);
    assert_eq!(code, 1, "a stale file: {out}");

    write_status(&config, ConnState::Rejected, 5_000, 1_000);
    assert_eq!(healthcheck(&config).0, 1);

    write_status(&config, ConnState::Stopped, 5_000, 1_000);
    let (code, out) = healthcheck(&config);
    assert_eq!(code, 1);
    assert!(out.contains("stopped"), "{out}");

    // A file that isn't a status file reads as no status.
    std::fs::write(status_path(&config), "not json").unwrap();
    assert_eq!(healthcheck(&config).0, 1);
    assert_eq!(STATUS_FILE, "agent-status.json");
}
