//! Resumable uploads, quick text edits and the agent pull route, with a real
//! in-process agent working inside temp folders only.

mod common;

use common::agent::{AgentSetup, RealAgent};
use common::{Hub, error_code, eventually, within};
use futures_util::stream;
use keepnet_proto::agent::write::valid_upload_id;
use keepnet_proto::api::{
    AuditList, CreateUploadResponse, ItemResult, ItemStatus, ListResponse, SearchResponse,
    StatResponse, UploadOpenStatus, UploadSession,
};
use keepnet_proto::routes;
use reqwest::{Method, Response, StatusCode};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const NODE: &str = "node-a";

struct Env {
    hub: Hub,
    cookie: String,
    work: tempfile::TempDir,
    files: PathBuf,
    agent: Option<RealAgent>,
}

async fn env() -> Env {
    env_with(|_| String::new()).await
}

/// `extra` builds the agent's extra config lines from the files folder.
async fn env_with(extra: impl FnOnce(&Path) -> String) -> Env {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();
    let files = work.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    let setup = AgentSetup {
        extra_toml: extra(&files),
    };
    let agent = RealAgent::start(&hub, &cookie, NODE, &files, setup).await;
    Env {
        hub,
        cookie,
        work,
        files,
        agent: Some(agent),
    }
}

fn wire(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

fn sha(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn partials(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(".keepnet-partial"))
                .collect()
        })
        .unwrap_or_default()
}

fn mtime_ms(p: &Path) -> i64 {
    let t = std::fs::metadata(p).unwrap().modified().unwrap();
    t.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

impl Env {
    fn uploads_url(&self) -> String {
        routes::fill(routes::NODE_UPLOADS, &[("node", NODE)])
    }

    fn upload_url(&self, id: &str) -> String {
        routes::fill(routes::UPLOAD, &[("id", id)])
    }

    fn finish_url(&self, id: &str) -> String {
        routes::fill(routes::UPLOAD_FINISH, &[("id", id)])
    }

    /// `POST /uploads` for `dir` + `rel`.
    async fn open(&self, dir: &Path, rel: &str, size: u64, conflict: Option<&str>) -> Response {
        let mut body = json!({"dir": wire(dir), "relative_path": rel, "size": size});
        if let Some(c) = conflict {
            body["conflict"] = json!(c);
        }
        self.hub
            .post_json(&self.uploads_url(), Some(&self.cookie), body)
            .await
    }

    async fn open_ok(
        &self,
        dir: &Path,
        rel: &str,
        size: u64,
        mtime_ms: Option<i64>,
        conflict: Option<&str>,
    ) -> UploadSession {
        let mut body = json!({"dir": wire(dir), "relative_path": rel, "size": size});
        if let Some(c) = conflict {
            body["conflict"] = json!(c);
        }
        if let Some(m) = mtime_ms {
            body["mtime_ms"] = json!(m);
        }
        let resp = self
            .hub
            .post_json(&self.uploads_url(), Some(&self.cookie), body)
            .await;
        assert_eq!(resp.status(), 200, "open upload");
        let r: CreateUploadResponse = resp.json().await.unwrap();
        assert_eq!(r.status, UploadOpenStatus::Ready);
        let s = r.session.expect("a session");
        assert!(valid_upload_id(&s.id), "{}", s.id);
        assert_eq!(s.offset, 0);
        s
    }

    async fn put_chunk(&self, id: &str, offset: u64, data: &[u8]) -> Response {
        self.hub
            .req(
                Method::PUT,
                &format!("{}?offset={offset}", self.upload_url(id)),
                Some(&self.cookie),
            )
            .body(data.to_vec())
            .send()
            .await
            .unwrap()
    }

    async fn chunk_ok(&self, id: &str, offset: u64, data: &[u8]) -> UploadSession {
        let resp = self.put_chunk(id, offset, data).await;
        assert_eq!(resp.status(), 200, "chunk at {offset}");
        let s: UploadSession = resp.json().await.unwrap();
        assert_eq!(s.offset, offset + data.len() as u64);
        s
    }

    async fn session(&self, id: &str) -> Response {
        self.hub.get(&self.upload_url(id), &self.cookie).await
    }

    async fn offset(&self, id: &str) -> u64 {
        let resp = self.session(id).await;
        assert_eq!(resp.status(), 200, "get session");
        resp.json::<UploadSession>().await.unwrap().offset
    }

    async fn finish(&self, id: &str, conflict: Option<&str>) -> Response {
        let req = self
            .hub
            .req(Method::POST, &self.finish_url(id), Some(&self.cookie));
        match conflict {
            Some(c) => req.json(&json!({ "conflict": c })).send().await.unwrap(),
            None => req.send().await.unwrap(),
        }
    }

    async fn finish_ok(&self, id: &str, conflict: Option<&str>) -> ItemResult {
        let resp = self.finish(id, conflict).await;
        assert_eq!(resp.status(), 200, "finish");
        resp.json().await.unwrap()
    }

    async fn cancel(&self, id: &str) -> Response {
        self.hub
            .req(Method::DELETE, &self.upload_url(id), Some(&self.cookie))
            .send()
            .await
            .unwrap()
    }

    async fn list(&self, dir: &Path) -> Vec<String> {
        let resp = self
            .hub
            .req(
                Method::GET,
                &routes::fill(routes::NODE_LIST, &[("node", NODE)]),
                Some(&self.cookie),
            )
            .query(&[("path", wire(dir))])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "list");
        let r: ListResponse = resp.json().await.unwrap();
        r.entries.into_iter().map(|e| e.name).collect()
    }

    async fn search(&self, q: &str) -> Vec<String> {
        let resp = self
            .hub
            .req(Method::GET, routes::SEARCH, Some(&self.cookie))
            .query(&[("q", q)])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "search");
        let r: SearchResponse = resp.json().await.unwrap();
        r.hits.into_iter().map(|h| h.entry.path).collect()
    }

    async fn audit(&self) -> Vec<(String, String, String, String)> {
        let list: AuditList = self
            .hub
            .get(routes::ADMIN_AUDIT, &self.cookie)
            .await
            .json()
            .await
            .unwrap();
        list.entries
            .into_iter()
            .map(|e| (e.action, e.target, e.result, e.detail))
            .collect()
    }

    async fn audit_rows(&self, action: &str) -> Vec<(String, String, String)> {
        self.audit()
            .await
            .into_iter()
            .filter(|(a, ..)| a == action)
            .map(|(_, t, r, d)| (t, r, d))
            .collect()
    }

    async fn save_text(&self, path: &Path, query: &[(&str, String)], body: Vec<u8>) -> Response {
        self.try_save_text(path, query, body).await.unwrap()
    }

    async fn try_save_text(
        &self,
        path: &Path,
        query: &[(&str, String)],
        body: Vec<u8>,
    ) -> reqwest::Result<Response> {
        let mut q: Vec<(&str, String)> = vec![("path", wire(path))];
        q.extend(query.iter().cloned());
        self.hub
            .req(
                Method::PUT,
                &routes::fill(routes::NODE_TEXT, &[("node", NODE)]),
                Some(&self.cookie),
            )
            .query(&q)
            .body(body)
            .send()
            .await
    }

    /// Every file below the trash folder of this test's agent.
    fn trashed_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let trash = self.work.path().join(".keepnet-trash");
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        walk(&trash, &mut out);
        out
    }

    async fn stop(mut self) {
        if let Some(a) = self.agent.take() {
            a.stop().await;
        }
        self.hub.shutdown().await;
    }
}

// --- Agent pull route (no agent needed) -------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pull_route_serves_offered_bytes_once() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let b = hub.enroll(&cookie, Some("node-b")).await;
    let pulls = &hub.hub.state().pulls;
    let url = |id: &str| hub.url(&routes::fill(routes::AGENT_PULL, &[("transfer_id", id)]));
    let bearer = |c: &str| format!("Bearer {c}");

    let (id, _ticket) = pulls.offer(&a.node_id, axum::body::Body::from("hello pull"), 10);

    // No credential, a wrong credential, and another node's credential.
    let r = hub.http.get(url(&id)).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = hub
        .http
        .get(url(&id))
        .header("authorization", bearer("kac_nope.nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = hub
        .http
        .get(url(&id))
        .header("authorization", bearer(&b.credential))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // The owner gets the bytes with an exact Content-Length, once.
    let r = hub
        .http
        .get(url(&id))
        .header("authorization", bearer(&a.credential))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-length"], "10");
    assert_eq!(&r.bytes().await.unwrap()[..], b"hello pull");
    let r = hub
        .http
        .get(url(&id))
        .header("authorization", bearer(&a.credential))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::GONE);
    let r = hub
        .http
        .get(url("never-offered"))
        .header("authorization", bearer(&a.credential))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::GONE);

    // Sits outside the browser guard: a session cookie isn't needed, and a
    // withdrawn offer (ticket dropped) is gone.
    let (id2, ticket) = pulls.offer(&a.node_id, axum::body::Body::empty(), 0);
    drop(ticket);
    let r = hub
        .http
        .get(url(&id2))
        .header("authorization", bearer(&a.credential))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::GONE);
    hub.shutdown().await;
}

// --- Uploads -----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_in_three_chunks_and_finish() {
    let env = env().await;
    let data = pattern(300_000, 1);
    let mtime = 1_700_000_123_000i64;
    let s = env
        .open_ok(
            &env.files,
            "movie.bin",
            data.len() as u64,
            Some(mtime),
            None,
        )
        .await;
    assert_eq!(s.node, NODE);
    assert_eq!(s.path, wire(&env.files.join("movie.bin")));
    assert_eq!(s.size, data.len() as u64);

    // The partial exists on disk but is hidden from the live listing.
    assert_eq!(partials(&env.files), [format!(".keepnet-partial-{}", s.id)]);
    assert!(env.list(&env.files).await.is_empty(), "partial is hidden");

    let (a, b) = (100_000usize, 200_000usize);
    env.chunk_ok(&s.id, 0, &data[..a]).await;
    assert_eq!(env.offset(&s.id).await, a as u64);
    env.chunk_ok(&s.id, a as u64, &data[a..b]).await;
    env.chunk_ok(&s.id, b as u64, &data[b..]).await;
    assert!(
        !env.files.join("movie.bin").exists(),
        "nothing in place before finish"
    );

    let item = env.finish_ok(&s.id, None).await;
    assert_eq!(item.status, ItemStatus::Done);
    assert_eq!(item.source, s.path);
    let entry = item.entry.expect("entry");
    assert_eq!(entry.size, data.len() as u64);
    assert_eq!(entry.name, "movie.bin");

    let on_disk = std::fs::read(env.files.join("movie.bin")).unwrap();
    assert_eq!(sha(&on_disk), sha(&data));
    assert_eq!(mtime_ms(&env.files.join("movie.bin")), mtime);
    assert!(partials(&env.files).is_empty(), "no partial left");
    assert_eq!(env.session(&s.id).await.status(), 404, "session is gone");
    assert_eq!(env.list(&env.files).await, ["movie.bin"]);

    let rows = env.audit_rows("file.upload").await;
    assert!(
        rows.iter().any(|(t, r, d)| t.ends_with("/files/movie.bin")
            && t.starts_with("node-a:")
            && r == "ok"
            && d.contains("300000")),
        "{rows:?}"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_creates_folder_structure() {
    let env = env().await;
    let s = env.open_ok(&env.files, "a/b/c.txt", 5, None, None).await;
    assert_eq!(s.path, wire(&env.files.join("a/b/c.txt")));
    env.chunk_ok(&s.id, 0, b"hello").await;
    let item = env.finish_ok(&s.id, None).await;
    assert_eq!(item.status, ItemStatus::Done);
    assert_eq!(
        std::fs::read(env.files.join("a/b/c.txt")).unwrap(),
        b"hello"
    );
    assert!(partials(&env.files.join("a/b")).is_empty());

    // Bad names are refused before anything is created.
    for rel in [
        "",
        "a//b.txt",
        "../x",
        "a/.keepnet-partial-x",
        "/abs.txt",
        "a/.",
    ] {
        let resp = env.open(&env.files, rel, 1, None).await;
        let (status, code) = error_code(resp).await;
        assert_eq!((status, code.as_str()), (400, "invalid_request"), "{rel:?}");
    }
    assert!(!env.files.join("x").exists());
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_an_interrupted_chunk() {
    let env = env().await;
    let data = pattern(400_000, 7);
    let s = env
        .open_ok(&env.files, "big.bin", data.len() as u64, None, None)
        .await;
    env.chunk_ok(&s.id, 0, &data[..100_000]).await;

    // A chunk of 200_000 bytes whose body stream fails after 80_000.
    let first = data[100_000..180_000].to_vec();
    let body = reqwest::Body::wrap_stream(stream::iter(vec![
        Ok::<Vec<u8>, std::io::Error>(first),
        Err(std::io::Error::other("connection dropped")),
    ]));
    let sent = env
        .hub
        .req(
            Method::PUT,
            &format!("{}?offset=100000", env.upload_url(&s.id)),
            Some(&env.cookie),
        )
        .header("content-length", "200000")
        .body(body)
        .send()
        .await;
    assert!(
        sent.is_err() || !sent.unwrap().status().is_success(),
        "the interrupted chunk must not succeed"
    );

    // Let the agent settle, then ask where the upload stands.
    let mut offset = env.offset(&s.id).await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = env.offset(&s.id).await;
        if now == offset {
            tokio::time::sleep(Duration::from_millis(300)).await;
            if env.offset(&s.id).await == now {
                break;
            }
        }
        offset = now;
    }
    let offset = env.offset(&s.id).await;
    assert!(
        (100_000..=180_000).contains(&offset),
        "offset {offset} must be between what was confirmed and what was sent"
    );

    // Resume from the agent's offset and finish.
    env.chunk_ok(&s.id, offset, &data[offset as usize..]).await;
    let item = env.finish_ok(&s.id, None).await;
    assert_eq!(item.status, ItemStatus::Done);
    let on_disk = std::fs::read(env.files.join("big.bin")).unwrap();
    assert_eq!(sha(&on_disk), sha(&data));
    assert!(partials(&env.files).is_empty());
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chunk_offset_and_length_rules() {
    let env = env().await;
    let s = env.open_ok(&env.files, "r.bin", 100, None, None).await;
    env.chunk_ok(&s.id, 0, &[1u8; 40]).await;

    // Wrong offset: 416, and the session still answers with the real one.
    for wrong in [0u64, 10, 60] {
        let (status, code) = error_code(env.put_chunk(&s.id, wrong, &[2u8; 10]).await).await;
        assert_eq!(
            (status, code.as_str()),
            (416, "range_not_satisfiable"),
            "{wrong}"
        );
    }
    assert_eq!(env.offset(&s.id).await, 40);

    // Past the end: 400.
    let (status, code) = error_code(env.put_chunk(&s.id, 40, &[2u8; 61]).await).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));
    let (status, code) = error_code(env.put_chunk(&s.id, 101, &[]).await).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));

    // No Content-Length (a chunked body): 400.
    let body = reqwest::Body::wrap_stream(stream::iter(vec![Ok::<Vec<u8>, std::io::Error>(vec![
            3u8;
            10
        ])]));
    let resp = env
        .hub
        .req(
            Method::PUT,
            &format!("{}?offset=40", env.upload_url(&s.id)),
            Some(&env.cookie),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));

    // Missing offset, unknown session.
    let resp = env
        .hub
        .req(Method::PUT, &env.upload_url(&s.id), Some(&env.cookie))
        .body(vec![1u8])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let (status, code) = error_code(env.put_chunk("no-such-upload-id-0000", 0, b"x").await).await;
    assert_eq!((status, code.as_str()), (404, "not_found"));
    assert_eq!(env.session("no-such-upload-id-0000").await.status(), 404);

    // An empty chunk at the right offset is fine.
    let ok = env.put_chunk(&s.id, 40, &[]).await;
    assert_eq!(ok.status(), 200);
    assert_eq!(ok.json::<UploadSession>().await.unwrap().offset, 40);

    // Finishing short is refused; the session stays and can be completed.
    let resp = env.finish(&s.id, None).await;
    assert!(!resp.status().is_success(), "short upload must not finish");
    assert!(env.files.join("r.bin").metadata().is_err());
    env.chunk_ok(&s.id, 40, &[9u8; 60]).await;
    assert_eq!(env.finish_ok(&s.id, None).await.status, ItemStatus::Done);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflicts_at_open() {
    let env = env().await;
    let target = env.files.join("a.txt");
    std::fs::write(&target, b"old contents").unwrap();

    // ask: conflict with the existing entry, nothing created.
    let r: CreateUploadResponse = env
        .open(&env.files, "a.txt", 3, Some("ask"))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r.status, UploadOpenStatus::Conflict);
    assert!(r.session.is_none());
    let existing = r.existing.expect("existing");
    assert_eq!(existing.name, "a.txt");
    assert_eq!(existing.size, 12);
    assert!(partials(&env.files).is_empty());

    // The default mode is ask.
    let r: CreateUploadResponse = env
        .open(&env.files, "a.txt", 3, None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r.status, UploadOpenStatus::Conflict);

    // skip: skipped, nothing created.
    let r: CreateUploadResponse = env
        .open(&env.files, "a.txt", 3, Some("skip"))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r.status, UploadOpenStatus::Skipped);
    assert!(r.session.is_none() && r.existing.is_some());
    assert!(partials(&env.files).is_empty());

    // keep_both: the number is picked at finish.
    let s = env
        .open_ok(&env.files, "a.txt", 3, None, Some("keep_both"))
        .await;
    env.chunk_ok(&s.id, 0, b"new").await;
    let item = env.finish_ok(&s.id, None).await;
    assert_eq!(item.status, ItemStatus::Done);
    assert_eq!(item.entry.unwrap().name, "a (1).txt");
    assert_eq!(std::fs::read(&target).unwrap(), b"old contents");
    assert_eq!(std::fs::read(env.files.join("a (1).txt")).unwrap(), b"new");
    let rows = env.audit_rows("file.upload").await;
    assert!(
        rows.iter()
            .any(|(_, r, d)| r == "ok" && d.contains("a (1).txt")),
        "the renamed file is in the audit detail: {rows:?}"
    );

    // replace: the old file goes to the trash.
    let s = env
        .open_ok(&env.files, "a.txt", 8, None, Some("replace"))
        .await;
    env.chunk_ok(&s.id, 0, b"replaced").await;
    let item = env.finish_ok(&s.id, None).await;
    assert_eq!(item.status, ItemStatus::Done);
    assert_eq!(std::fs::read(&target).unwrap(), b"replaced");
    let trashed = env.trashed_files();
    assert!(
        trashed
            .iter()
            .any(|p| p.file_name().unwrap() == "a.txt"
                && std::fs::read(p).unwrap() == b"old contents"),
        "old file is in the trash: {trashed:?}"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflict_at_finish_then_keep_both() {
    let env = env().await;
    let s = env
        .open_ok(&env.files, "late.txt", 4, None, Some("ask"))
        .await;
    env.chunk_ok(&s.id, 0, b"data").await;
    // Someone creates the file while the upload is in flight.
    std::fs::write(env.files.join("late.txt"), b"theirs").unwrap();

    let item = env.finish_ok(&s.id, None).await;
    assert_eq!(item.status, ItemStatus::Conflict);
    assert_eq!(item.source, s.path);
    assert_eq!(item.existing.expect("existing").size, 6);
    assert!(item.entry.is_none());
    // The session and the partial stay open.
    assert_eq!(env.offset(&s.id).await, 4);
    assert_eq!(partials(&env.files).len(), 1);
    assert_eq!(
        std::fs::read(env.files.join("late.txt")).unwrap(),
        b"theirs"
    );

    let item = env.finish_ok(&s.id, Some("keep_both")).await;
    assert_eq!(item.status, ItemStatus::Done);
    assert_eq!(item.entry.unwrap().name, "late (1).txt");
    assert_eq!(
        std::fs::read(env.files.join("late.txt")).unwrap(),
        b"theirs"
    );
    assert_eq!(
        std::fs::read(env.files.join("late (1).txt")).unwrap(),
        b"data"
    );
    assert!(partials(&env.files).is_empty());
    assert_eq!(env.session(&s.id).await.status(), 404);

    // skip at finish removes the partial and closes the session.
    let s = env
        .open_ok(&env.files, "late2.txt", 4, None, Some("ask"))
        .await;
    env.chunk_ok(&s.id, 0, b"data").await;
    std::fs::write(env.files.join("late2.txt"), b"theirs").unwrap();
    let item = env.finish_ok(&s.id, Some("skip")).await;
    assert_eq!(item.status, ItemStatus::Skipped);
    assert!(item.existing.is_some());
    assert!(partials(&env.files).is_empty());
    assert_eq!(env.session(&s.id).await.status(), 404);
    assert_eq!(
        std::fs::read(env.files.join("late2.txt")).unwrap(),
        b"theirs"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_removes_the_partial() {
    let env = env().await;
    let s = env.open_ok(&env.files, "gone.bin", 10, None, None).await;
    env.chunk_ok(&s.id, 0, b"12345").await;
    assert_eq!(partials(&env.files).len(), 1);

    let resp = env.cancel(&s.id).await;
    assert_eq!(resp.status(), 204);
    assert!(partials(&env.files).is_empty());
    assert!(!env.files.join("gone.bin").exists());
    assert_eq!(env.session(&s.id).await.status(), 404);
    assert_eq!(env.cancel(&s.id).await.status(), 404);

    let rows = env.audit_rows("file.upload").await;
    assert!(
        rows.iter()
            .any(|(t, r, _)| t.ends_with("/files/gone.bin") && r == "cancelled"),
        "{rows:?}"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_paths_are_refused() {
    let env =
        env_with(|files| format!("read_only_paths = [{:?}]", wire(&files.join("keep")))).await;
    std::fs::create_dir_all(env.files.join("keep")).unwrap();

    let resp = env.open(&env.files.join("keep"), "x.txt", 1, None).await;
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (403, "read_only_path"));
    let resp = env.open(&env.files, "keep/sub/x.txt", 1, None).await;
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (403, "read_only_path"));
    assert!(!env.files.join("keep/x.txt").exists());
    assert!(!env.files.join("keep/sub").exists());
    assert!(partials(&env.files.join("keep")).is_empty());

    // The failed attempt is in the audit log.
    let rows = env.audit_rows("file.upload").await;
    assert!(
        rows.iter().any(|(_, r, _)| r == "read_only_path"),
        "{rows:?}"
    );

    // Elsewhere still works.
    let s = env.open_ok(&env.files, "ok.txt", 2, None, None).await;
    env.chunk_ok(&s.id, 0, b"ok").await;
    assert_eq!(env.finish_ok(&s.id, None).await.status, ItemStatus::Done);

    // Text edits are refused there too.
    std::fs::write(env.files.join("keep/t.txt"), b"x").unwrap();
    let resp = env
        .save_text(
            &env.files.join("keep/t.txt"),
            &[("force", "true".into())],
            b"y".to_vec(),
        )
        .await;
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (403, "read_only_path"));
    assert_eq!(std::fs::read(env.files.join("keep/t.txt")).unwrap(), b"x");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mutations_need_the_csrf_header() {
    let env = env().await;
    let s = env.open_ok(&env.files, "c.txt", 3, None, None).await;
    std::fs::write(env.files.join("t.txt"), b"x").unwrap();

    // The same requests with a valid session but without the header.
    let bare = |method: Method, path: String| {
        env.hub
            .http
            .request(method, env.hub.url(&path))
            .header("cookie", &env.cookie)
    };
    let requests = vec![
        bare(Method::POST, env.uploads_url())
            .json(&json!({"dir": wire(&env.files), "relative_path": "z", "size": 1})),
        bare(Method::PUT, format!("{}?offset=0", env.upload_url(&s.id))).body(vec![1u8]),
        bare(Method::POST, env.finish_url(&s.id)),
        bare(Method::DELETE, env.upload_url(&s.id)),
        bare(
            Method::PUT,
            format!(
                "{}?path={}&force=true",
                routes::fill(routes::NODE_TEXT, &[("node", NODE)]),
                wire(&env.files.join("t.txt"))
            ),
        )
        .body(vec![1u8]),
    ];
    for r in requests {
        let (status, code) = error_code(r.send().await.unwrap()).await;
        assert_eq!((status, code.as_str()), (403, "csrf_required"));
    }
    // Without a session even the header isn't enough.
    let resp = env
        .hub
        .req(Method::DELETE, &env.upload_url(&s.id), None)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Nothing happened.
    assert_eq!(env.offset(&s.id).await, 0);
    assert_eq!(std::fs::read(env.files.join("t.txt")).unwrap(), b"x");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_node_answers_503() {
    let mut env = env().await;
    let s = env.open_ok(&env.files, "o.txt", 3, None, None).await;
    env.chunk_ok(&s.id, 0, b"ab").await;
    env.agent.take().unwrap().stop().await;
    let hub = &env.hub;
    eventually(10, "the node to go offline", || {
        hub.hub.state().agents.online_ids().is_empty()
    })
    .await;

    let (status, code) = error_code(env.open(&env.files, "n.txt", 1, None).await).await;
    assert_eq!((status, code.as_str()), (503, "node_offline"));
    let (status, code) = error_code(env.put_chunk(&s.id, 2, b"c").await).await;
    assert_eq!((status, code.as_str()), (503, "node_offline"));
    let (status, code) = error_code(env.session(&s.id).await).await;
    assert_eq!((status, code.as_str()), (503, "node_offline"));
    let (status, code) = error_code(env.finish(&s.id, None).await).await;
    assert_eq!((status, code.as_str()), (503, "node_offline"));
    let (status, code) = error_code(env.cancel(&s.id).await).await;
    assert_eq!((status, code.as_str()), (503, "node_offline"));
    let (status, code) = error_code(
        env.save_text(
            &env.files.join("t.txt"),
            &[("force", "true".into())],
            b"y".to_vec(),
        )
        .await,
    )
    .await;
    assert_eq!((status, code.as_str()), (503, "node_offline"));
    // The session survives for when the node is back.
    let rows: i64 = env
        .hub
        .hub
        .state()
        .db
        .call(|c| c.query_row("SELECT COUNT(*) FROM uploads", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(rows, 1);
    // An unknown node.
    let resp = env
        .hub
        .post_json(
            &routes::fill(routes::NODE_UPLOADS, &[("node", "nope")]),
            Some(&env.cookie),
            json!({"dir": "/", "relative_path": "a", "size": 1}),
        )
        .await;
    assert_eq!(error_code(resp).await.1, "node_not_found");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_sessions_are_cleaned_up() {
    let env = env().await;
    let old = env.open_ok(&env.files, "old.bin", 10, None, None).await;
    let fresh = env.open_ok(&env.files, "fresh.bin", 10, None, None).await;
    env.chunk_ok(&old.id, 0, b"12345").await;
    assert_eq!(partials(&env.files).len(), 2);

    // Back-date one session by eight days.
    let eight_days = 8 * 24 * 60 * 60 * 1000i64;
    let old_id = old.id.clone();
    env.hub
        .hub
        .state()
        .db
        .call(move |c| {
            c.execute(
                "UPDATE uploads SET updated_at = updated_at - ?2 WHERE id = ?1",
                rusqlite::params![old_id, eight_days],
            )
        })
        .await
        .unwrap();

    let cutoff = keepnet_hub::util::now_ms() - 7 * 24 * 60 * 60 * 1000;
    let removed = within(
        30,
        "the cleanup",
        keepnet_hub::http::upload::cleanup_stale(env.hub.hub.state(), cutoff),
    )
    .await;
    assert_eq!(removed, 1);
    assert_eq!(env.session(&old.id).await.status(), 404);
    assert_eq!(env.offset(&fresh.id).await, 0);
    assert_eq!(
        partials(&env.files),
        [format!(".keepnet-partial-{}", fresh.id)],
        "only the fresh partial is left"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleanup_keeps_sessions_of_offline_nodes_until_the_partial_is_gone() {
    let mut env = env().await;
    let s = env.open_ok(&env.files, "away.bin", 10, None, None).await;
    env.chunk_ok(&s.id, 0, b"12345").await;
    assert_eq!(partials(&env.files).len(), 1);

    env.agent.as_mut().unwrap().stop_keeping_config().await;
    let hub = &env.hub;
    eventually(10, "the node to go offline", || {
        hub.hub.state().agents.online_ids().is_empty()
    })
    .await;

    // A cutoff in the future makes every session stale. The node is away, so
    // the partial can't be removed and the row must stay for the next pass.
    let future = keepnet_hub::util::now_ms() + 60_000;
    let removed = within(
        30,
        "the cleanup",
        keepnet_hub::http::upload::cleanup_stale(env.hub.hub.state(), future),
    )
    .await;
    assert_eq!(removed, 0);
    assert_eq!(upload_rows(&env).await, 1, "the row stays");
    assert_eq!(partials(&env.files).len(), 1, "the partial stays");

    // Back online: the next pass aborts the partial and drops the row.
    env.agent
        .as_mut()
        .unwrap()
        .restart(&env.hub, &env.cookie)
        .await;
    let removed = within(
        30,
        "the cleanup",
        keepnet_hub::http::upload::cleanup_stale(env.hub.hub.state(), future),
    )
    .await;
    assert_eq!(removed, 1);
    assert_eq!(upload_rows(&env).await, 0);
    assert!(partials(&env.files).is_empty(), "the partial is gone");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abandoned_sessions_are_cleaned_when_the_node_reconnects() {
    let mut env = env().await;
    let s = env.open_ok(&env.files, "gone.bin", 10, None, None).await;
    env.chunk_ok(&s.id, 0, b"12345").await;
    env.agent.as_mut().unwrap().stop_keeping_config().await;
    let hub = &env.hub;
    eventually(10, "the node to go offline", || {
        hub.hub.state().agents.online_ids().is_empty()
    })
    .await;
    // Abandoned for eight days while the node was away.
    let (id, eight_days) = (s.id.clone(), 8 * 24 * 60 * 60 * 1000i64);
    env.hub
        .hub
        .state()
        .db
        .call(move |c| {
            c.execute(
                "UPDATE uploads SET updated_at = updated_at - ?2 WHERE id = ?1",
                rusqlite::params![id, eight_days],
            )
        })
        .await
        .unwrap();
    env.agent
        .as_mut()
        .unwrap()
        .restart(&env.hub, &env.cookie)
        .await;
    for _ in 0..100 {
        if upload_rows(&env).await == 0 && partials(&env.files).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(upload_rows(&env).await, 0);
    assert!(partials(&env.files).is_empty(), "the partial is gone");
    env.stop().await;
}

async fn upload_rows(env: &Env) -> i64 {
    env.hub
        .hub
        .state()
        .db
        .call(|c| c.query_row("SELECT COUNT(*) FROM uploads", [], |r| r.get(0)))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finish_with_replace_says_the_old_file_went_to_the_trash() {
    let env = env().await;
    // The old file appears while the upload is in flight, so the conflict shows at finish.
    let s = env.open_ok(&env.files, "r.txt", 3, None, None).await;
    std::fs::write(env.files.join("r.txt"), b"old").unwrap();
    env.chunk_ok(&s.id, 0, b"new").await;
    let item = env.finish_ok(&s.id, Some("replace")).await;
    assert_eq!(item.status, ItemStatus::Done);
    assert_eq!(std::fs::read(env.files.join("r.txt")).unwrap(), b"new");
    assert_eq!(
        env.trashed_files().len(),
        2,
        "the old file and its manifest"
    );
    let rows = env.audit_rows("file.upload").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0]
            .2
            .contains("replace; any existing item went to the trash"),
        "{rows:?}"
    );
    env.stop().await;
}

// --- Index consistency -------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploaded_files_are_searchable_and_partials_never() {
    let env = env().await;
    let name = "zyxwv-unique-report.txt";
    let data = pattern(50_000, 3);
    let s = env
        .open_ok(&env.files, name, data.len() as u64, None, None)
        .await;
    env.chunk_ok(&s.id, 0, &data[..25_000]).await;
    // Mid-upload: neither the partial nor the target is searchable.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(env.search("keepnet-partial").await.is_empty());
    assert!(env.search("zyxwv-unique").await.is_empty());

    env.chunk_ok(&s.id, 25_000, &data[25_000..]).await;
    env.finish_ok(&s.id, None).await;

    let want = wire(&env.files.join(name));
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let hits = env.search("zyxwv-unique").await;
        if hits == [want.clone()] {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the upload never became searchable: {hits:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(env.search("keepnet-partial").await.is_empty());
    assert!(env.search(&s.id).await.is_empty());
    env.stop().await;
}

// --- Quick text edits ----------------------------------------------------------------

async fn stat(env: &Env, path: &Path) -> StatResponse {
    let resp = env
        .hub
        .req(
            Method::GET,
            &routes::fill(routes::NODE_STAT, &[("node", NODE)]),
            Some(&env.cookie),
        )
        .query(&[("path", wire(path))])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "stat");
    resp.json().await.unwrap()
}

fn base(st: &StatResponse) -> Vec<(&'static str, String)> {
    let mut q = vec![("base_size", st.entry.size.to_string())];
    if let Some(m) = st.entry.mtime_ms {
        q.push(("base_mtime_ms", m.to_string()));
    }
    q
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_save_stale_force_and_limits() {
    let env = env().await;
    let file = env.files.join("notes.txt");
    std::fs::write(&file, b"first version\n").unwrap();
    let loaded = stat(&env, &file).await;

    // A normal save based on what the editor loaded.
    let resp = env
        .save_text(&file, &base(&loaded), b"second version, longer\n".to_vec())
        .await;
    assert_eq!(resp.status(), 200, "save");
    let saved: StatResponse = resp.json().await.unwrap();
    assert_eq!(saved.node, NODE);
    assert_eq!(saved.entry.size, 23);
    assert_eq!(saved.entry.mtime_ms, Some(mtime_ms(&file)));
    assert_eq!(std::fs::read(&file).unwrap(), b"second version, longer\n");
    assert!(partials(&env.files).is_empty());

    // The file changes under the editor: the next save from the old baseline is refused.
    std::fs::write(&file, b"someone else was here and wrote more\n").unwrap();
    let resp = env
        .save_text(&file, &base(&saved), b"my edit\n".to_vec())
        .await;
    let (status, code) = error_code(resp).await;
    assert_eq!((status, code.as_str()), (412, "stale"));
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"someone else was here and wrote more\n",
        "the file is untouched"
    );
    assert!(partials(&env.files).is_empty());

    // Same size but a different mtime is stale too.
    let loaded = stat(&env, &file).await;
    std::fs::write(&file, b"someone else was here and wrote more\n").unwrap();
    filetime_bump(&file, loaded.entry.mtime_ms.unwrap() + 5_000);
    let resp = env
        .save_text(&file, &base(&loaded), b"edit\n".to_vec())
        .await;
    assert_eq!(error_code(resp).await.1, "stale");

    // force overwrites regardless.
    let resp = env
        .save_text(&file, &[("force", "true".into())], b"forced\n".to_vec())
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(std::fs::read(&file).unwrap(), b"forced\n");

    // Without force a baseline is required, size and mtime both.
    let resp = env.save_text(&file, &[], b"x".to_vec()).await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    let now = stat(&env, &file).await;
    let resp = env
        .save_text(
            &file,
            &[("base_size", now.entry.size.to_string())],
            b"x".to_vec(),
        )
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    let resp = env
        .save_text(
            &file,
            &[("base_mtime_ms", now.entry.mtime_ms.unwrap().to_string())],
            b"x".to_vec(),
        )
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    assert_eq!(std::fs::read(&file).unwrap(), b"forced\n");

    // Creating a file with force works (the file doesn't exist yet).
    let fresh = env.files.join("fresh.txt");
    let resp = env
        .save_text(&fresh, &[("force", "true".into())], b"brand new".to_vec())
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(std::fs::read(&fresh).unwrap(), b"brand new");

    // Too large: refused, file untouched.
    let big = vec![b'a'; 2 * 1024 * 1024 + 1];
    // The hub refuses on the announced length without reading the body, so
    // the client may see the 400 or a closed connection.
    match env
        .try_save_text(&file, &[("force", "true".into())], big.clone())
        .await
    {
        Ok(resp) => {
            let (status, code) = error_code(resp).await;
            assert_eq!((status, code.as_str()), (400, "invalid_request"));
        }
        Err(e) => assert!(e.is_request() || e.is_body(), "{e}"),
    }
    assert_eq!(std::fs::read(&file).unwrap(), b"forced\n");
    // An unannounced (chunked) body over the limit is bounded too.
    let body = reqwest::Body::wrap_stream(stream::iter(
        big.chunks(100_000)
            .map(|c| Ok::<Vec<u8>, std::io::Error>(c.to_vec()))
            .collect::<Vec<_>>(),
    ));
    let resp = env
        .hub
        .req(
            Method::PUT,
            &routes::fill(routes::NODE_TEXT, &[("node", NODE)]),
            Some(&env.cookie),
        )
        .query(&[("path", wire(&file)), ("force", "true".into())])
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await.0, 400);
    assert_eq!(std::fs::read(&file).unwrap(), b"forced\n");
    // The limit itself is fine.
    let exact = vec![b'b'; 2 * 1024 * 1024];
    let resp = env
        .save_text(&file, &[("force", "true".into())], exact)
        .await;
    assert_eq!(resp.status(), 200);

    // Every outcome is in the audit log.
    let rows = env.audit_rows("file.edit").await;
    assert!(
        rows.iter()
            .any(|(t, r, _)| t.ends_with("/files/notes.txt") && r == "ok")
    );
    assert!(rows.iter().any(|(_, r, _)| r == "stale"), "{rows:?}");
    env.stop().await;
}

/// Sets a file's mtime (Unix ms) without extra crates.
fn filetime_bump(path: &Path, ms: i64) {
    let t = std::time::UNIX_EPOCH + Duration::from_millis(ms as u64);
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(t).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_save_keeps_permissions() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let env = env().await;
        let file = env.files.join("script.sh");
        std::fs::write(&file, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o750)).unwrap();
        let loaded = stat(&env, &file).await;
        let resp = env
            .save_text(&file, &base(&loaded), b"#!/bin/sh\necho hi\n".to_vec())
            .await;
        assert_eq!(resp.status(), 200);
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        env.stop().await;
    }
}
