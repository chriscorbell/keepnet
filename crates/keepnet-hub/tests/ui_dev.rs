mod common;

use common::*;
use keepnet_proto::api::{SessionInfo, UploadProbeResponse};
use keepnet_proto::routes;
use reqwest::Method;
use reqwest::header::HeaderMap;

fn header(h: &HeaderMap, name: &str) -> String {
    h.get(name)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default()
}

fn ui_dir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("assets")).unwrap();
    std::fs::write(
        d.path().join("index.html"),
        "<!doctype html><title>app</title>",
    )
    .unwrap();
    std::fs::write(d.path().join("assets/app-abc123.js"), "console.log(1)").unwrap();
    std::fs::write(d.path().join("favicon.svg"), "<svg/>").unwrap();
    d
}

fn assert_ui_security_headers(h: &HeaderMap) {
    let csp = header(h, "content-security-policy");
    for part in [
        "default-src 'self'",
        "img-src 'self' data: blob:",
        "media-src 'self' blob:",
        "style-src 'self' 'unsafe-inline'",
        "connect-src 'self'",
        "frame-ancestors 'none'",
        "base-uri 'none'",
        "form-action 'self'",
    ] {
        assert!(csp.contains(part), "{part} in {csp}");
    }
    assert_eq!(header(h, "x-content-type-options"), "nosniff");
    assert_eq!(header(h, "referrer-policy"), "same-origin");
}

#[tokio::test]
async fn static_ui_with_spa_fallback() {
    let dir = ui_dir();
    let hub = Hub::start_with(|c| c.ui_dir = Some(dir.path().to_path_buf())).await;

    for path in ["/", "/n/node-a/some/folder", "/admin", "/index.html"] {
        let resp = hub.http.get(hub.url(path)).send().await.unwrap();
        assert_eq!(resp.status(), 200, "{path}");
        assert_eq!(
            header(resp.headers(), "cache-control"),
            "no-cache",
            "{path}"
        );
        assert_ui_security_headers(resp.headers());
        assert!(
            resp.text().await.unwrap().contains("<title>app</title>"),
            "{path}"
        );
    }

    let resp = hub
        .http
        .get(hub.url("/assets/app-abc123.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(resp.headers(), "cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert!(header(resp.headers(), "content-type").contains("javascript"));
    assert_ui_security_headers(resp.headers());

    // Other files are served but not cached forever.
    let resp = hub.http.get(hub.url("/favicon.svg")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(header(resp.headers(), "cache-control"), "no-cache");

    // A missing hashed asset is a 404, not the app shell.
    let resp = hub
        .http
        .get(hub.url("/assets/gone-123.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);

    // Paths that look like traversal never leave the UI folder.
    let (status, _) = raw_get(hub.hub.addr, "/../../etc/passwd").await;
    assert_ne!(status, 500);

    // API paths never fall through to the app shell.
    let resp = hub.http.get(hub.url("/api/v1/nope")).send().await.unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(error_code(resp).await.1, "not_found");
    let resp = hub
        .http
        .get(hub.url("/api/agent/v1/nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (404, "not_found".to_string()));
    // Writes to non-API paths are refused.
    let resp = hub.http.post(hub.url("/admin")).send().await.unwrap();
    assert_eq!(resp.status(), 405);
    hub.shutdown().await;
}

async fn raw_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out).to_string();
    (
        text.split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        text,
    )
}

#[tokio::test]
async fn placeholder_page_when_the_ui_is_not_built() {
    let empty = tempfile::tempdir().unwrap();
    // Run from a directory without ./web/dist so no UI is found.
    let hub = Hub::start_with(|c| c.ui_dir = None).await;
    if std::path::Path::new("web/dist/index.html").exists() {
        eprintln!("skipping: ./web/dist exists in the working directory");
        hub.shutdown().await;
        return;
    }
    let _ = empty;
    let resp = hub.http.get(hub.url("/")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_ui_security_headers(resp.headers());
    assert!(resp.text().await.unwrap().contains("web UI isn't built"));
    let resp = hub.http.get(hub.url("/n/x/y")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    hub.shutdown().await;
}

fn probe_body(parts: &[(&str, &[u8])]) -> reqwest::multipart::Form {
    let mut form = reqwest::multipart::Form::new();
    for (path, data) in parts {
        form = form.text("path", path.to_string()).part(
            "file",
            reqwest::multipart::Part::bytes(data.to_vec()).file_name("blob"),
        );
    }
    form
}

#[tokio::test]
async fn dev_upload_probe_is_dev_mode_only() {
    // Off by default: 404, even for a signed-in user.
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let resp = hub
        .req(Method::POST, routes::DEV_UPLOAD_PROBE, Some(&cookie))
        .multipart(probe_body(&[("a.txt", b"x")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    let info: SessionInfo = hub
        .get(routes::SESSION, &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(!info.dev_mode);
    hub.shutdown().await;

    let hub = Hub::start_with(|c| c.dev_mode = true).await;
    let cookie = hub.setup_owner().await;
    let info: SessionInfo = hub
        .get(routes::SESSION, &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(info.dev_mode);

    // Same guards as every other mutation: CSRF, then a session.
    let resp = hub
        .http
        .post(hub.url(routes::DEV_UPLOAD_PROBE))
        .header("cookie", &cookie)
        .multipart(probe_body(&[("a.txt", b"x")]))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (403, "csrf_required".to_string()));
    let resp = hub
        .req(Method::POST, routes::DEV_UPLOAD_PROBE, None)
        .multipart(probe_body(&[("a.txt", b"x")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Pairs come back in order with their sizes; nesting is preserved.
    let big = vec![7u8; 5 * 1024 * 1024];
    let resp = hub
        .req(Method::POST, routes::DEV_UPLOAD_PROBE, Some(&cookie))
        .multipart(probe_body(&[
            ("photos/2024/a.jpg", b"jpeg bytes"),
            ("photos/b.txt", b""),
            ("deep/er/and/deeper/\u{fc}ber.bin", &big),
            ("top.txt", b"1"),
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let out: UploadProbeResponse = resp.json().await.unwrap();
    let got: Vec<_> = out
        .files
        .iter()
        .map(|f| (f.relative_path.as_str(), f.size))
        .collect();
    assert_eq!(
        got,
        [
            ("photos/2024/a.jpg", 10),
            ("photos/b.txt", 0),
            ("deep/er/and/deeper/\u{fc}ber.bin", big.len() as u64),
            ("top.txt", 1),
        ]
    );
    // Garbage bodies are 400s, not 500s.
    let resp = hub
        .req(Method::POST, routes::DEV_UPLOAD_PROBE, Some(&cookie))
        .header("content-type", "text/plain")
        .body("nope")
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_client_error());
    hub.shutdown().await;
}
