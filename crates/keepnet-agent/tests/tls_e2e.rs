//! The agent over real TLS: https join and wss connect against a fake hub
//! with a self-signed certificate that the agent is told to trust.

mod support;

use keepnet_agent::{AgentConfig, JoinOptions};
use std::time::Duration;
use support::{FakeHub, JOIN_TOKEN, Sandbox, self_signed};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn pinned_ca_makes_https_and_wss_work() {
    let (acceptor, pem) = self_signed();
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let ca = sb.dir.path().join("hub-ca.pem");
    std::fs::write(&ca, pem).unwrap();
    assert!(hub.url().starts_with("https://127.0.0.1:"));

    // Without the CA the certificate is rejected: verification is never off.
    let err = keepnet_agent::join(
        &hub.url(),
        JOIN_TOKEN,
        &sb.config_path(),
        JoinOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(!sb.config_path().exists(), "{err:#}");

    let opts = JoinOptions {
        allow_insecure_http: false,
        ca_cert: Some(ca.clone()),
    };
    keepnet_agent::join(&hub.url(), JOIN_TOKEN, &sb.config_path(), opts)
        .await
        .expect("join over TLS with the pinned CA");
    let cfg = AgentConfig::load(&sb.config_path()).unwrap();
    assert_eq!(cfg.ca_cert.as_deref(), Some(ca.as_path()));

    let shutdown = CancellationToken::new();
    let path = sb.config_path();
    let token = shutdown.clone();
    let task = tokio::spawn(async move { keepnet_agent::run(&path, token).await });
    let mut conn = hub.accept().await;

    // The control channel works, and so does an HTTPS upload.
    let file = sb.data().join("f.txt");
    std::fs::write(&file, b"over tls").unwrap();
    let wire = keepnet_agent::paths::native_to_wire(
        keepnet_agent::paths::Flavor::CURRENT,
        file.to_str().unwrap(),
    )
    .unwrap();
    let (_, got) = conn.read_range(&wire, 0, None).await.unwrap();
    assert_eq!(got.bytes, b"over tls");

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn untrusted_certificates_never_connect() {
    let (acceptor, pem) = self_signed();
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    // Write a config by hand that trusts nothing extra.
    let cfg = AgentConfig {
        hub_url: hub.url(),
        node_id: "node-1".into(),
        node_name: "node-a".into(),
        credential: hub.shared.credential.lock().unwrap().clone(),
        allow_insecure_http: false,
        ca_cert: None,
        read_only_paths: vec![],
        trash_roots: vec![],
        trash_roots_only: false,
        start_path: None,
        places: Vec::new(),
        default_places: true,
        index: Default::default(),
    };
    cfg.save(&sb.config_path()).unwrap();
    let shutdown = CancellationToken::new();
    let path = sb.config_path();
    let token = shutdown.clone();
    let task = tokio::spawn(async move { keepnet_agent::run(&path, token).await });
    assert!(
        hub.accept_within(Duration::from_millis(1500))
            .await
            .is_none(),
        "the agent connected to a hub with an untrusted certificate"
    );
    shutdown.cancel();
    task.await.unwrap().unwrap();
    drop(pem);
}
