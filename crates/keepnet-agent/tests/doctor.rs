//! `keepnet-agent doctor` against fake hubs and a sandboxed config folder.
//! Nothing here touches the real system: the machine facts (user, watch limit,
//! OS) are injected through `DoctorEnv`.

mod support;

use axum::Router;
use axum::response::Redirect;
use keepnet_agent::AgentConfig;
use keepnet_agent::doctor::{self, Check, DoctorEnv, DoctorOptions, Report, Status};
use keepnet_agent::status::{self, AgentStatus, ConnState};
use keepnet_agent::sysuser::ProcessUser;
use keepnet_proto::agent::index::AgentIndexStatus;
use std::path::Path;
use std::time::Duration;
use support::{FakeHub, Sandbox, self_signed, self_signed_for, within};

const NOW_MS: i64 = 1_800_000_000_000;

/// A machine that looks ordinary: Linux, not elevated, plenty of watches.
fn env(sb: &Sandbox) -> DoctorEnv {
    let limit = sb.dir.path().join("max_user_watches");
    if !limit.exists() {
        std::fs::write(&limit, "1048576\n").unwrap();
    }
    DoctorEnv {
        os: "linux",
        is_elevated: false,
        user_name: Some("alice".into()),
        home: Some(sb.dir.path().to_path_buf()),
        inotify_limit_path: limit,
        now_ms: NOW_MS,
        in_container: false,
        current_exe: Some("/usr/local/bin/keepnet-agent".into()),
        windows_startup: Some(Vec::new()),
        proc_root: sb.dir.path().join("proc"),
        process_user: |_| None,
        process_uid: |_| None,
    }
}

fn config(hub_url: &str, credential: &str) -> AgentConfig {
    AgentConfig {
        hub_url: hub_url.into(),
        node_id: "node-1".into(),
        node_name: "node-a".into(),
        credential: credential.into(),
        allow_insecure_http: hub_url.starts_with("http://"),
        ca_cert: None,
        read_only_paths: vec![],
        trash_roots: vec![],
        trash_roots_only: false,
        index: Default::default(),
    }
}

fn options(sb: &Sandbox, env: DoctorEnv) -> DoctorOptions {
    DoctorOptions {
        config_path: sb.config_path(),
        timeout: Duration::from_secs(5),
        env,
    }
}

async fn run(sb: &Sandbox, cfg: &AgentConfig) -> Report {
    cfg.save(&sb.config_path()).unwrap();
    within(60, "doctor", doctor::run(&options(sb, env(sb)))).await
}

fn check<'a>(report: &'a Report, id: &str) -> &'a Check {
    report
        .check(id)
        .unwrap_or_else(|| panic!("no check {id} in {:?}", ids(report)))
}

fn ids(report: &Report) -> Vec<&str> {
    report.checks.iter().map(|c| c.id.as_str()).collect()
}

fn fix(report: &Report, id: &str) -> String {
    check(report, id)
        .fix
        .clone()
        .unwrap_or_else(|| panic!("{id} has no fix: {:?}", check(report, id)))
}

fn write_status(sb: &Sandbox, st: &AgentStatus) {
    let path = status::status_path(&sb.config_path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string(st).unwrap()).unwrap();
}

fn status_at(state: ConnState, index: Option<AgentIndexStatus>) -> AgentStatus {
    AgentStatus {
        state,
        since_ms: NOW_MS - 3_600_000,
        updated_ms: NOW_MS - 5_000,
        pid: 4242,
        agent_version: keepnet_proto::VERSION.into(),
        hub_url: "https://hub.example.lan".into(),
        last_error: None,
        index,
        full_disk_access: None,
    }
}

/// A loopback URL nothing listens on.
fn dead_url() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    format!("http://127.0.0.1:{port}")
}

fn index_counts(watched: u64, unwatched: u64) -> AgentIndexStatus {
    AgentIndexStatus {
        watched_dirs: watched,
        unwatched_dirs: unwatched,
        ..Default::default()
    }
}

/// Serves `app` on loopback, plain http.
async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(l, app).await.unwrap();
    });
    (url, task)
}

#[tokio::test]
async fn the_checks_come_in_the_documented_order() {
    let sb = Sandbox::new();
    let report = run(&sb, &config(&dead_url(), "kac_node-1.secret-one")).await;
    assert_eq!(
        ids(&report),
        [
            "config",
            "config_permissions",
            "user",
            "read_only_paths",
            "hub_dns",
            "hub_tcp",
            "hub_tls",
            "hub_auth",
            "agent_status",
            "inotify",
            "full_disk_access",
            "windows_startup",
        ]
    );
    // Other OSes' checks are skipped, not run.
    assert_eq!(check(&report, "full_disk_access").status, Status::Skip);
    assert_eq!(check(&report, "windows_startup").status, Status::Skip);
}

#[tokio::test]
async fn an_unreachable_hub_fails_tcp_and_skips_the_rest() {
    let sb = Sandbox::new();
    let report = run(&sb, &config(&dead_url(), "kac_node-1.secret-one")).await;
    assert_eq!(check(&report, "config").status, Status::Ok);
    assert_eq!(check(&report, "hub_dns").status, Status::Ok);
    let tcp = check(&report, "hub_tcp");
    assert_eq!(tcp.status, Status::Fail, "{tcp:?}");
    assert!(
        tcp.detail.contains("nothing is listening"),
        "{}",
        tcp.detail
    );
    assert!(fix(&report, "hub_tcp").contains("hub_url"));
    for id in ["hub_tls", "hub_auth"] {
        let c = check(&report, id);
        assert_eq!(c.status, Status::Skip, "{c:?}");
        assert!(c.detail.contains("hub_tcp failed"), "{}", c.detail);
    }
    assert!(report.failed());
}

#[tokio::test]
async fn a_name_that_does_not_resolve_fails_dns() {
    let sb = Sandbox::new();
    let report = run(
        &sb,
        &config(
            "https://keepnet-doctor-test.invalid",
            "kac_node-1.secret-one",
        ),
    )
    .await;
    let dns = check(&report, "hub_dns");
    assert_eq!(dns.status, Status::Fail, "{dns:?}");
    assert!(dns.detail.contains("keepnet-doctor-test.invalid"));
    let fix = fix(&report, "hub_dns");
    assert!(
        fix.contains("hub_url") && fix.contains("hosts file"),
        "{fix}"
    );
    for id in ["hub_tcp", "hub_tls", "hub_auth"] {
        assert_eq!(check(&report, id).status, Status::Skip, "{id}");
    }
    assert!(report.failed());
}

#[tokio::test]
async fn a_private_ca_needs_the_ca_cert_and_a_pinned_one_works_without_kicking_the_agent() {
    let (acceptor, pem) = self_signed();
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let credential = hub.shared.credential.lock().unwrap().clone();

    // No pinned CA: the certificate can't be verified.
    let report = run(&sb, &config(&hub.url(), &credential)).await;
    assert_eq!(check(&report, "hub_tcp").status, Status::Ok);
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Fail, "{tls:?}");
    let f = fix(&report, "hub_tls");
    assert!(
        f.contains("--ca-cert") && f.contains(" join https://"),
        "{f}"
    );
    assert!(f.contains("ca_cert"), "{f}");
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Skip, "{auth:?}");
    assert!(auth.detail.contains("hub_tls failed"), "{}", auth.detail);
    assert_eq!(
        hub.shared
            .connect_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    // With the CA pinned, TLS and the credential check out, and the hub never
    // sees an agent connection: doctor closes before the hello.
    let ca = sb.dir.path().join("hub-ca.pem");
    std::fs::write(&ca, pem).unwrap();
    let mut cfg = config(&hub.url(), &credential);
    cfg.ca_cert = Some(ca.clone());
    let report = run(&sb, &cfg).await;
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Ok, "{tls:?}");
    assert!(tls.detail.contains("TLS 1.3"), "{}", tls.detail);
    assert!(tls.detail.contains("hub-ca.pem"), "{}", tls.detail);
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Ok, "{auth:?}");
    assert!(
        hub.accept_within(Duration::from_millis(700))
            .await
            .is_none(),
        "doctor registered an agent connection with the hub"
    );
    assert_eq!(
        hub.shared
            .connect_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn a_certificate_for_another_name_is_explained() {
    // The certificate covers only the name `localhost`; the hub URL uses the
    // address 127.0.0.1. The CA is trusted, so the name is the only problem.
    let (acceptor, pem) = self_signed_for(&["localhost"], false);
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let ca = sb.dir.path().join("hub-ca.pem");
    std::fs::write(&ca, pem).unwrap();
    let url = format!("https://127.0.0.1:{}", hub.addr.port());
    let mut cfg = config(&url, &hub.shared.credential.lock().unwrap().clone());
    cfg.ca_cert = Some(ca);
    let report = run(&sb, &cfg).await;
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Fail, "{tls:?}");
    assert!(
        tls.detail.contains("doesn't cover 127.0.0.1"),
        "{}",
        tls.detail
    );
    let f = fix(&report, "hub_tls");
    assert!(f.contains("hub_url") && f.contains("reissue"), "{f}");
    assert_eq!(check(&report, "hub_auth").status, Status::Skip);
}

#[tokio::test]
async fn an_expired_certificate_points_at_renewing_it_and_the_clock() {
    let (acceptor, pem) = self_signed_for(&["127.0.0.1"], true);
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let ca = sb.dir.path().join("hub-ca.pem");
    std::fs::write(&ca, pem).unwrap();
    let mut cfg = config(&hub.url(), &hub.shared.credential.lock().unwrap().clone());
    cfg.ca_cert = Some(ca);
    let report = run(&sb, &cfg).await;
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Fail, "{tls:?}");
    assert!(tls.detail.contains("not valid right now"), "{}", tls.detail);
    let f = fix(&report, "hub_tls");
    assert!(f.contains("renew") && f.contains("clock"), "{f}");
    assert_eq!(check(&report, "hub_auth").status, Status::Skip);
}

#[tokio::test]
async fn an_unknown_issuer_also_mentions_missing_intermediate_certificates() {
    let (acceptor, _pem) = self_signed();
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let report = run(&sb, &config(&hub.url(), "kac_node-1.secret-one")).await;
    let f = fix(&report, "hub_tls");
    assert!(
        f.contains("intermediate") && f.contains("full chain"),
        "{f}"
    );
}

#[tokio::test]
async fn a_server_that_never_answers_the_tls_handshake_hits_the_time_limit() {
    // Accepts the TCP connection and then says nothing.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let holder = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let sb = Sandbox::new();
    let cfg = config(
        &format!("https://127.0.0.1:{port}"),
        "kac_node-1.secret-one",
    );
    cfg.save(&sb.config_path()).unwrap();
    let mut opts = options(&sb, env(&sb));
    opts.timeout = Duration::from_secs(1);
    let started = std::time::Instant::now();
    let report = within(30, "doctor", doctor::run(&opts)).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(check(&report, "hub_tcp").status, Status::Ok);
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Fail, "{tls:?}");
    assert!(tls.detail.contains("longer than 1s"), "{}", tls.detail);
    assert!(fix(&report, "hub_tls").contains("--timeout 30"));
    assert_eq!(check(&report, "hub_auth").status, Status::Skip);
    holder.abort();
}

#[tokio::test]
async fn a_hub_url_with_a_path_prefix_is_used_for_the_connection() {
    // The fake hub only serves unprefixed paths, so this serves the connect
    // path under a prefix itself and answers 401: reaching it (instead of a
    // 404) proves the prefix is kept.
    use axum::http::StatusCode;
    let app = Router::new().route(
        "/keepnet/api/agent/v1/connect",
        axum::routing::get(|| async { StatusCode::UNAUTHORIZED }),
    );
    let (url, task) = serve(app).await;
    let sb = Sandbox::new();
    let report = run(
        &sb,
        &config(&format!("{url}/keepnet"), "kac_node-1.secret-one"),
    )
    .await;
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Fail, "{auth:?}");
    assert!(auth.detail.contains("rejected"), "{}", auth.detail);
    assert!(!auth.detail.contains("404"), "{}", auth.detail);
    task.abort();
}

#[tokio::test]
async fn an_unreadable_ca_file_names_the_path() {
    let (acceptor, _pem) = self_signed();
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let mut cfg = config(&hub.url(), "kac_node-1.secret-one");
    cfg.ca_cert = Some(sb.dir.path().join("missing-ca.pem"));
    let report = run(&sb, &cfg).await;
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Fail, "{tls:?}");
    assert!(tls.detail.contains("missing-ca.pem"), "{}", tls.detail);
    assert!(fix(&report, "hub_tls").contains("ca_cert"));
}

#[tokio::test]
async fn a_plain_http_loopback_hub_skips_tls_and_a_good_credential_passes() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let credential = hub.shared.credential.lock().unwrap().clone();
    let report = run(&sb, &config(&hub.url(), &credential)).await;
    let tls = check(&report, "hub_tls");
    assert_eq!(tls.status, Status::Skip, "{tls:?}");
    assert!(tls.detail.contains("plain http"), "{}", tls.detail);
    assert_eq!(check(&report, "hub_auth").status, Status::Ok);
    assert!(
        hub.accept_within(Duration::from_millis(500))
            .await
            .is_none()
    );
    assert!(!report.failed(), "{}", doctor::render_text(&report, false));
}

#[tokio::test]
async fn a_revoked_credential_points_at_a_new_join_token() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let cfg = config(&hub.url(), "kac_node-1.secret-one");
    hub.set_credential("kac_node-1.a-newer-secret");
    let report = run(&sb, &cfg).await;
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Fail, "{auth:?}");
    assert!(auth.detail.contains("rejected"), "{}", auth.detail);
    let f = fix(&report, "hub_auth");
    assert!(f.contains("Admin > Add a node"), "{f}");
    assert!(
        f.contains(&format!(
            "keepnet-agent --config '{}' join {} --token <token>",
            sb.config_path().display(),
            hub.url()
        )),
        "{f}"
    );
    assert!(report.failed());
}

#[tokio::test]
async fn http_answers_that_are_not_a_websocket_are_explained() {
    // A hub path that doesn't exist.
    let (url, task) = serve(Router::new()).await;
    let sb = Sandbox::new();
    let report = run(&sb, &config(&url, "kac_node-1.secret-one")).await;
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Fail, "{auth:?}");
    assert!(auth.detail.contains("404"), "{}", auth.detail);
    assert!(fix(&report, "hub_auth").contains("hub_url"));
    task.abort();

    // A redirect is reported, never followed.
    let app =
        Router::new().fallback(|| async { Redirect::temporary("https://elsewhere.example/") });
    let (url, task) = serve(app).await;
    let report = run(&sb, &config(&url, "kac_node-1.secret-one")).await;
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Fail, "{auth:?}");
    assert!(auth.detail.contains("redirect"), "{}", auth.detail);
    assert!(
        auth.detail.contains("https://elsewhere.example/"),
        "{}",
        auth.detail
    );
    task.abort();

    // 200 instead of an upgrade: a proxy that strips the Upgrade headers.
    let app = Router::new().fallback(|| async { "hello" });
    let (url, task) = serve(app).await;
    let report = run(&sb, &config(&url, "kac_node-1.secret-one")).await;
    let auth = check(&report, "hub_auth");
    assert_eq!(auth.status, Status::Fail, "{auth:?}");
    assert!(fix(&report, "hub_auth").contains("WebSocket"), "{auth:?}");
    assert!(fix(&report, "hub_auth").contains("docs/self-hosting.md"));
    task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn a_world_readable_config_fails_with_a_chmod_fix() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    let report = run(&sb, &cfg).await;
    assert_eq!(check(&report, "config_permissions").status, Status::Ok);

    let path = sb.config_path();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    let c = check(&report, "config_permissions");
    assert_eq!(c.status, Status::Fail, "{c:?}");
    let f = fix(&report, "config_permissions");
    assert!(f.contains("chmod 600") && f.contains("agent.toml"), "{f}");
    assert!(report.failed());
}

#[tokio::test]
async fn a_missing_config_fails_and_everything_after_it_is_skipped() {
    let sb = Sandbox::new();
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    let c = check(&report, "config");
    assert_eq!(c.status, Status::Fail, "{c:?}");
    let f = fix(&report, "config");
    assert!(
        f.contains("keepnet-agent") && f.contains("join <hub-url> --token <token>"),
        "{f}"
    );
    assert!(f.contains("Admin > Add a node"), "{f}");
    assert_eq!(check(&report, "config_permissions").status, Status::Skip);
    for id in [
        "read_only_paths",
        "hub_dns",
        "hub_tcp",
        "hub_tls",
        "hub_auth",
    ] {
        let c = check(&report, id);
        assert_eq!(c.status, Status::Skip, "{id}");
        assert!(c.detail.contains("no usable config"), "{id}: {}", c.detail);
    }
    assert!(report.failed());
}

#[tokio::test]
async fn an_invalid_config_fails_with_the_reason() {
    let sb = Sandbox::new();
    let mut cfg = config(&dead_url(), "kac_node-1.secret-one");
    cfg.save(&sb.config_path()).unwrap();
    cfg.node_name = "Bad Name".into();
    let text = toml_of(&cfg);
    std::fs::write(sb.config_path(), text).unwrap();
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    let c = check(&report, "config");
    assert_eq!(c.status, Status::Fail, "{c:?}");
    assert!(c.detail.contains("node_name"), "{}", c.detail);
    assert_eq!(check(&report, "hub_dns").status, Status::Skip);
}

fn toml_of(cfg: &AgentConfig) -> String {
    // The config's own writer, into a scratch file, read back as text.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("agent.toml");
    cfg.save(&p).unwrap();
    std::fs::read_to_string(p).unwrap()
}

#[tokio::test]
async fn running_as_an_administrator_is_a_warning() {
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    cfg.save(&sb.config_path()).unwrap();
    let mut e = env(&sb);
    e.is_elevated = true;
    let report = within(60, "doctor", doctor::run(&options(&sb, e))).await;
    let c = check(&report, "user");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail.contains("read and write everything"),
        "{}",
        c.detail
    );
    let f = fix(&report, "user");
    assert!(
        f.contains("ordinary user") && f.contains("--system --user"),
        "{f}"
    );

    let report = run(&sb, &cfg).await;
    let c = check(&report, "user");
    assert_eq!(c.status, Status::Ok);
    assert!(c.detail.contains("alice"), "{}", c.detail);
}

#[tokio::test]
async fn read_only_paths_must_exist() {
    let sb = Sandbox::new();
    let mut cfg = config(&dead_url(), "kac_node-1.secret-one");
    assert_eq!(
        check(&run(&sb, &cfg).await, "read_only_paths").status,
        Status::Ok
    );

    let present = sb.data();
    let missing = sb.dir.path().join("backups-typo");
    cfg.read_only_paths = vec![present.display().to_string(), missing.display().to_string()];
    let report = run(&sb, &cfg).await;
    let c = check(&report, "read_only_paths");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("backups-typo"), "{}", c.detail);
    assert!(
        !c.detail.contains(&present.display().to_string()),
        "{}",
        c.detail
    );
    assert!(fix(&report, "read_only_paths").contains("read_only_paths"));

    cfg.read_only_paths = vec![present.display().to_string()];
    let c = check(&run(&sb, &cfg).await, "read_only_paths").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
}

/// The value after `max_user_watches=` in a sysctl fix.
fn suggested(fix: &str) -> u64 {
    let rest = fix.split("max_user_watches=").nth(1).expect(fix);
    rest.split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// An index status with folder counts and these error messages.
fn index_with(watched: u64, unwatched: u64, errors: &[&str]) -> AgentIndexStatus {
    let mut idx = index_counts(watched, unwatched);
    idx.errors = errors.iter().map(|e| e.to_string()).collect();
    idx
}

async fn inotify_check(sb: &Sandbox, limit: u64, idx: AgentIndexStatus) -> Check {
    std::fs::write(&env(sb).inotify_limit_path, format!("{limit}\n")).unwrap();
    write_status(sb, &status_at(ConnState::Connected, Some(idx)));
    let report = within(60, "doctor", doctor::run(&options(sb, env(sb)))).await;
    check(&report, "inotify").clone()
}

const KERNEL_HIT: &str =
    "inotify watch limit reached (max_user_watches = 8192): 1500 folders use scheduled rescans";
const CAP_HIT: &str =
    "watch limit reached (max_watches = 65536): 1500 folders use scheduled rescans";

#[tokio::test]
async fn folders_that_do_not_fit_under_the_kernel_limit_get_a_sysctl_fix() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();

    // No error message, but 9500 folders can't fit under a limit of 8192.
    let c = inotify_check(&sb, 8192, index_counts(8000, 1500)).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("1500"), "{}", c.detail);
    let f = c.fix.unwrap();
    assert!(
        f.contains(
            "echo fs.inotify.max_user_watches=524288 | sudo tee /etc/sysctl.d/90-keepnet.conf \
             && sudo sysctl --system"
        ),
        "{f}"
    );
    assert!(
        !f.contains("max_watches"),
        "9500 folders fit the agent's own cap: {f}"
    );

    // A big tree: the suggestion grows, and the agent's own cap is mentioned.
    let c = inotify_check(&sb, 8192, index_counts(400_000, 300_000)).await;
    let f = c.fix.unwrap();
    assert!(suggested(&f) >= 1_048_576, "{f}");
    assert!(f.contains("`max_watches`") && f.contains("[index]"), "{f}");

    // Plenty of room: fine.
    let c = inotify_check(&sb, 1_048_576, index_counts(5000, 0)).await;
    assert_eq!(c.status, Status::Ok, "{c:?}");

    // Close to the limit warns before anything is lost.
    let c = inotify_check(&sb, 8192, index_counts(8000, 0)).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(suggested(&c.fix.unwrap()) > 8192);
}

#[tokio::test]
async fn when_the_kernel_limit_was_hit_the_fix_raises_it_and_never_lowers_or_repeats_it() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();

    let c = inotify_check(&sb, 8192, index_with(8000, 1500, &[KERNEL_HIT])).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("kernel"), "{}", c.detail);
    assert!(suggested(&c.fix.unwrap()) > 8192);

    // The limit is already 1048576 and few folders are involved: other
    // programs use the watches. The suggestion must still be higher.
    let c = inotify_check(&sb, 1_048_576, index_with(5000, 100, &[KERNEL_HIT])).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("other programs"), "{}", c.detail);
    let f = c.fix.unwrap();
    assert!(suggested(&f) > 1_048_576, "{f}");

    // Nothing left to raise: no sysctl command at all.
    let c = inotify_check(&sb, 4_194_304, index_with(5000, 100, &[KERNEL_HIT])).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    let f = c.fix.unwrap();
    assert!(!f.contains("sysctl"), "{f}");
    assert!(f.contains("roots"), "{f}");
}

#[tokio::test]
async fn when_the_agents_own_cap_was_hit_only_max_watches_is_advised() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    // The kernel limit is huge: raising it would change nothing.
    let c = inotify_check(&sb, 1_048_576, index_with(65_536, 1500, &[CAP_HIT])).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("max_watches"), "{}", c.detail);
    let f = c.fix.unwrap();
    assert!(f.contains("`max_watches`") && f.contains("[index]"), "{f}");
    assert!(
        !f.contains("sysctl") && !f.contains("max_user_watches"),
        "{f}"
    );
}

#[tokio::test]
async fn folders_without_a_watch_for_other_reasons_do_not_blame_the_kernel_limit() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    // 3 folders refused a watch (permissions, a network mount, ...) and the
    // limit has room for everything.
    let c = inotify_check(&sb, 1_048_576, index_counts(100, 3)).await;
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail.contains("3 of 103 folders have no live watch"),
        "{}",
        c.detail
    );
    let f = c.fix.unwrap();
    assert!(
        !f.contains("sysctl") && !f.contains("max_user_watches"),
        "{f}"
    );
    assert!(f.contains("index messages") || f.contains("log"), "{f}");
}

#[tokio::test]
async fn without_a_folder_count_the_limit_decides() {
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    cfg.save(&sb.config_path()).unwrap();
    let limit = env(&sb).inotify_limit_path;
    std::fs::write(&limit, "8192\n").unwrap();
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    let c = check(&report, "inotify");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(fix(&report, "inotify").contains("max_user_watches=524288"));

    std::fs::write(&limit, "524288\n").unwrap();
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    assert_eq!(check(&report, "inotify").status, Status::Ok);

    // In a container the limit is the host's.
    std::fs::write(&limit, "8192\n").unwrap();
    let mut e = env(&sb);
    e.in_container = true;
    let report = within(60, "doctor", doctor::run(&options(&sb, e))).await;
    assert!(fix(&report, "inotify").contains("host"));
}

#[tokio::test]
async fn the_running_agents_state_is_reported() {
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    cfg.save(&sb.config_path()).unwrap();
    let go = |sb: &Sandbox| {
        let opts = options(sb, env(sb));
        async move { within(60, "doctor", doctor::run(&opts)).await }
    };

    // No status file: it isn't running.
    let report = go(&sb).await;
    let c = check(&report, "agent_status");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail.contains("doesn't seem to be running"),
        "{}",
        c.detail
    );
    let f = fix(&report, "agent_status");
    assert!(
        f.contains("systemctl --user status keepnet-agent") && f.contains("keepnet-agent install"),
        "{f}"
    );

    write_status(&sb, &status_at(ConnState::Connected, None));
    let c = check(&go(&sb).await, "agent_status").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(c.detail.contains("connected for 1h 0m"), "{}", c.detail);

    let mut rejected = status_at(ConnState::Rejected, None);
    rejected.last_error = Some("HTTP 401".into());
    write_status(&sb, &rejected);
    let report = go(&sb).await;
    assert_eq!(check(&report, "agent_status").status, Status::Fail);
    assert!(fix(&report, "agent_status").contains("keepnet-agent"));
    assert!(fix(&report, "agent_status").contains("--token <token>"));
    assert!(report.failed());

    // Silent for too long: stopped or hung.
    let mut stale = status_at(ConnState::Connected, None);
    stale.updated_ms = NOW_MS - 3_600_000;
    write_status(&sb, &stale);
    let c = check(&go(&sb).await, "agent_status").clone();
    assert_eq!(c.status, Status::Warn, "{c:?}");

    // Index problems show up in the detail.
    let mut idx = index_counts(10, 0);
    idx.errors = vec!["inotify watch limit reached (max_user_watches = 8192)".into()];
    write_status(&sb, &status_at(ConnState::Connected, Some(idx)));
    let c = check(&go(&sb).await, "agent_status").clone();
    assert!(c.detail.contains("max_user_watches = 8192"), "{}", c.detail);

    // Containers get their own advice.
    std::fs::remove_file(status::status_path(&sb.config_path())).unwrap();
    let mut e = env(&sb);
    e.in_container = true;
    let report = within(60, "doctor", doctor::run(&options(&sb, e))).await;
    assert!(fix(&report, "agent_status").contains("container"));
}

#[tokio::test]
async fn a_stopped_agent_is_not_told_it_retries_by_itself() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    // The agent shut down on purpose a moment ago: the file is fresh.
    write_status(&sb, &status_at(ConnState::Stopped, None));
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    let c = check(&report, "agent_status");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("stopped"), "{}", c.detail);
    let f = fix(&report, "agent_status");
    assert!(!f.contains("retrying by itself"), "{f}");
    assert!(f.contains("systemctl --user status keepnet-agent"), "{f}");
}

#[cfg(unix)]
#[tokio::test]
async fn only_the_agents_own_folder_is_checked_for_privacy() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    let go = |path: &Path| {
        let mut opts = options(&sb, env(&sb));
        opts.config_path = path.to_path_buf();
        async move { within(60, "doctor", doctor::run(&opts)).await }
    };

    // A config in some other folder (say a home folder) with normal 0755
    // folder permissions: only the file matters.
    let other = sb.dir.path().join("home");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
    cfg.save(&other.join("agent.toml")).unwrap();
    let report = go(&other.join("agent.toml")).await;
    let c = check(&report, "config_permissions");
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(!c.detail.contains("folder"), "{}", c.detail);

    // In the agent's own `keepnet` folder the folder counts too.
    let own = sb.dir.path().join("keepnet");
    cfg.save(&own.join("agent.toml")).unwrap();
    assert_eq!(
        check(&go(&own.join("agent.toml")).await, "config_permissions").status,
        Status::Ok
    );
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
    let report = go(&own.join("agent.toml")).await;
    let c = check(&report, "config_permissions");
    assert_eq!(c.status, Status::Fail, "{c:?}");
    let f = fix(&report, "config_permissions");
    assert!(f.contains("chmod 700") && f.contains("keepnet"), "{f}");
}

/// A fake `/proc/<pid>/status` for the agent with this effective uid.
fn write_proc_status(sb: &Sandbox, pid: u32, name: &str, uid: u32) {
    let dir = sb.dir.path().join("proc").join(pid.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("status"),
        format!("Name:\t{name}\nState:\tS (sleeping)\nUid:\t1000\t{uid}\t{uid}\t{uid}\n"),
    )
    .unwrap();
}

#[tokio::test]
async fn the_user_check_judges_the_running_agent_when_it_can() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    // The status file's pid is 4242.
    write_status(&sb, &status_at(ConnState::Connected, None));
    let go = |elevated: bool| {
        let mut e = env(&sb);
        e.is_elevated = elevated;
        let opts = options(&sb, e);
        async move { within(60, "doctor", doctor::run(&opts)).await }
    };

    // The agent runs as root while doctor is an ordinary user: warn.
    write_proc_status(&sb, 4242, "keepnet-agent", 0);
    let report = go(false).await;
    let c = check(&report, "user");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail.contains("running agent (pid 4242)"),
        "{}",
        c.detail
    );
    assert!(c.detail.contains("root"), "{}", c.detail);
    assert!(fix(&report, "user").contains("ordinary user"));

    // The agent is an ordinary user while doctor runs elevated: fine.
    write_proc_status(&sb, 4242, "keepnet-agent", 10001);
    let c = check(&go(true).await, "user").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(c.detail.contains("uid 10001"), "{}", c.detail);

    // A pid that belongs to some other program (reused, or from another
    // container's namespace) says nothing about the agent: fall back to the
    // doctor process and say so.
    write_proc_status(&sb, 4242, "sshd", 0);
    let c = check(&go(true).await, "user").clone();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("doctor process"), "{}", c.detail);

    // No agent at all: the same fallback.
    std::fs::remove_file(status::status_path(&sb.config_path())).unwrap();
    let c = check(&go(false).await, "user").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(c.detail.contains("doctor process"), "{}", c.detail);
}

fn windows_user(elevated: bool, integrity: Option<&'static str>) -> ProcessUser {
    ProcessUser {
        qualified_name: r"NODE-A\alice".into(),
        elevated,
        integrity,
    }
}

fn medium_agent(pid: u32) -> Option<ProcessUser> {
    (pid == 4242).then(|| windows_user(false, Some("medium")))
}

fn elevated_agent(pid: u32) -> Option<ProcessUser> {
    (pid == 4242).then(|| windows_user(true, Some("high")))
}

fn system_agent(pid: u32) -> Option<ProcessUser> {
    (pid == 4242).then(|| ProcessUser {
        qualified_name: r"NT AUTHORITY\SYSTEM".into(),
        elevated: true,
        integrity: Some("system"),
    })
}

fn unreadable_agent(_pid: u32) -> Option<ProcessUser> {
    None
}

#[tokio::test]
async fn windows_judges_the_running_agent_not_the_doctor_process() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    write_status(&sb, &status_at(ConnState::Connected, None));
    let go = |elevated: bool, probe: fn(u32) -> Option<ProcessUser>| {
        let mut e = env(&sb);
        e.os = "windows";
        e.is_elevated = elevated;
        e.process_user = probe;
        let opts = options(&sb, e);
        async move { within(60, "doctor", doctor::run(&opts)).await }
    };

    // An ordinary agent, doctor run from an elevated shell: fine, and the
    // doctor's own elevation isn't mentioned.
    let report = go(true, medium_agent).await;
    let c = check(&report, "user");
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert_eq!(
        c.detail,
        r"the running agent (pid 4242) runs as NODE-A\alice, medium integrity (not elevated)"
    );
    assert!(!c.detail.contains("isn't running"), "{}", c.detail);

    // An elevated agent warns even when doctor itself is an ordinary process.
    let report = go(false, elevated_agent).await;
    let c = check(&report, "user");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail
            .contains(r"runs as NODE-A\alice, high integrity (elevated)")
            && c.detail.contains("read and write everything"),
        "{}",
        c.detail
    );
    assert!(
        fix(&report, "user").contains("non-elevated"),
        "{}",
        fix(&report, "user")
    );

    // A service under the system account.
    let c = check(&go(false, system_agent).await, "user").clone();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("system integrity"), "{}", c.detail);

    // Running, but not to be queried (another account, doctor not elevated):
    // can't tell, which must not read as "fine" (the agent may be elevated).
    for doctor_elevated in [false, true] {
        let c = check(&go(doctor_elevated, unreadable_agent).await, "user").clone();
        assert_eq!(c.status, Status::Skip, "{c:?}");
        assert!(
            c.detail.contains("can't tell")
                && c.detail.contains("pid 4242")
                && c.detail.contains("couldn't be queried")
                && c.detail.contains("elevated terminal"),
            "{}",
            c.detail
        );
        assert!(!c.detail.contains("isn't running"), "{}", c.detail);
    }

    // A status file the agent stopped updating (it crashed): not running,
    // whatever the stale file says.
    let mut stale = status_at(ConnState::Connected, None);
    stale.updated_ms = NOW_MS - 3_600_000;
    write_status(&sb, &stale);
    let c = check(&go(false, unreadable_agent).await, "user").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(
        c.detail.contains("doesn't seem to be running")
            && c.detail.contains("doctor process")
            && !c.detail.contains("couldn't be queried"),
        "{}",
        c.detail
    );
    // A live keepnet pid is still evidence, stale file or not.
    let c = check(&go(false, medium_agent).await, "user").clone();
    assert!(c.detail.contains("runs as NODE-A\\alice"), "{}", c.detail);

    // Only when it really isn't running is its user unknown for that reason.
    std::fs::remove_file(status::status_path(&sb.config_path())).unwrap();
    let c = check(&go(false, medium_agent).await, "user").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(c.detail.contains("agent isn't running"), "{}", c.detail);
    write_status(&sb, &status_at(ConnState::Stopped, None));
    let c = check(&go(false, medium_agent).await, "user").clone();
    assert!(c.detail.contains("agent isn't running"), "{}", c.detail);
}

#[tokio::test]
async fn macos_judges_the_running_agent_by_its_uid() {
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    write_status(&sb, &status_at(ConnState::Connected, None));
    let go = |elevated: bool, probe: fn(u32) -> Option<u32>| {
        let mut e = env(&sb);
        e.os = "macos";
        e.is_elevated = elevated;
        e.process_uid = probe;
        let opts = options(&sb, e);
        async move { within(60, "doctor", doctor::run(&opts)).await }
    };
    let c = check(&go(true, |pid| (pid == 4242).then_some(501)).await, "user").clone();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(
        c.detail
            .contains("running agent (pid 4242) runs as uid 501, an ordinary user"),
        "{}",
        c.detail
    );
    let c = check(&go(false, |pid| (pid == 4242).then_some(0)).await, "user").clone();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("runs as root"), "{}", c.detail);
    // Unreadable: not "isn't running".
    let c = check(&go(false, |_| None).await, "user").clone();
    assert!(c.detail.contains("couldn't be read"), "{}", c.detail);
    assert!(!c.detail.contains("isn't running"), "{}", c.detail);
}

#[tokio::test]
async fn a_linux_host_with_unreadable_folders_still_looks_good() {
    // The agent skips folders its user can't read and doesn't report them as
    // unwatched: no folder without a watch, no warning from the watch limit.
    let sb = Sandbox::new();
    config(&dead_url(), "kac_node-1.secret-one")
        .save(&sb.config_path())
        .unwrap();
    let mut idx = index_counts(1200, 0);
    idx.errors = vec!["3 folders couldn't be read (permission denied or I/O errors)".into()];
    write_status(&sb, &status_at(ConnState::Connected, Some(idx)));
    let report = within(60, "doctor", doctor::run(&options(&sb, env(&sb)))).await;
    let c = check(&report, "inotify");
    assert_eq!(c.status, Status::Ok, "{c:?}");
    let c = check(&report, "agent_status");
    assert_eq!(c.status, Status::Ok, "{c:?}");
}

#[tokio::test]
async fn macos_full_disk_access_follows_what_the_agent_recorded() {
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    cfg.save(&sb.config_path()).unwrap();
    let mut e = env(&sb);
    e.os = "macos";

    let mut st = status_at(ConnState::Connected, None);
    st.full_disk_access = Some(false);
    write_status(&sb, &st);
    let report = within(60, "doctor", doctor::run(&options(&sb, e.clone()))).await;
    let c = check(&report, "full_disk_access");
    assert_eq!(c.status, Status::Fail, "{c:?}");
    let f = fix(&report, "full_disk_access");
    assert!(f.contains("Privacy & Security > Full Disk Access"), "{f}");
    assert!(f.contains("/usr/local/bin/keepnet-agent"), "{f}");
    // The grant is picked up without a restart; the restart only speeds it up.
    assert!(f.contains("no restart needed"), "{f}");
    assert!(
        f.contains("launchctl kickstart -k gui/$(id -u)/keepnet.agent"),
        "{f}"
    );
    assert!(
        c.detail.contains("grant Full Disk Access") && c.detail.contains("without asking"),
        "{}",
        c.detail
    );
    // The Linux-only check is skipped there.
    assert_eq!(check(&report, "inotify").status, Status::Skip);

    st.full_disk_access = Some(true);
    write_status(&sb, &st);
    let report = within(60, "doctor", doctor::run(&options(&sb, e))).await;
    assert_eq!(check(&report, "full_disk_access").status, Status::Ok);
}

#[tokio::test]
async fn windows_wants_a_scheduled_task_or_a_service() {
    let sb = Sandbox::new();
    let cfg = config(&dead_url(), "kac_node-1.secret-one");
    cfg.save(&sb.config_path()).unwrap();
    let mut e = env(&sb);
    e.os = "windows";
    e.windows_startup = Some(vec![]);
    let report = within(60, "doctor", doctor::run(&options(&sb, e.clone()))).await;
    let c = check(&report, "windows_startup");
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert_eq!(fix(&report, "windows_startup"), "keepnet-agent install");
    assert!(fix(&report, "agent_status").contains("schtasks /Query /TN \"Keepnet Agent\""));

    e.windows_startup = Some(vec!["scheduled task".into()]);
    let report = within(60, "doctor", doctor::run(&options(&sb, e))).await;
    assert_eq!(check(&report, "windows_startup").status, Status::Ok);
}

#[tokio::test]
async fn the_report_serializes_and_renders_with_fix_lines() {
    let sb = Sandbox::new();
    let report = run(&sb, &config(&dead_url(), "kac_node-1.secret-one")).await;

    let json: serde_json::Value = serde_json::to_value(&report).unwrap();
    assert_eq!(json["agent_version"], keepnet_proto::VERSION);
    assert_eq!(json["config_path"], sb.config_path().display().to_string());
    let checks = json["checks"].as_array().unwrap();
    let by_id = |id: &str| checks.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!(by_id("config")["status"], "ok");
    assert_eq!(by_id("hub_tcp")["status"], "fail");
    assert_eq!(by_id("hub_tls")["status"], "skip");
    assert!(by_id("hub_tcp")["fix"].is_string());
    assert!(
        by_id("config").get("fix").is_none(),
        "no fix key when there is none"
    );

    let text = doctor::render_text(&report, false);
    assert!(text.contains("[ ok ] Agent config"), "{text}");
    assert!(text.contains("[FAIL] Hub connection"), "{text}");
    assert!(text.contains("[skip] Hub TLS certificate"), "{text}");
    assert!(text.contains("Fix: "), "{text}");
    assert!(text.contains("problem") && text.contains("found"), "{text}");
    assert!(!text.contains('\x1b'), "no color unless asked");
    assert!(doctor::render_text(&report, true).contains("\x1b[1;31m[FAIL]"));
}

#[test]
fn a_clean_report_says_so() {
    let report = Report {
        agent_version: "0.0.0".into(),
        config_path: "/x/agent.toml".into(),
        checks: vec![
            Check {
                id: "config".into(),
                title: "Agent config".into(),
                status: Status::Ok,
                detail: "fine".into(),
                fix: None,
            },
            Check {
                id: "inotify".into(),
                title: "File watch limit".into(),
                status: Status::Skip,
                detail: "skipped: only applies to Linux".into(),
                fix: None,
            },
        ],
    };
    assert!(!report.failed());
    let text = doctor::render_text(&report, false);
    assert!(text.contains("Everything looks good"), "{text}");
    assert!(!text.contains("Fix:"), "{text}");
}

#[test]
fn detect_describes_this_machine() {
    let e = DoctorEnv::detect();
    assert_eq!(e.os, std::env::consts::OS);
    assert!(e.now_ms > 1_700_000_000_000);
    let _: &Path = &e.inotify_limit_path;
}
