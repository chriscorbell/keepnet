//! The agent never follows redirects: a 307/308 to plain http must not
//! re-send the join token (or the credential) anywhere.

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::any;
use keepnet_agent::JoinOptions;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn join_does_not_follow_redirects() {
    // The "attacker": counts any request that reaches it.
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let sink = Router::new().fallback(any(move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }));
    let sink_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sink_addr = sink_listener.local_addr().unwrap();
    let sink_task = tokio::spawn(async move { axum::serve(sink_listener, sink).await.unwrap() });

    // The hub: answers every request with a redirect to the sink.
    let location = format!("http://{sink_addr}/steal");
    let hub = Router::new().fallback(any(move || {
        let location = location.clone();
        async move {
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, location)],
            )
                .into_response()
        }
    }));
    let hub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub_listener.local_addr().unwrap();
    let hub_task = tokio::spawn(async move { axum::serve(hub_listener, hub).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("agent.toml");
    let err = keepnet_agent::join(
        &format!("http://{hub_addr}"),
        "kjt_secret-token",
        &config,
        JoinOptions {
            allow_insecure_http: true,
            ca_cert: None,
        },
    )
    .await
    .unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("redirect"), "{text}");
    assert!(text.contains("307"), "{text}");
    assert!(!config.exists());
    assert_eq!(hits.load(Ordering::SeqCst), 0, "the redirect was followed");

    hub_task.abort();
    sink_task.abort();
}
