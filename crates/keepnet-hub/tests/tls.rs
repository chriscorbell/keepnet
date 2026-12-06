//! The hub's own HTTPS: serving, login cookies, WebSocket upgrades, the real
//! agent over TLS, certificate reload (API, SIGHUP) and `keepnet-hub
//! healthcheck`. Every wait has a time limit.

mod common;

use common::{HTTP_TIMEOUT, PASSWORD, join_within, within};
use keepnet_agent::JoinOptions;
use keepnet_hub::config::TlsConfig;
use keepnet_hub::{Config, RunningHub, start};
use keepnet_proto::api::{CreateJoinTokenRequest, JoinTokenResponse, NodeList};
use keepnet_proto::routes;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde_json::json;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------- helpers

fn write_pems(dir: &Path, names: &[&str]) -> (TlsConfig, String) {
    let ck =
        rcgen::generate_simple_self_signed(names.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .unwrap();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    std::fs::write(&cert, ck.cert.pem()).unwrap();
    std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
    (TlsConfig { cert, key }, ck.cert.pem())
}

fn der_of(pem: &str) -> CertificateDer<'static> {
    use rustls::pki_types::pem::PemObject;
    CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
}

/// A client config that trusts exactly `pems`.
fn client_config(pems: &[&str]) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    for pem in pems {
        roots.add(der_of(pem)).unwrap();
    }
    ClientConfig::builder_with_provider(keepnet_hub::tls::ring_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

fn https_client(pems: &[&str]) -> reqwest::Client {
    https_client_from(pems, None)
}

/// Like [`https_client`], with the connection's source address pinned.
fn https_client_from(pems: &[&str], local: Option<std::net::IpAddr>) -> reqwest::Client {
    reqwest::Client::builder()
        .tls_backend_preconfigured(client_config(pems))
        .local_address(local)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_TIMEOUT)
        .no_proxy()
        .build()
        .unwrap()
}

struct TlsHub {
    hub: RunningHub,
    addr: SocketAddr,
    paths: TlsConfig,
    ca_pem: String,
    http: reqwest::Client,
    dir: tempfile::TempDir,
}

impl TlsHub {
    async fn start() -> TlsHub {
        let dir = tempfile::tempdir().unwrap();
        let (paths, ca_pem) = write_pems(dir.path(), &["localhost", "127.0.0.1"]);
        let data = dir.path().join("data");
        let mut config = Config::for_tests(&data);
        config.public_url = "https://hub.example.lan".into();
        config.tls = Some(paths.clone());
        let hub = within(30, "the TLS hub to start", start(config))
            .await
            .expect("hub starts");
        let addr = hub.addr;
        let http = https_client(&[&ca_pem]);
        TlsHub {
            hub,
            addr,
            paths,
            ca_pem,
            http,
            dir,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://{}{}", self.addr, path)
    }

    async fn shutdown(self) {
        within(30, "the hub to shut down", self.hub.shutdown()).await;
    }
}

/// Connects with TLS, trusting `pems`, and returns the stream.
async fn tls_connect(
    addr: SocketAddr,
    pems: &[&str],
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let mut config = client_config(pems);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    within(10, "the TLS connection", async {
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        connector
            .connect(ServerName::IpAddress(addr.ip().into()), tcp)
            .await
    })
    .await
    .expect("TLS handshake")
}

fn peer_cert(
    stream: &tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
) -> CertificateDer<'static> {
    stream.get_ref().1.peer_certificates().unwrap()[0].clone()
}

/// One keep-alive GET on an open stream; returns the status code.
async fn get_status(
    stream: &mut tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
    path: &str,
) -> u16 {
    within(10, "a keep-alive request", async {
        stream
            .write_all(
                format!(
                    "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            assert_eq!(stream.read(&mut byte).await.unwrap(), 1, "closed early");
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let len: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().unwrap())
            })
            .expect("a content-length response");
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).await.unwrap();
        status
    })
    .await
}

fn csrf(b: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    b.header(routes::CSRF_HEADER, routes::CSRF_HEADER_VALUE)
}

/// All `Set-Cookie` values for the session cookie, joined for matching.
fn session_set_cookie(resp: &reqwest::Response) -> String {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{}=", routes::SESSION_COOKIE)))
        .expect("a session cookie")
        .to_string()
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

// ------------------------------------------------------------------ serving

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serves_https_and_refuses_plain_http() {
    let h = TlsHub::start().await;

    let resp = within(
        15,
        "the session request",
        h.http.get(h.url(routes::SESSION)).send(),
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.version(), reqwest::Version::HTTP_11);

    // The negotiated protocol is http/1.1 even when the client offers h2.
    let stream = tls_connect(h.addr, &[&h.ca_pem]).await;
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));

    // Plain http to the TLS port gets no HTTP answer.
    let res = within(
        15,
        "the plain http request to fail",
        common::client()
            .get(format!("http://{}{}", h.addr, routes::SESSION))
            .send(),
    )
    .await;
    assert!(res.is_err(), "plain http must not work: {res:?}");

    // A client that trusts a different CA is refused.
    let other_dir = tempfile::tempdir().unwrap();
    let (_, other_pem) = write_pems(other_dir.path(), &["localhost", "127.0.0.1"]);
    let wrong = https_client(&[&other_pem]);
    assert!(wrong.get(h.url(routes::SESSION)).send().await.is_err());

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_handshake_does_not_block_other_clients() {
    let h = TlsHub::start().await;
    // Connect and say nothing: the handshake task waits, the accept loop doesn't.
    let _idle: Vec<_> =
        futures_util::future::join_all((0..5).map(|_| tokio::net::TcpStream::connect(h.addr)))
            .await;
    // And one that sends garbage.
    let mut junk = tokio::net::TcpStream::connect(h.addr).await.unwrap();
    junk.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();

    let resp = within(
        10,
        "a request past stalled handshakes",
        h.http.get(h.url(routes::SESSION)).send(),
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_and_login_over_https_set_secure_cookies() {
    let h = TlsHub::start().await;

    let resp = csrf(h.http.post(h.url(routes::SETUP)))
        .json(&json!({"username": "owner", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "setup");
    let setup_cookie = session_set_cookie(&resp);

    let resp = csrf(h.http.post(h.url(routes::LOGIN)))
        .json(&json!({"username": "owner", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login");
    for cookie in [setup_cookie, session_set_cookie(&resp)] {
        let lower = cookie.to_ascii_lowercase();
        for attr in ["secure", "httponly", "samesite=strict"] {
            assert!(
                lower.split(';').map(str::trim).any(|a| a == attr),
                "missing {attr} in {cookie}"
            );
        }
    }

    h.shutdown().await;
}

/// The client's real address (connect info) must reach the handlers over TLS.
/// Failed logins are throttled per client address and per username; with
/// distinct usernames only the address can be what the throttle keys on. If
/// the address were lost, every client would share one "unknown" bucket and
/// the second client below would be throttled too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_throttling_sees_each_clients_own_address_over_tls() {
    // Linux (and the CI runners' loopback) accepts any 127.x.y.z locally.
    let a = std::net::IpAddr::from([127, 0, 0, 1]);
    let b = std::net::IpAddr::from([127, 0, 0, 2]);
    let h = TlsHub::start().await;
    let setup = csrf(h.http.post(h.url(routes::SETUP)))
        .json(&json!({"username": "owner", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), 200, "setup");

    let from_a = https_client_from(&[&h.ca_pem], Some(a));
    let from_b = https_client_from(&[&h.ca_pem], Some(b));
    let fail = |client: &reqwest::Client, user: String| {
        let req = csrf(client.post(h.url(routes::LOGIN)))
            .json(&json!({"username": user, "password": "wrong wrong wrong"}));
        async move { req.send().await.unwrap().status().as_u16() }
    };

    // Client A fails with a different username each time, until throttled.
    let mut codes = Vec::new();
    for i in 0..8 {
        codes.push(fail(&from_a, format!("a-user-{i}")).await);
    }
    assert!(
        codes.contains(&429),
        "failed logins weren't throttled over TLS: {codes:?}"
    );
    assert_eq!(
        fail(&from_a, "a-fresh-user".into()).await,
        429,
        "client A is still throttled under a new username"
    );

    // Client B, a different address, is untouched.
    assert_eq!(
        fail(&from_b, "b-user".into()).await,
        401,
        "client B was throttled for client A's failures: its address was lost"
    );
    h.shutdown().await;
}

/// Certificates and keys in the two older private-key encodings, PKCS#1
/// (RSA) and SEC1 (EC), serve a real TLS handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pkcs1_and_sec1_keys_serve_https() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tls");
    for (cert, key) in [
        ("rsa-pkcs1.crt", "rsa-pkcs1.key"),
        ("ec-sec1.crt", "ec-sec1.key"),
    ] {
        let paths = TlsConfig {
            cert: fixtures.join(cert),
            key: fixtures.join(key),
        };
        let pem = std::fs::read_to_string(&paths.cert).unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut config = Config::for_tests(data.path());
        config.public_url = "https://hub.example.lan".into();
        config.tls = Some(paths);
        let hub = within(30, "the hub to start", start(config))
            .await
            .unwrap_or_else(|e| panic!("{key}: {e:#}"));

        let conn = tls_connect(hub.addr, &[&pem]).await;
        assert_eq!(peer_cert(&conn), der_of(&pem), "{cert}");
        let resp = https_client(&[&pem])
            .get(format!("https://{}{}", hub.addr, routes::SESSION))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{key}: {e:#}"));
        assert_eq!(resp.status(), 200, "{key}");
        within(30, "the hub to shut down", hub.shutdown()).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_upgrade_works_over_tls() {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let h = TlsHub::start().await;
    let connector = tokio_tungstenite::Connector::Rustls(Arc::new(client_config(&[&h.ca_pem])));
    let res = within(
        15,
        "the WebSocket attempt",
        tokio_tungstenite::connect_async_tls_with_config(
            format!("wss://{}{}", h.addr, routes::AGENT_CONNECT),
            None,
            false,
            Some(connector),
        ),
    )
    .await;
    // Past TLS and HTTP/1.1, the hub refuses the upgrade: no credential.
    match res {
        Err(WsError::Http(resp)) => assert_eq!(resp.status(), 401),
        other => panic!("expected a 401 from the upgrade, got {other:?}"),
    }
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_real_agent_joins_and_connects_over_tls() {
    let h = TlsHub::start().await;
    let resp = csrf(h.http.post(h.url(routes::SETUP)))
        .json(&json!({"username": "owner", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let cookie = format!(
        "{}={}",
        routes::SESSION_COOKIE,
        session_set_cookie(&resp)
            .split(';')
            .next()
            .unwrap()
            .split_once('=')
            .unwrap()
            .1
    );
    let token: JoinTokenResponse = csrf(h.http.post(h.url(routes::ADMIN_JOIN_TOKENS)))
        .header("cookie", &cookie)
        .json(&CreateJoinTokenRequest {
            node_name: Some("node-a".into()),
            reenroll_node_id: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // The agent pins the generated certificate as its CA.
    let ca_file = h.dir.path().join("ca.pem");
    std::fs::write(&ca_file, &h.ca_pem).unwrap();
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("agent.toml");
    let hub_url = format!("https://{}", h.addr);
    let joined = within(
        30,
        "the agent to join over TLS",
        keepnet_agent::join(
            &hub_url,
            &token.token,
            &config,
            JoinOptions {
                allow_insecure_http: false,
                ca_cert: Some(ca_file),
            },
        ),
    )
    .await
    .expect("agent joins");
    assert_eq!(joined.node_name, "node-a");

    // Never let a test agent index this machine's disk.
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[index]\nroots = [{:?}]\n",
        work.path().to_str().unwrap()
    ));
    std::fs::write(&config, text).unwrap();

    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        let config = config.clone();
        async move { keepnet_agent::run(&config, shutdown).await }
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let list: NodeList = h
            .http
            .get(h.url(routes::NODES))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if list.nodes.iter().any(|n| n.name == "node-a" && n.online) {
            break;
        }
        assert!(Instant::now() < deadline, "the agent never came online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    shutdown.cancel();
    join_within(15, "the agent to stop", task).await;
    h.shutdown().await;
}

// ------------------------------------------------------------------- reload

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_serves_the_new_certificate_and_keeps_open_connections() {
    let h = TlsHub::start().await;
    let old_der = der_of(&h.ca_pem);

    // A keep-alive connection opened before the reload.
    let mut old_conn = tls_connect(h.addr, &[&h.ca_pem]).await;
    assert_eq!(peer_cert(&old_conn), old_der);
    assert_eq!(get_status(&mut old_conn, routes::SESSION).await, 200);

    // Replace the files with a different certificate and key, then reload.
    let (_, new_pem) = write_pems(h.dir.path(), &["localhost", "127.0.0.1"]);
    assert_ne!(der_of(&new_pem), old_der);
    assert!(h.hub.reload_tls().expect("reload succeeds"));

    // New connections get the new certificate; the old pin no longer works.
    let new_conn = tls_connect(h.addr, &[&new_pem]).await;
    assert_eq!(peer_cert(&new_conn), der_of(&new_pem));
    assert!(
        h.http.get(h.url(routes::SESSION)).send().await.is_err(),
        "the old pin must fail against the new certificate"
    );
    let fresh = https_client(&[&new_pem]);
    assert_eq!(
        fresh
            .get(h.url(routes::SESSION))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // The connection from before the reload still works.
    assert_eq!(peer_cert(&old_conn), old_der);
    assert_eq!(get_status(&mut old_conn, routes::SESSION).await, 200);

    // A broken replacement: the reload fails and the new certificate stays.
    std::fs::write(
        &h.paths.key,
        "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
    )
    .unwrap();
    let err = h.hub.reload_tls().unwrap_err();
    assert!(format!("{err:#}").contains("key.pem"), "{err:#}");
    std::fs::write(&h.paths.cert, "").unwrap();
    let err = h.hub.reload_tls().unwrap_err();
    assert!(format!("{err:#}").contains("cert.pem"), "{err:#}");
    let still = tls_connect(h.addr, &[&new_pem]).await;
    assert_eq!(peer_cert(&still), der_of(&new_pem));

    // A certificate with somebody else's key is refused too.
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let (a, _) = write_pems(one.path(), &["localhost"]);
    let (b, _) = write_pems(two.path(), &["localhost"]);
    std::fs::copy(&a.cert, &h.paths.cert).unwrap();
    std::fs::copy(&b.key, &h.paths.key).unwrap();
    let err = h.hub.reload_tls().unwrap_err();
    assert!(format!("{err:#}").contains("doesn't match"), "{err:#}");
    let still = tls_connect(h.addr, &[&new_pem]).await;
    assert_eq!(peer_cert(&still), der_of(&new_pem));

    h.shutdown().await;
}

#[tokio::test]
async fn reload_without_tls_is_a_no_op() {
    let data = tempfile::tempdir().unwrap();
    let hub = start(Config::for_tests(data.path())).await.unwrap();
    assert!(!hub.reload_tls().unwrap());
    within(30, "the hub to shut down", hub.shutdown()).await;
}

// ------------------------------------------------------------ start() errors

#[tokio::test]
async fn bad_tls_settings_fail_startup_with_a_clear_message() {
    let dir = tempfile::tempdir().unwrap();
    let (good, _) = write_pems(dir.path(), &["localhost"]);
    let try_start = |tls: Option<TlsConfig>, url: &str| {
        let mut config = Config::for_tests(dir.path().join("data"));
        config.public_url = url.to_string();
        config.tls = tls;
        async move {
            format!(
                "{:#}",
                within(30, "start to fail", start(config))
                    .await
                    .err()
                    .expect("start fails")
            )
        }
    };

    let e = try_start(Some(good.clone()), "http://127.0.0.1:7340").await;
    assert!(e.contains("https://") && e.contains("public_url"), "{e}");

    let missing = TlsConfig {
        cert: dir.path().join("nope.pem"),
        key: good.key.clone(),
    };
    let e = try_start(Some(missing), "https://hub.example.lan").await;
    assert!(e.contains("nope.pem"), "{e}");

    let missing_key = TlsConfig {
        cert: good.cert.clone(),
        key: dir.path().join("nokey.pem"),
    };
    let e = try_start(Some(missing_key), "https://hub.example.lan").await;
    assert!(e.contains("nokey.pem"), "{e}");

    let swapped = TlsConfig {
        cert: good.key.clone(),
        key: good.cert.clone(),
    };
    let e = try_start(Some(swapped), "https://hub.example.lan").await;
    assert!(e.contains("no PEM certificates"), "{e}");

    let empty_key = dir.path().join("empty-key.pem");
    std::fs::write(&empty_key, "").unwrap();
    let e = try_start(
        Some(TlsConfig {
            cert: good.cert.clone(),
            key: empty_key,
        }),
        "https://hub.example.lan",
    )
    .await;
    assert!(
        e.contains("empty-key.pem") && e.contains("no PEM private key"),
        "{e}"
    );

    let other_dir = tempfile::tempdir().unwrap();
    let (other, _) = write_pems(other_dir.path(), &["localhost"]);
    let e = try_start(
        Some(TlsConfig {
            cert: good.cert.clone(),
            key: other.key,
        }),
        "https://hub.example.lan",
    )
    .await;
    assert!(e.contains("doesn't match"), "{e}");
}

// -------------------------------------------------------------- healthcheck

/// Runs `keepnet-hub <args>` with only the given environment; returns
/// (exit code, stderr).
async fn run_hub(args: &[&str], env: &[(&str, String)]) -> (i32, String) {
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_keepnet-hub"));
    cmd.args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = within(30, "the hub binary to finish", cmd.output())
        .await
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn env_for(addr: SocketAddr, tls: Option<&TlsConfig>, dir: &Path) -> Vec<(&'static str, String)> {
    let mut env = vec![
        ("KEEPNET_LISTEN", addr.to_string()),
        ("KEEPNET_DATA_DIR", dir.join("data").display().to_string()),
        (
            "KEEPNET_PUBLIC_URL",
            if tls.is_some() {
                "https://hub.example.lan".to_string()
            } else {
                "http://127.0.0.1:7340".to_string()
            },
        ),
    ];
    if let Some(t) = tls {
        env.push(("KEEPNET_TLS_CERT", t.cert.display().to_string()));
        env.push(("KEEPNET_TLS_KEY", t.key.display().to_string()));
    }
    env
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn healthcheck_against_tls_plain_and_dead_hubs() {
    // A TLS hub.
    let h = TlsHub::start().await;
    let env = env_for(h.addr, Some(&h.paths), h.dir.path());
    let (code, err) = run_hub(&["healthcheck"], &env).await;
    assert_eq!(code, 0, "healthcheck against the TLS hub: {err}");

    // The same address probed as plain http (no [tls] in the env): unhealthy.
    let env_plain = env_for(h.addr, None, h.dir.path());
    let (code, err) = run_hub(&["healthcheck"], &env_plain).await;
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("unhealthy"), "{err}");
    h.shutdown().await;

    // A plain-http hub.
    let data = tempfile::tempdir().unwrap();
    let hub = start(Config::for_tests(data.path())).await.unwrap();
    let env = env_for(hub.addr, None, data.path());
    let (code, err) = run_hub(&["healthcheck"], &env).await;
    assert_eq!(code, 0, "healthcheck against the plain hub: {err}");
    within(30, "the hub to shut down", hub.shutdown()).await;

    // Nothing listening. A socket that is bound but never listens keeps the
    // port reserved, so no parallel test can pick it up (reusing the hub's
    // freed port was flaky) and connecting is refused.
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let dead = reserved.local_addr().unwrap();
    let env = env_for(dead, None, data.path());
    let (code, err) = run_hub(&["healthcheck"], &env).await;
    drop(reserved);
    assert_eq!(code, 1);
    assert!(
        err.contains("unhealthy") && err.contains("connect"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn healthcheck_reports_a_bad_status_and_junk() {
    use tokio::net::TcpListener;
    let dir = tempfile::tempdir().unwrap();
    for (reply, expect) in [
        (
            &b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n"[..],
            "503",
        ),
        (&b"SSH-2.0-nope\r\n"[..], "not an HTTP response"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(reply).await;
                let _ = s.shutdown().await;
            }
        });
        let (code, err) = run_hub(&["healthcheck"], &env_for(addr, None, dir.path())).await;
        assert_eq!(code, 1, "{err}");
        assert!(err.contains(expect), "{expect}: {err}");
        join_within(10, "the stub server", server).await;
    }
}

#[tokio::test]
async fn healthcheck_rejects_a_bad_config() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = env_for(
        SocketAddr::from(([127, 0, 0, 1], free_port())),
        None,
        dir.path(),
    );
    env.push(("KEEPNET_TLS_CERT", "/etc/nowhere/cert.pem".into()));
    let (code, err) = run_hub(&["healthcheck"], &env).await;
    assert_ne!(code, 0);
    assert!(err.contains("KEEPNET_TLS_KEY"), "{err}");
}

// ------------------------------------------------------------------- SIGHUP

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sighup_reloads_the_certificate_of_the_running_binary() {
    let dir = tempfile::tempdir().unwrap();
    let (paths, old_pem) = write_pems(dir.path(), &["localhost", "127.0.0.1"]);
    let addr = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let env = env_for(addr, Some(&paths), dir.path());
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_keepnet-hub"));
    cmd.arg("serve")
        .env_clear()
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().unwrap();
    let pid = child.id().unwrap() as i32;

    async {
        // Wait until it answers over TLS.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (code, _) = run_hub(&["healthcheck"], &env).await;
            if code == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "the hub never became healthy");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let first = tls_connect(addr, &[&old_pem]).await;
        assert_eq!(peer_cert(&first), der_of(&old_pem));

        let (_, new_pem) = write_pems(dir.path(), &["localhost", "127.0.0.1"]);
        // SAFETY: signalling our own child process.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let conn = tls_connect(addr, &[&old_pem, &new_pem]).await;
            if peer_cert(&conn) == der_of(&new_pem) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "SIGHUP never swapped the certificate"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Still serving after the reload.
        assert_eq!(run_hub(&["healthcheck"], &env).await.0, 0);

        // A broken pair: the signal is survived and the new cert stays.
        std::fs::write(&paths.key, "junk").unwrap();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let conn = tls_connect(addr, &[&new_pem]).await;
        assert_eq!(peer_cert(&conn), der_of(&new_pem));
    }
    .await;

    // SIGTERM: a clean stop.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let status = within(20, "the hub to exit on SIGTERM", child.wait())
        .await
        .unwrap();
    assert!(status.success(), "{status:?}");
}
