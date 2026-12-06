//! Browsing, download (Range relay) and zip streaming, against a fake agent.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::*;
use keepnet_proto::agent::AgentRequest;
use keepnet_proto::api::{ListResponse, NodeList, StatResponse};
use keepnet_proto::{EntryKind, ErrorCode};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Method;
use std::io::{Cursor, Read};
use std::path::Path;

const BIG_LEN: usize = 3 * 1024 * 1024 + 123;

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + i / 251) % 256) as u8).collect()
}

fn enc(path: &str) -> String {
    path.split('/')
        .map(|s| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn build_tree(root: &Path) {
    let w = |p: &str, data: &[u8]| {
        let full = root.join(p);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, data).unwrap();
    };
    w("hello.txt", b"hello world\n");
    w("big.bin", &pattern(BIG_LEN));
    w("docs/readme.md", b"# readme\n");
    w("docs/hello.txt", b"docs hello\n");
    w("docs/sub/deep.txt", b"deep file");
    w("docs/sub/empty.txt", b"");
    std::fs::create_dir_all(root.join("docs/empty")).unwrap();
    w("page.html", b"<script>alert(1)</script>");
    w(
        "pic.svg",
        b"<svg xmlns='http://www.w3.org/2000/svg'><script>1</script></svg>",
    );
    w("\u{fc}n\u{ef} c\u{f4}de.txt", b"unicode name");
    w("denied.bin", b"secret");
    w("video.mp4", &pattern(5000));
}

struct Env {
    hub: Hub,
    cookie: String,
    agent: FakeAgent,
    _root: tempfile::TempDir,
}

async fn env_with(opts: FakeOpts) -> Env {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();
    build_tree(root.path());
    let agent = FakeAgent::connect(&hub, &joined.credential, root.path(), opts).await;
    eventually(5, "agent online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    Env {
        hub,
        cookie,
        agent,
        _root: root,
    }
}

async fn env() -> Env {
    env_with(FakeOpts::default()).await
}

impl Env {
    async fn get(&self, path: &str) -> reqwest::Response {
        self.hub.get(path, &self.cookie).await
    }

    fn raw_url(path: &str) -> String {
        format!(
            "/api/v1/nodes/node-a/raw/{}",
            enc(path.trim_start_matches('/'))
        )
    }

    async fn raw(&self, path: &str, range: Option<&str>) -> reqwest::Response {
        let mut b = self
            .hub
            .req(Method::GET, &Self::raw_url(path), Some(&self.cookie));
        if let Some(r) = range {
            b = b.header("range", r);
        }
        b.send().await.unwrap()
    }

    async fn zip(&self, query: &str) -> reqwest::Response {
        self.get(&format!("/api/v1/nodes/node-a/zip?{query}")).await
    }
}

/// A bare HTTP/1.1 GET that sends the path exactly as given.
async fn raw_http_get(addr: std::net::SocketAddr, path: &str, cookie: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

fn h(resp: &reqwest::Response, name: &str) -> String {
    resp.headers()
        .get(name)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default()
}

#[tokio::test]
async fn offline_and_unknown_nodes() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;

    let resp = hub.get("/api/v1/nodes/ghost/list?path=/", &cookie).await;
    assert_eq!(error_code(resp).await, (404, "node_not_found".to_string()));
    for path in [
        "/api/v1/nodes/node-a/list?path=/",
        "/api/v1/nodes/node-a/stat?path=/x",
        "/api/v1/nodes/node-a/raw/x",
        "/api/v1/nodes/node-a/zip?path=/x",
    ] {
        let resp = hub.get(path, &cookie).await;
        assert_eq!(
            error_code(resp).await,
            (503, "node_offline".to_string()),
            "{path}"
        );
    }
    let list: NodeList = hub
        .get("/api/v1/nodes", &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(!list.nodes[0].online);

    // Online, then dropped without a goodbye.
    let root = tempfile::tempdir().unwrap();
    let agent =
        FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default()).await;
    eventually(5, "online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    let list: NodeList = hub
        .get("/api/v1/nodes", &cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(list.nodes[0].online);
    agent.kill();
    eventually(5, "offline", || {
        !hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    let resp = hub.get("/api/v1/nodes/node-a/list?path=/", &cookie).await;
    assert_eq!(resp.status(), 503);
    hub.shutdown().await;
}

#[tokio::test]
async fn handshake_rules() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let joined = hub.enroll(&cookie, Some("node-a")).await;
    let root = tempfile::tempdir().unwrap();

    // Bad credentials fail the upgrade itself.
    assert!(
        FakeAgent::try_connect(&hub, "kac_nope.nope", root.path(), FakeOpts::default())
            .await
            .is_err()
    );
    let forged = format!("kac_{}.forged", joined.node_id);
    assert!(
        FakeAgent::try_connect(&hub, &forged, root.path(), FakeOpts::default())
            .await
            .is_err()
    );

    // A protocol the hub doesn't speak: goodbye, then close 4002.
    let opts = FakeOpts {
        protocol_version: 99,
        ..FakeOpts::default()
    };
    let Err(rejected) = FakeAgent::try_connect(&hub, &joined.credential, root.path(), opts)
        .await
        .unwrap()
    else {
        panic!("expected a rejection")
    };
    assert_eq!(
        rejected.close_code,
        Some(keepnet_proto::agent::CLOSE_INCOMPATIBLE)
    );
    assert_eq!(rejected.goodbye.unwrap().code, ErrorCode::Unsupported);
    assert!(!hub.hub.state().agents.is_online(&joined.node_id));

    // A second connection replaces the first, which is closed with 4003.
    let first =
        FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default()).await;
    eventually(5, "first online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    let second =
        FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default()).await;
    assert_eq!(
        first.closed(5).await,
        Some(keepnet_proto::agent::CLOSE_REPLACED)
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        hub.hub.state().agents.is_online(&joined.node_id),
        "the newer connection stays registered"
    );
    let resp = hub.get("/api/v1/nodes/node-a/list?path=/", &cookie).await;
    assert_eq!(resp.status(), 200);
    assert!(
        second
            .requests()
            .iter()
            .any(|r| matches!(r, AgentRequest::ListDir { .. }))
    );

    // An agent that advertises no capabilities is never sent file operations.
    drop(second);
    eventually(5, "offline", || {
        !hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    let opts = FakeOpts {
        capabilities: vec![],
        ..FakeOpts::default()
    };
    let _bare = FakeAgent::connect(&hub, &joined.credential, root.path(), opts).await;
    eventually(5, "bare online", || {
        hub.hub.state().agents.is_online(&joined.node_id)
    })
    .await;
    let resp = hub.get("/api/v1/nodes/node-a/list?path=/", &cookie).await;
    assert_eq!(error_code(resp).await, (501, "unsupported".to_string()));
    hub.shutdown().await;
}

#[tokio::test]
async fn list_and_stat() {
    let e = env_with(FakeOpts {
        chunk_size: 700,
        ..FakeOpts::default()
    })
    .await;

    let list: ListResponse = e
        .get("/api/v1/nodes/node-a/list?path=/")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(list.node, "node-a");
    assert_eq!(list.path, "/");
    assert!(!list.cached);
    let mut names: Vec<_> = list.entries.iter().map(|x| x.name.clone()).collect();
    names.sort();
    assert!(names.contains(&"hello.txt".to_string()) && names.contains(&"docs".to_string()));
    let docs = list.entries.iter().find(|x| x.name == "docs").unwrap();
    assert_eq!(docs.kind, EntryKind::Dir);
    assert_eq!(docs.path, "/docs");

    // No path means the root; odd slashes are normalized in the answer.
    let list: ListResponse = e
        .get("/api/v1/nodes/node-a/list")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(list.path, "/");
    let list: ListResponse = e
        .get("/api/v1/nodes/node-a/list?path=//docs//sub/")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(list.path, "/docs/sub");
    assert_eq!(list.entries.len(), 2);

    // An empty folder is one empty chunk.
    let list: ListResponse = e
        .get("/api/v1/nodes/node-a/list?path=/docs/empty")
        .await
        .json()
        .await
        .unwrap();
    assert!(list.entries.is_empty());

    // Errors: bad paths, missing paths, files listed as folders.
    for (url, expect) in [
        (
            "/api/v1/nodes/node-a/list?path=relative",
            (400, "invalid_request"),
        ),
        (
            "/api/v1/nodes/node-a/list?path=/a/../b",
            (400, "invalid_request"),
        ),
        (
            "/api/v1/nodes/node-a/list?path=/missing",
            (404, "not_found"),
        ),
        (
            "/api/v1/nodes/node-a/list?path=/hello.txt",
            (400, "not_a_directory"),
        ),
        (
            "/api/v1/nodes/node-a/stat?path=/missing",
            (404, "not_found"),
        ),
    ] {
        let got = error_code(e.get(url).await).await;
        assert_eq!(got, (expect.0, expect.1.to_string()), "{url}");
    }

    let stat: StatResponse = e
        .get("/api/v1/nodes/node-a/stat?path=/hello.txt")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(stat.node, "node-a");
    assert_eq!(stat.entry.size, 12);
    assert_eq!(stat.entry.kind, EntryKind::File);
    assert!(stat.entry.mtime_ms.is_some());
    let stat: StatResponse = e
        .get("/api/v1/nodes/node-a/stat?path=/docs")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(stat.entry.kind, EntryKind::Dir);

    e.hub.shutdown().await;
}

#[tokio::test]
async fn big_listings_arrive_in_chunks_and_json_is_compressed() {
    let e = env_with(FakeOpts {
        chunk_size: 700,
        ..FakeOpts::default()
    })
    .await;
    let many = e._root.path().join("many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..5000 {
        std::fs::write(many.join(format!("file-{i:05}.txt")), b"x").unwrap();
    }
    let resp = e
        .hub
        .req(
            Method::GET,
            "/api/v1/nodes/node-a/list?path=/many",
            Some(&e.cookie),
        )
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(h(&resp, "content-encoding"), "gzip");
    let body = resp.bytes().await.unwrap();
    let mut json = String::new();
    flate2_free_gunzip(&body, &mut json);
    let list: ListResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(list.entries.len(), 5000);
    let mut names: Vec<_> = list.entries.iter().map(|x| x.name.as_str()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 5000, "no duplicates or gaps across chunks");

    // Raw bytes are never compressed.
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/hello.txt"), Some(&e.cookie))
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(h(&resp, "content-encoding"), "");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"hello world\n");
    e.hub.shutdown().await;
}

/// Gunzips with the `zip` crate's deflate backend (no extra dependency).
fn flate2_free_gunzip(gz: &[u8], out: &mut String) {
    // gzip = 10-byte header, deflate stream, 8-byte trailer (no extra fields
    // from tower-http). Wrap the deflate payload in a one-entry zip archive
    // so the zip crate can inflate it.
    assert_eq!(&gz[..3], &[0x1f, 0x8b, 8]);
    assert_eq!(gz[3], 0, "no optional gzip header fields");
    let deflate = &gz[10..gz.len() - 8];
    let isize = u32::from_le_bytes(gz[gz.len() - 4..].try_into().unwrap());
    let crc = u32::from_le_bytes(gz[gz.len() - 8..gz.len() - 4].try_into().unwrap());
    let name = b"x";
    let mut z = Vec::new();
    z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    z.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&crc.to_le_bytes());
    z.extend_from_slice(&(deflate.len() as u32).to_le_bytes());
    z.extend_from_slice(&isize.to_le_bytes());
    z.extend_from_slice(&1u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(name);
    z.extend_from_slice(deflate);
    let cd_off = z.len() as u32;
    z.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&crc.to_le_bytes());
    z.extend_from_slice(&(deflate.len() as u32).to_le_bytes());
    z.extend_from_slice(&isize.to_le_bytes());
    z.extend_from_slice(&1u16.to_le_bytes());
    z.extend_from_slice(&[0; 14]);
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(name);
    let cd_len = z.len() as u32 - cd_off;
    z.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    z.extend_from_slice(&cd_len.to_le_bytes());
    z.extend_from_slice(&cd_off.to_le_bytes());
    z.extend_from_slice(&[0, 0]);
    let mut archive = zip::ZipArchive::new(Cursor::new(z)).unwrap();
    archive.by_index(0).unwrap().read_to_string(out).unwrap();
}

#[tokio::test]
async fn raw_download_headers_and_safety() {
    let e = env().await;

    let resp = e.raw("/hello.txt", None).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(h(&resp, "accept-ranges"), "bytes");
    assert_eq!(h(&resp, "content-length"), "12");
    assert_eq!(h(&resp, "content-type"), "text/plain");
    assert_eq!(h(&resp, "cache-control"), "private, no-cache");
    assert_eq!(h(&resp, "x-content-type-options"), "nosniff");
    let csp = h(&resp, "content-security-policy");
    assert!(csp.starts_with("sandbox; default-src 'none'"), "{csp}");
    assert!(
        csp.contains("img-src 'self' data: blob:") && csp.contains("media-src 'self' blob:"),
        "{csp}"
    );
    assert!(h(&resp, "etag").starts_with("W/\""));
    assert!(h(&resp, "last-modified").ends_with("GMT"));
    let cd = h(&resp, "content-disposition");
    assert!(
        cd.starts_with("inline; filename=\"hello.txt\"; filename*=UTF-8''hello.txt"),
        "{cd}"
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"hello world\n");

    let resp = e
        .get(&format!("{}?download=1", Env::raw_url("/hello.txt")))
        .await;
    assert!(h(&resp, "content-disposition").starts_with("attachment; "));

    // Unicode names: ASCII fallback plus RFC 6266 filename*.
    let resp = e
        .get(&format!(
            "{}?download=1",
            Env::raw_url("/\u{fc}n\u{ef} c\u{f4}de.txt")
        ))
        .await;
    assert_eq!(resp.status(), 200);
    let cd = h(&resp, "content-disposition");
    assert!(cd.contains("filename=\"_n_ c_de.txt\""), "{cd}");
    assert!(
        cd.contains("filename*=UTF-8''%C3%BCn%C3%AF%20c%C3%B4de.txt"),
        "{cd}"
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"unicode name");

    // Types that can run script are always attachments, with the sandbox CSP.
    for path in ["/page.html", "/pic.svg"] {
        let resp = e.raw(path, None).await;
        assert!(
            h(&resp, "content-disposition").starts_with("attachment; "),
            "{path}"
        );
        assert!(
            h(&resp, "content-security-policy").starts_with("sandbox;"),
            "{path}"
        );
        assert_eq!(h(&resp, "x-content-type-options"), "nosniff");
    }

    // Errors.
    assert_eq!(
        error_code(e.raw("/docs", None).await).await,
        (400, "is_a_directory".to_string())
    );
    assert_eq!(
        error_code(e.raw("/nope.txt", None).await).await,
        (404, "not_found".to_string())
    );
    // `..` segments: HTTP clients normalize them away, so speak raw HTTP.
    for p in [
        "/api/v1/nodes/node-a/raw/%2e%2e/etc/passwd",
        "/api/v1/nodes/node-a/raw/a/../b",
    ] {
        let (status, body) = raw_http_get(e.hub.hub.addr, p, &e.cookie).await;
        assert_eq!(status, 400, "{p}: {body}");
        assert!(body.contains("invalid_request"), "{body}");
    }
    assert_eq!(
        error_code(e.raw("/denied.bin", None).await).await,
        (403, "permission_denied".to_string())
    );
    e.hub.shutdown().await;
}

#[tokio::test]
async fn raw_range_requests() {
    let e = env().await;
    let big = pattern(BIG_LEN);
    let size = BIG_LEN;

    // No range: everything.
    let resp = e.raw("/big.bin", None).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(h(&resp, "content-length"), size.to_string());
    assert_eq!(resp.bytes().await.unwrap().as_ref(), big.as_slice());

    // bytes=0-
    let resp = e.raw("/big.bin", Some("bytes=0-")).await;
    assert_eq!(resp.status(), 206);
    assert_eq!(
        h(&resp, "content-range"),
        format!("bytes 0-{}/{size}", size - 1)
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), big.as_slice());

    // Middle.
    let resp = e.raw("/big.bin", Some("bytes=1000-1999")).await;
    assert_eq!(resp.status(), 206);
    assert_eq!(h(&resp, "content-range"), format!("bytes 1000-1999/{size}"));
    assert_eq!(h(&resp, "content-length"), "1000");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), &big[1000..2000]);

    // Open-ended from the middle.
    let resp = e.raw("/big.bin", Some("bytes=2097152-")).await;
    assert_eq!(resp.status(), 206);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), &big[2_097_152..]);

    // Suffix.
    let resp = e.raw("/big.bin", Some("bytes=-500")).await;
    assert_eq!(resp.status(), 206);
    assert_eq!(
        h(&resp, "content-range"),
        format!("bytes {}-{}/{size}", size - 500, size - 1)
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), &big[size - 500..]);

    // Last byte, and an end past EOF is clamped.
    let resp = e
        .raw(
            "/big.bin",
            Some(&format!("bytes={}-{}", size - 1, size - 1)),
        )
        .await;
    assert_eq!(resp.status(), 206);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), &big[size - 1..]);
    let resp = e
        .raw(
            "/big.bin",
            Some(&format!("bytes={}-{}", size - 10, size + 1000)),
        )
        .await;
    assert_eq!(resp.status(), 206);
    assert_eq!(
        h(&resp, "content-range"),
        format!("bytes {}-{}/{size}", size - 10, size - 1)
    );

    // Unsatisfiable.
    for r in [
        format!("bytes={size}-"),
        format!("bytes={}-{}", size + 5, size + 9),
        "bytes=-0".to_string(),
    ] {
        let resp = e.raw("/big.bin", Some(&r)).await;
        assert_eq!(resp.status(), 416, "{r}");
        assert_eq!(h(&resp, "content-range"), format!("bytes */{size}"));
        assert_eq!(error_code(resp).await.1, "range_not_satisfiable");
    }

    // Multiple ranges and garbage fall back to the whole file.
    for r in ["bytes=0-1,5-9", "bytes=abc", "items=0-4"] {
        let resp = e.raw("/big.bin", Some(r)).await;
        assert_eq!(resp.status(), 200, "{r}");
        assert_eq!(resp.bytes().await.unwrap().len(), size);
    }

    // Many independent seeks (what a video player does).
    let video = pattern(5000);
    let mut at = 7usize;
    for _ in 0..60 {
        at = (at * 1103 + 12345) % 4900;
        let resp = e
            .raw("/video.mp4", Some(&format!("bytes={at}-{}", at + 99)))
            .await;
        assert_eq!(resp.status(), 206);
        assert_eq!(
            resp.bytes().await.unwrap().as_ref(),
            &video[at..at + 100],
            "seek to {at}"
        );
    }
    // ...and a burst in parallel.
    let url = Env::raw_url("/big.bin");
    let tasks: Vec<_> = (0..16usize)
        .map(|i| {
            let (hub_url, cookie, url) = (e.hub.url(&url), e.cookie.clone(), url.clone());
            let client = client();
            let start = i * 150_000;
            let expect = big[start..start + 4096].to_vec();
            tokio::spawn(async move {
                let _ = url;
                let resp = client
                    .get(hub_url)
                    .header("cookie", cookie)
                    .header("range", format!("bytes={start}-{}", start + 4095))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status(), 206);
                assert_eq!(resp.bytes().await.unwrap().as_ref(), expect.as_slice());
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }

    // An empty file has nothing to range over.
    let resp = e.raw("/docs/sub/empty.txt", None).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().len(), 0);
    let resp = e.raw("/docs/sub/empty.txt", Some("bytes=0-")).await;
    assert_eq!(resp.status(), 416);
    e.hub.shutdown().await;
}

#[tokio::test]
async fn raw_head_and_conditional_requests_do_not_read() {
    let e = env().await;
    let reads_before = e.agent.read_requests();

    let resp = e
        .hub
        .req(Method::HEAD, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(h(&resp, "content-length"), BIG_LEN.to_string());
    assert_eq!(h(&resp, "accept-ranges"), "bytes");
    let etag = h(&resp, "etag");
    let last_modified = h(&resp, "last-modified");
    assert!(resp.bytes().await.unwrap().is_empty());

    let resp = e
        .hub
        .req(Method::HEAD, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .header("range", "bytes=10-19")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 206);
    assert_eq!(h(&resp, "content-length"), "10");
    assert_eq!(h(&resp, "content-range"), format!("bytes 10-19/{BIG_LEN}"));

    // If-None-Match / If-Modified-Since: 304 with validators, no body.
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);
    assert_eq!(h(&resp, "etag"), etag);
    assert!(resp.bytes().await.unwrap().is_empty());
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .header("if-none-match", "\"something-else\"")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    drop(resp);
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/hello.txt"), Some(&e.cookie))
        .header(
            "if-modified-since",
            &last_modified.replace(&last_modified, "Fri, 01 Jan 2100 00:00:00 GMT"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);

    // If-Range: only the date validator honors the range (our ETags are weak,
    // which If-Range may not match); anything else resends everything.
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .header("range", "bytes=0-9")
        .header("if-range", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "a weak ETag cannot validate a range");
    drop(resp);
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .header("range", "bytes=0-9")
        .header("if-range", "W/\"stale\"")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().len(), BIG_LEN);
    let resp = e
        .hub
        .req(Method::GET, &Env::raw_url("/big.bin"), Some(&e.cookie))
        .header("range", "bytes=0-9")
        .header("if-range", &last_modified)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 206, "a date validator works too");
    drop(resp);

    // Only the four real reads reached the agent (the 200 with a different
    // If-None-Match, the weak-ETag and stale If-Range 200s, one date If-Range
    // 206); HEAD and the 304s never did.
    let reads = e.agent.read_requests() - reads_before;
    assert_eq!(reads, 4, "reads: {:?}", e.agent.requests());
    e.hub.shutdown().await;
}

#[tokio::test]
async fn dropping_a_download_cancels_the_read() {
    let e = env_with(FakeOpts {
        slow_ms: Some(40),
        ..FakeOpts::default()
    })
    .await;
    let mut resp = e.raw("/big.bin", None).await;
    assert_eq!(resp.status(), 200);
    let first = resp.chunk().await.unwrap().unwrap();
    assert!(!first.is_empty());
    drop(resp);

    eventually(10, "cancel reaches the agent", || {
        !e.agent.shared.cancels.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(e.hub.hub.state().transfers.pending_count(), 0);
    // The hub is still healthy afterwards.
    assert_eq!(e.raw("/hello.txt", None).await.status(), 200);
    e.hub.shutdown().await;
}

fn read_zip(bytes: Vec<u8>) -> Vec<(String, Vec<u8>)> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).expect("a valid zip");
    let mut out = Vec::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).unwrap();
        let mut data = Vec::new();
        f.read_to_end(&mut data).unwrap();
        out.push((f.name().unwrap().to_string(), data));
    }
    out
}

fn have_unzip() -> bool {
    std::process::Command::new("unzip")
        .arg("-v")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn unzip_test(bytes: &[u8]) {
    if !have_unzip() {
        eprintln!("unzip not installed; skipping `unzip -t`");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.zip");
    std::fs::write(&p, bytes).unwrap();
    let out = std::process::Command::new("unzip")
        .arg("-t")
        .arg(&p)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "unzip -t failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn zip_of_a_folder_with_nested_and_empty_folders() {
    let e = env().await;
    let resp = e.zip("path=/docs").await;
    assert_eq!(resp.status(), 200);
    assert_eq!(h(&resp, "content-type"), "application/zip");
    assert!(h(&resp, "content-disposition").starts_with("attachment; filename=\"docs.zip\""));
    assert_eq!(h(&resp, "content-length"), "", "streamed: no length");
    assert_eq!(h(&resp, "content-encoding"), "");
    let bytes = resp.bytes().await.unwrap().to_vec();
    unzip_test(&bytes);
    let entries = read_zip(bytes);
    let mut names: Vec<_> = entries.iter().map(|(n, _)| n.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "docs/empty/",
            "docs/hello.txt",
            "docs/readme.md",
            "docs/sub/deep.txt",
            "docs/sub/empty.txt",
        ]
    );
    let get = |n: &str| {
        entries
            .iter()
            .find(|(name, _)| name == n)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(get("docs/sub/deep.txt"), b"deep file");
    assert_eq!(get("docs/readme.md"), b"# readme\n");
    assert!(get("docs/sub/empty.txt").is_empty());
    assert!(get("docs/empty/").is_empty());
    e.hub.shutdown().await;
}

#[tokio::test]
async fn zip_of_a_selection_names_and_large_files() {
    let e = env().await;
    // Two selections with the same name; one folder; one big file.
    let resp = e
        .zip("path=/hello.txt&path=/docs/hello.txt&path=/docs/sub&path=/big.bin&name=my%20stuff")
        .await;
    assert_eq!(resp.status(), 200);
    let cd = h(&resp, "content-disposition");
    assert!(cd.contains("filename=\"my stuff.zip\""), "{cd}");
    let bytes = resp.bytes().await.unwrap().to_vec();
    unzip_test(&bytes);
    let entries = read_zip(bytes);
    let names: Vec<_> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "hello.txt",
            "hello (2).txt",
            "sub/deep.txt",
            "sub/empty.txt",
            "big.bin"
        ]
    );
    assert_eq!(entries[0].1, b"hello world\n");
    assert_eq!(entries[1].1, b"docs hello\n");
    assert_eq!(
        entries[4].1,
        pattern(BIG_LEN),
        "a multi-MiB file survives intact"
    );

    // Default archive names.
    let resp = e.zip("path=/hello.txt&path=/docs").await;
    assert!(h(&resp, "content-disposition").contains("filename=\"node-a-files.zip\""));
    drop(resp);
    // A single empty folder becomes a directory entry.
    let entries = read_zip(
        e.zip("path=/docs/empty")
            .await
            .bytes()
            .await
            .unwrap()
            .to_vec(),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "empty/");

    // Bad selections fail with proper statuses before any bytes are sent.
    assert_eq!(
        error_code(e.zip("").await).await,
        (400, "invalid_request".to_string())
    );
    assert_eq!(
        error_code(e.zip("path=/missing").await).await,
        (404, "not_found".to_string())
    );
    assert_eq!(
        error_code(e.zip("path=/hello.txt&path=/missing").await)
            .await
            .0,
        404
    );
    assert_eq!(
        error_code(e.zip("path=relative").await).await,
        (400, "invalid_request".to_string())
    );
    e.hub.shutdown().await;
}

#[tokio::test]
async fn zip_lists_unreadable_files_and_skips_symlinked_folders() {
    let e = env().await;
    let docs = e._root.path().join("docs");
    std::fs::write(docs.join("denied.bin"), b"nope").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(docs.join("sub"), docs.join("link-to-sub")).unwrap();

    let entries = read_zip(e.zip("path=/docs").await.bytes().await.unwrap().to_vec());
    let names: Vec<_> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert!(!names.contains(&"docs/denied.bin"));
    assert!(names.contains(&"docs/sub/deep.txt"));
    assert!(
        !names.iter().any(|n| n.starts_with("docs/link-to-sub")),
        "symlinked folders are not followed: {names:?}"
    );
    let (name, text) = entries.last().unwrap();
    assert_eq!(name, "KEEPNET-ERRORS.txt");
    let text = String::from_utf8(text.clone()).unwrap();
    assert!(text.contains("/docs/denied.bin"), "{text}");
    assert!(text.contains("permission denied"), "{text}");
    e.hub.shutdown().await;
}

#[tokio::test]
async fn dropping_a_zip_download_cancels_the_read() {
    let e = env_with(FakeOpts {
        slow_ms: Some(40),
        ..FakeOpts::default()
    })
    .await;
    let mut resp = e.zip("path=/big.bin").await;
    assert_eq!(resp.status(), 200);
    let first = resp.chunk().await.unwrap().unwrap();
    assert!(!first.is_empty());
    drop(resp);
    eventually(10, "cancel reaches the agent", || {
        !e.agent.shared.cancels.lock().unwrap().is_empty()
    })
    .await;
    eventually(5, "transfer slot cleared", || {
        e.hub.hub.state().transfers.pending_count() == 0
    })
    .await;
    assert_eq!(
        e.raw("/hello.txt", None).await.status(),
        200,
        "hub still serves"
    );
    e.hub.shutdown().await;
}

#[tokio::test]
async fn zip_head_does_not_start_a_stream() {
    let e = env().await;
    let resp = e
        .hub
        .req(
            Method::HEAD,
            "/api/v1/nodes/node-a/zip?path=/docs",
            Some(&e.cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(h(&resp, "content-type"), "application/zip");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(e.agent.read_requests(), 0);
    assert!(
        !e.agent
            .requests()
            .iter()
            .any(|r| matches!(r, AgentRequest::ListDir { .. })),
        "no walking for HEAD"
    );
    e.hub.shutdown().await;
}

#[tokio::test]
async fn transfer_endpoint_checks_credentials_and_ownership() {
    use keepnet_hub::agents::transfers::TRANSFER_WAIT;
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let b = hub.enroll(&cookie, Some("node-b")).await;
    let url = |id: &str| hub.url(&format!("/api/agent/v1/transfers/{id}"));

    // No or bad credentials: 401.
    let resp = hub
        .http
        .post(url("whatever"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let resp = hub
        .http
        .post(url("whatever"))
        .bearer_auth("kac_x.y")
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    // A browser session is not an agent credential.
    let resp = hub
        .http
        .post(url("whatever"))
        .header("cookie", &cookie)
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    // Unknown transfer: 410.
    let resp = hub
        .http
        .post(url("nothing"))
        .bearer_auth(&a.credential)
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 410);

    // Someone else's transfer: 403, and it stays claimable by its owner.
    let (id, waiter) = hub.hub.state().transfers.expect(&a.node_id);
    let resp = hub
        .http
        .post(url(&id))
        .bearer_auth(&b.credential)
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let owner = {
        let client = hub.http.clone();
        let (u, cred) = (url(&id), a.credential.clone());
        tokio::spawn(async move {
            client
                .post(u)
                .bearer_auth(cred)
                .body("payload")
                .send()
                .await
                .unwrap()
                .status()
        })
    };
    let delivery = waiter.wait(TRANSFER_WAIT).await.unwrap();
    // The POST is still waiting until the body is consumed.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!owner.is_finished());
    let bytes = axum_body_bytes(delivery.body).await;
    assert_eq!(bytes, b"payload");
    delivery.done.send(()).unwrap();
    assert_eq!(owner.await.unwrap(), 204);

    // A waiter that gives up leaves later POSTs with 410.
    let (id, waiter) = hub.hub.state().transfers.expect(&a.node_id);
    drop(waiter);
    let resp = hub
        .http
        .post(url(&id))
        .bearer_auth(&a.credential)
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 410);

    // A consumer that drops the delivery makes the POST fail with 410.
    let (id, waiter) = hub.hub.state().transfers.expect(&a.node_id);
    let post = {
        let client = hub.http.clone();
        let (u, cred) = (url(&id), a.credential.clone());
        tokio::spawn(async move {
            client
                .post(u)
                .bearer_auth(cred)
                .body("x")
                .send()
                .await
                .unwrap()
                .status()
        })
    };
    drop(waiter.wait(TRANSFER_WAIT).await.unwrap());
    assert_eq!(post.await.unwrap(), 410);
    hub.shutdown().await;
}

async fn axum_body_bytes(body: axum::body::Body) -> Vec<u8> {
    axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

// ---- review fixes ----

#[tokio::test]
async fn completed_downloads_report_success_to_the_agent() {
    let e = env().await;
    let big = pattern(BIG_LEN);
    let resp = e.raw("/big.bin", None).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), big.as_slice());
    let resp = e.raw("/big.bin", Some("bytes=1000-99999")).await;
    assert_eq!(resp.status(), 206);
    assert_eq!(resp.bytes().await.unwrap().len(), 99_000);
    let resp = e.raw("/hello.txt", Some("bytes=0-4")).await;
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"hello");

    eventually(5, "agent POSTs finish", || {
        e.agent.shared.transfer_statuses.lock().unwrap().len() == 3
    })
    .await;
    assert_eq!(
        *e.agent.shared.transfer_statuses.lock().unwrap(),
        [204, 204, 204],
        "every completed transfer is acknowledged, none is gone"
    );
    // Give a stray cancel time to show up before asserting there is none.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        e.agent.shared.cancels.lock().unwrap().is_empty(),
        "no Cancel for a finished download"
    );
    e.hub.shutdown().await;
}

#[tokio::test]
async fn losing_the_agent_mid_download_ends_the_body() {
    let e = env_with(FakeOpts {
        slow_ms: Some(40),
        ..FakeOpts::default()
    })
    .await;
    let mut resp = e.raw("/big.bin", None).await;
    assert_eq!(resp.status(), 200);
    assert!(!resp.chunk().await.unwrap().unwrap().is_empty());
    e.agent.kill();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            match resp.chunk().await {
                Ok(Some(_)) => continue,
                other => return other.is_err(),
            }
        }
    })
    .await
    .expect("the body ends instead of hanging");
    assert!(
        outcome,
        "the browser sees a failed download, not a short file"
    );
    eventually(5, "transfer slot cleared", || {
        e.hub.hub.state().transfers.pending_count() == 0
    })
    .await;
    e.hub.shutdown().await;
}

#[tokio::test]
async fn if_range_only_honors_the_last_modified_date() {
    let e = env().await;
    let first = e.raw("/hello.txt", None).await;
    let etag = h(&first, "etag");
    let last_modified = h(&first, "last-modified");
    assert!(etag.starts_with("W/"), "{etag}");
    assert!(!last_modified.is_empty());
    drop(first);

    let ranged = |validator: String| {
        let hub = &e.hub;
        let req = hub
            .req(Method::GET, &Env::raw_url("/hello.txt"), Some(&e.cookie))
            .header("range", "bytes=0-4")
            .header("if-range", validator);
        async move { req.send().await.unwrap() }
    };
    // A weak ETag never validates a range: full 200.
    let resp = ranged(etag).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"hello world\n");
    // A matching date does.
    let resp = ranged(last_modified).await;
    assert_eq!(resp.status(), 206);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"hello");
    // A different date does not.
    let resp = ranged("Thu, 01 Jan 1970 00:00:00 GMT".to_string()).await;
    assert_eq!(resp.status(), 200);
    e.hub.shutdown().await;
}

#[tokio::test]
async fn a_range_past_a_shrunken_file_is_a_416_not_a_bogus_content_range() {
    let e = env_with(FakeOpts {
        read_as_empty: true,
        ..FakeOpts::default()
    })
    .await;
    let resp = e.raw("/hello.txt", Some("bytes=0-4")).await;
    assert_eq!(resp.status(), 416);
    assert_eq!(h(&resp, "content-range"), "bytes */0");
    e.hub.shutdown().await;
}

#[tokio::test]
async fn xml_flavored_types_are_always_attachments() {
    let e = env().await;
    for name in ["style.xsl", "doc.xhtml", "feed.rss", "map.kml"] {
        std::fs::write(e._root.path().join(name), b"<x/>").unwrap();
        let resp = e.raw(&format!("/{name}"), None).await;
        assert_eq!(resp.status(), 200, "{name}");
        assert!(
            h(&resp, "content-disposition").starts_with("attachment;"),
            "{name}: {}",
            h(&resp, "content-disposition")
        );
    }
    e.hub.shutdown().await;
}

#[tokio::test]
async fn zip_errors_entry_never_collides_and_empty_folders_survive() {
    let e = env().await;
    let root = e._root.path();
    std::fs::write(root.join("KEEPNET-ERRORS.txt"), b"mine").unwrap();
    std::fs::create_dir_all(root.join("only-denied/inner")).unwrap();
    std::fs::write(root.join("only-denied/denied.bin"), b"nope").unwrap();
    std::fs::write(root.join("only-denied/inner/denied.bin"), b"nope").unwrap();

    let entries = read_zip(
        e.zip("path=/KEEPNET-ERRORS.txt&path=/only-denied")
            .await
            .bytes()
            .await
            .unwrap()
            .to_vec(),
    );
    let names: Vec<_> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "KEEPNET-ERRORS.txt",
            "only-denied/inner/",
            "KEEPNET-ERRORS (2).txt"
        ],
        "the user's file keeps its name, the unreadable-only folders stay as entries"
    );
    assert_eq!(entries[0].1, b"mine");
    let text = String::from_utf8(entries[2].1.clone()).unwrap();
    assert!(text.contains("/only-denied/denied.bin"), "{text}");
    e.hub.shutdown().await;
}
