//! Hash, hashed read and tree tests: a tiny in-process "hub" takes the
//! transfer POSTs and serves what it took back as pulls; everything else
//! runs against real temp folders.

use super::*;
use crate::config::{AgentConfig, IndexConfig};
use crate::endpoint::HubEndpoints;
use crate::index::Indexer;
use crate::ops::write::WriteCtx;
use crate::ops::write::fsutil::set_mtime;
use crate::ops::write::handle as write_handle;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::agent::{AgentMessage, ResponseFrame, ResponseResult};
use keepnet_proto::api::ConflictMode;
use std::collections::HashMap;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::atomic::AtomicUsize;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

const CRED: &str = "kac_test.secret";

/// What the fake hub does with a POST (it takes the whole body, answers
/// 204, unless told otherwise).
#[derive(Clone)]
enum Post {
    /// 410 without reading.
    Gone,
}

type Hook = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
struct HubState {
    bodies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    modes: Arc<Mutex<HashMap<String, Post>>>,
    hooks: Arc<Mutex<HashMap<String, Hook>>>,
    posts: Arc<AtomicUsize>,
}

struct Hub {
    addr: SocketAddr,
    state: HubState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        == Some(format!("Bearer {CRED}").as_str())
}

fn status(code: StatusCode) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

async fn post_handler(
    State(st): State<HubState>,
    AxPath(id): AxPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !authorized(&headers) {
        return status(StatusCode::UNAUTHORIZED);
    }
    st.posts.fetch_add(1, Ordering::SeqCst);
    let mode = st.modes.lock().unwrap().get(&id).cloned();
    if let Some(Post::Gone) = mode {
        // Drain the body first: Windows resets a connection closed with unread
        // data, which drops the 410 before the agent can read it.
        let mut stream = body.into_data_stream();
        while stream.next().await.is_some() {}
        return status(StatusCode::GONE);
    }
    let hook = st.hooks.lock().unwrap().get(&id).cloned();
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    let mut first = true;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return status(StatusCode::BAD_REQUEST);
        };
        bytes.extend_from_slice(&chunk);
        if first {
            first = false;
            if let Some(hook) = &hook {
                hook();
            }
        }
    }
    st.bodies.lock().unwrap().insert(id, bytes);
    status(StatusCode::NO_CONTENT)
}

async fn pull_handler(
    State(st): State<HubState>,
    AxPath(id): AxPath<String>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers) {
        return status(StatusCode::UNAUTHORIZED);
    }
    match st.bodies.lock().unwrap().get(&id).cloned() {
        Some(bytes) => Response::new(Body::from(bytes)),
        None => status(StatusCode::GONE),
    }
}

impl Hub {
    async fn start() -> Hub {
        let state = HubState::default();
        let app = Router::new()
            .route("/api/agent/v1/transfers/{transfer_id}", post(post_handler))
            .route("/api/agent/v1/pull/{transfer_id}", get(pull_handler))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Hub { addr, state, task }
    }

    fn endpoints(&self) -> HubEndpoints {
        HubEndpoints::parse(&format!("http://{}", self.addr), true).unwrap()
    }

    fn mode(&self, id: &str, mode: Post) {
        self.state.modes.lock().unwrap().insert(id.into(), mode);
    }

    fn hook(&self, id: &str, f: impl Fn() + Send + Sync + 'static) {
        self.state
            .hooks
            .lock()
            .unwrap()
            .insert(id.into(), Arc::new(f));
    }

    fn body(&self, id: &str) -> Option<Vec<u8>> {
        self.state.bodies.lock().unwrap().get(id).cloned()
    }

    fn posts(&self) -> usize {
        self.state.posts.load(Ordering::SeqCst)
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
    hub: Hub,
    stop: CancellationToken,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let root = base.join("files");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(base.join("trash")).unwrap();
    let hub = Hub::start().await;
    let stop = CancellationToken::new();
    let indexer = Indexer::spawn(
        &base.join("agent.toml"),
        IndexConfig {
            enabled: false,
            ..IndexConfig::default()
        },
        stop.clone(),
    );
    let cfg = AgentConfig {
        hub_url: "https://hub.example.lan".into(),
        node_id: "n".into(),
        node_name: "node-a".into(),
        credential: CRED.into(),
        allow_insecure_http: false,
        ca_cert: None,
        read_only_paths: Vec::new(),
        trash_roots: vec![base.join("trash").to_str().unwrap().to_string()],
        trash_roots_only: true,
        start_path: None,
        places: Vec::new(),
        default_places: true,
        index: IndexConfig::default(),
    };
    let ctx = Ctx {
        http: crate::tls::http_client(crate::tls::client_config(None).unwrap()).unwrap(),
        endpoints: hub.endpoints(),
        credential: CRED.into(),
        index: indexer.attach(),
        write: Arc::new(WriteCtx::from_config(&cfg).unwrap()),
    };
    Rig {
        _dir: dir,
        root,
        ctx,
        hub,
        stop,
    }
}

fn wire(p: &Path) -> String {
    crate::paths::wire(p)
}

fn decode(msg: Message) -> ResponseFrame {
    let Message::Text(text) = msg else {
        panic!("not a text frame")
    };
    match serde_json::from_str::<AgentMessage>(&text).unwrap() {
        AgentMessage::Response(r) => r,
        other => panic!("unexpected {other:?}"),
    }
}

/// Deterministic bytes that don't repeat in short cycles.
fn bytes(n: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn digest_of(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Runs a hash request to its end; returns every frame.
async fn call(rig: &Rig, req: HashRequest) -> Vec<ResponseFrame> {
    let (out, mut rx) = mpsc::channel(256);
    handle_every(&rig.ctx, &out, 5, req, Duration::from_millis(40)).await;
    drop(out);
    let mut frames = Vec::new();
    while let Some(m) = rx.recv().await {
        frames.push(decode(m));
    }
    assert!(frames.iter().all(|f| f.id == 5));
    let last = frames.last().expect("no answer");
    assert!(!last.more, "the last frame must end the answer");
    assert!(frames[..frames.len() - 1].iter().all(|f| f.more));
    frames
}

fn final_hash(frames: &[ResponseFrame]) -> Result<HashResponse, ErrorBody> {
    match &frames.last().unwrap().result {
        ResponseResult::Ok(AgentResponse::Hash(r)) => Ok(r.clone()),
        ResponseResult::Err(e) => Err(e.clone()),
        other => panic!("unexpected {other:?}"),
    }
}

fn hash_frames(frames: &[ResponseFrame]) -> Vec<HashResponse> {
    frames
        .iter()
        .map(|f| match &f.result {
            ResponseResult::Ok(AgentResponse::Hash(r)) => r.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

fn digest(r: Result<HashResponse, ErrorBody>) -> (String, u64) {
    match r.unwrap() {
        HashResponse::Digest { blake3, size, .. } => (blake3, size),
        other => panic!("expected a digest, got {other:?}"),
    }
}

fn file_request(p: &Path, length: Option<u64>, expect: Option<FileBaseline>) -> HashRequest {
    HashRequest::File {
        path: wire(p),
        length,
        expect,
    }
}

fn read_request(id: &str, p: &Path, offset: u64, expect: Option<FileBaseline>) -> HashRequest {
    HashRequest::Read {
        transfer_id: id.into(),
        path: wire(p),
        offset,
        expect,
    }
}

fn baseline(p: &Path) -> FileBaseline {
    let m = std::fs::metadata(p).unwrap();
    FileBaseline {
        size: m.len(),
        mtime_ms: mtime_ms(&m),
    }
}

// --- File -------------------------------------------------------------------

#[tokio::test]
async fn a_file_hashes_whole_or_by_prefix() {
    let rig = rig().await;
    let data = bytes(3_000_000);
    let p = rig.root.join("a.bin");
    std::fs::write(&p, &data).unwrap();

    let frames = call(&rig, file_request(&p, None, None)).await;
    assert_eq!(
        digest(final_hash(&frames)),
        (digest_of(&data), data.len() as u64)
    );
    let frames = call(&rig, file_request(&p, Some(1_000_001), None)).await;
    assert_eq!(
        digest(final_hash(&frames)),
        (digest_of(&data[..1_000_001]), 1_000_001)
    );
    let frames = call(&rig, file_request(&p, Some(0), None)).await;
    assert_eq!(digest(final_hash(&frames)), (digest_of(b""), 0));

    // Longer than the file: refused, not clamped.
    let frames = call(&rig, file_request(&p, Some(3_000_001), None)).await;
    assert_eq!(
        final_hash(&frames).unwrap_err().code,
        ErrorCode::RangeNotSatisfiable
    );
    // A final symlink is followed, like `stat` (symlinks need a privilege on
    // Windows).
    #[cfg(unix)]
    {
        let link = rig.root.join("link.bin");
        symlink(&p, &link).unwrap();
        let frames = call(&rig, file_request(&link, None, None)).await;
        assert_eq!(digest(final_hash(&frames)).0, digest_of(&data));
    }
}

#[tokio::test]
async fn hashing_refuses_what_is_not_a_file() {
    let rig = rig().await;
    for (what, p, code) in [
        ("folder", rig.root.clone(), ErrorCode::IsADirectory),
        ("missing", rig.root.join("nope"), ErrorCode::NotFound),
    ] {
        let frames = call(&rig, file_request(&p, None, None)).await;
        assert_eq!(final_hash(&frames).unwrap_err().code, code, "{what}");
    }
    // A device isn't a file (Windows has no paths like this one).
    #[cfg(unix)]
    {
        let frames = call(&rig, file_request(Path::new("/dev/null"), None, None)).await;
        assert_eq!(
            final_hash(&frames).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }
    let frames = call(
        &rig,
        HashRequest::File {
            path: "relative".into(),
            length: None,
            expect: None,
        },
    )
    .await;
    assert_eq!(
        final_hash(&frames).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn a_baseline_that_no_longer_matches_is_stale() {
    let rig = rig().await;
    let p = rig.root.join("a.txt");
    std::fs::write(&p, b"hello").unwrap();
    let base = baseline(&p);
    let frames = call(&rig, file_request(&p, None, Some(base))).await;
    assert_eq!(digest(final_hash(&frames)).0, digest_of(b"hello"));
    // No mtime in the baseline: only the size is compared.
    let size_only = FileBaseline {
        size: 5,
        mtime_ms: None,
    };
    assert!(final_hash(&call(&rig, file_request(&p, None, Some(size_only))).await).is_ok());

    for wrong in [
        FileBaseline { size: 6, ..base },
        FileBaseline {
            mtime_ms: base.mtime_ms.map(|m| m + 1),
            ..base
        },
    ] {
        let frames = call(&rig, file_request(&p, None, Some(wrong))).await;
        assert_eq!(final_hash(&frames).unwrap_err().code, ErrorCode::Stale);
    }
}

#[test]
fn a_cancelled_hash_stops_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("huge.bin");
    // A sparse file far too big to hash during the test.
    std::fs::File::create(&p).unwrap().set_len(8 << 30).unwrap();
    let work = Work::new();
    let worker = {
        let (work, path) = (work.clone(), wire(&p));
        std::thread::spawn(move || file_blocking(&work, &path, None, None))
    };
    std::thread::sleep(Duration::from_millis(150));
    assert!(work.bytes_done() > 0, "the hash should be under way");
    let started = std::time::Instant::now();
    work.cancel();
    let result = worker.join().unwrap();
    assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_long_hash_reports_progress_and_aborting_it_stops_the_work() {
    let rig = Arc::new(rig().await);
    let p = rig.root.join("huge.bin");
    std::fs::File::create(&p).unwrap().set_len(8 << 30).unwrap();
    let (out, mut rx) = mpsc::channel(64);
    let task = {
        let rig = rig.clone();
        let req = file_request(&p, None, None);
        tokio::spawn(async move {
            handle_every(&rig.ctx, &out, 9, req, Duration::from_millis(40)).await;
        })
    };
    let mut done = Vec::new();
    while done.len() < 3 {
        let f = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("no progress frame")
            .unwrap();
        let f = decode(f);
        assert!(f.more && f.id == 9, "{f:?}");
        match f.result {
            ResponseResult::Ok(AgentResponse::Hash(HashResponse::Progress {
                bytes_done,
                bytes_total,
            })) => {
                assert_eq!(bytes_total, Some(8 << 30));
                done.push(bytes_done);
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(done.windows(2).all(|w| w[0] <= w[1]));
    assert!(done.last().unwrap() > &0);
    // The hub's Cancel aborts the task. Dropping the runtime at the end of
    // the test waits for the blocking thread, so a thread that kept going
    // would hang the test.
    task.abort();
    let _ = task.await;
}

// --- Read -------------------------------------------------------------------

#[tokio::test]
async fn a_hashed_read_posts_the_rest_and_digests_the_whole_file() {
    let rig = rig().await;
    let data = bytes(1_300_000);
    let p = rig.root.join("a.bin");
    std::fs::write(&p, &data).unwrap();
    // Permission modes exist on Unix only; Windows reports none.
    #[cfg(unix)]
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
    let mode = if cfg!(unix) { Some(0o640) } else { None };
    let base = baseline(&p);

    for (n, offset) in [0u64, 1, 300_000, 1_299_999].into_iter().enumerate() {
        let id = format!("t{n}");
        let frames = call(&rig, read_request(&id, &p, offset, Some(base))).await;
        let all = hash_frames(&frames);
        // Progress (if any), then Started, then more progress, then Digest.
        let started = all
            .iter()
            .position(|r| matches!(r, HashResponse::Started { .. }))
            .expect("a started frame");
        assert_eq!(
            all[started],
            HashResponse::Started {
                size: 1_300_000,
                length: 1_300_000 - offset,
                mtime_ms: base.mtime_ms,
                mode,
            }
        );
        assert!(
            all[..started]
                .iter()
                .all(|r| matches!(r, HashResponse::Progress { .. }))
        );
        // Everything between Started and the Digest is progress.
        assert!(
            all[started + 1..all.len() - 1]
                .iter()
                .all(|r| matches!(r, HashResponse::Progress { .. }))
        );
        assert_eq!(
            digest(final_hash(&frames)),
            (digest_of(&data), 1_300_000),
            "offset {offset}"
        );
        // The POST carried exactly the bytes after `offset`.
        assert_eq!(
            rig.hub.body(&id).unwrap(),
            data[usize::try_from(offset).unwrap()..],
            "offset {offset}"
        );
    }
}

#[tokio::test]
async fn nothing_is_posted_when_there_is_nothing_left_to_send() {
    let rig = rig().await;
    let data = bytes(4096);
    let p = rig.root.join("a.bin");
    std::fs::write(&p, &data).unwrap();
    // The destination already holds everything.
    let frames = call(&rig, read_request("t", &p, 4096, None)).await;
    assert_eq!(digest(final_hash(&frames)), (digest_of(&data), 4096));
    // An empty file.
    let e = rig.root.join("empty");
    std::fs::write(&e, b"").unwrap();
    let frames = call(&rig, read_request("t2", &e, 0, None)).await;
    let all = hash_frames(&frames);
    assert!(matches!(
        all[all.len() - 2],
        HashResponse::Started {
            size: 0,
            length: 0,
            ..
        }
    ));
    assert_eq!(digest(final_hash(&frames)), (digest_of(b""), 0));
    assert_eq!(rig.hub.posts(), 0);
}

#[tokio::test]
async fn a_read_refuses_links_folders_and_offsets_past_the_end() {
    let rig = rig().await;
    let p = rig.root.join("a.bin");
    std::fs::write(&p, b"abcdef").unwrap();
    let link = rig.root.join("l");
    crate::paths::symlink(&p, &link).unwrap();
    std::fs::create_dir(rig.root.join("d")).unwrap();
    for (req, code) in [
        (read_request("t", &link, 0, None), ErrorCode::InvalidRequest),
        (
            read_request("t", &rig.root.join("d"), 0, None),
            ErrorCode::IsADirectory,
        ),
        (
            read_request("t", &rig.root.join("missing"), 0, None),
            ErrorCode::NotFound,
        ),
        (
            read_request("t", &p, 7, None),
            ErrorCode::RangeNotSatisfiable,
        ),
        (read_request("", &p, 0, None), ErrorCode::InvalidRequest),
    ] {
        let frames = call(&rig, req.clone()).await;
        assert_eq!(final_hash(&frames).unwrap_err().code, code, "{req:?}");
    }
    let e = final_hash(&call(&rig, read_request("t", &link, 0, None)).await).unwrap_err();
    assert!(e.message.contains("is a link"), "{}", e.message);
    assert_eq!(rig.hub.posts(), 0);
}

#[tokio::test]
async fn a_changed_source_is_stale_before_and_during_the_read() {
    let rig = rig().await;
    let data = bytes(2_000_000);
    let p = rig.root.join("a.bin");
    std::fs::write(&p, &data).unwrap();
    let base = baseline(&p);

    // Different from the scan before anything is read.
    let wrong = FileBaseline {
        size: base.size + 1,
        ..base
    };
    let frames = call(&rig, read_request("t0", &p, 0, Some(wrong))).await;
    assert_eq!(final_hash(&frames).unwrap_err().code, ErrorCode::Stale);
    assert_eq!(rig.hub.posts(), 0);

    // Appended to while the hub is taking the body.
    {
        let p = p.clone();
        rig.hub.hook("t1", move || {
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            std::io::Write::write_all(&mut f, b"more").unwrap();
        });
    }
    let frames = call(&rig, read_request("t1", &p, 0, Some(base))).await;
    assert_eq!(final_hash(&frames).unwrap_err().code, ErrorCode::Stale);

    // Same size, newer mtime.
    std::fs::write(&p, &data).unwrap();
    let base = baseline(&p);
    {
        let p = p.clone();
        let later = base.mtime_ms.unwrap() + 60_000;
        rig.hub.hook("t2", move || set_mtime(&p, later).unwrap());
    }
    let frames = call(&rig, read_request("t2", &p, 100, Some(base))).await;
    assert_eq!(final_hash(&frames).unwrap_err().code, ErrorCode::Stale);

    // Truncated while the hub is taking the body: stale, not an io error.
    std::fs::write(&p, &data).unwrap();
    let base = baseline(&p);
    {
        let p = p.clone();
        rig.hub.hook("t3", move || {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .unwrap()
                .set_len(10)
                .unwrap();
        });
    }
    let frames = call(&rig, read_request("t3", &p, 0, Some(base))).await;
    assert_eq!(final_hash(&frames).unwrap_err().code, ErrorCode::Stale);
}

#[tokio::test]
async fn a_hub_that_no_longer_wants_the_bytes_cancels_the_read() {
    let rig = rig().await;
    let p = rig.root.join("a.bin");
    std::fs::write(&p, bytes(10_000)).unwrap();
    rig.hub.mode("gone", Post::Gone);
    let frames = call(&rig, read_request("gone", &p, 0, None)).await;
    assert_eq!(final_hash(&frames).unwrap_err().code, ErrorCode::Cancelled);
}

// --- Tree -------------------------------------------------------------------

fn walk(root: &Path) -> Result<Vec<TreeEntry>, ErrorBody> {
    let mut all = Vec::new();
    let completed = walk_tree(&wire(root), &mut |chunk| {
        assert!(!chunk.is_empty() && chunk.len() <= TREE_CHUNK_ENTRIES);
        all.extend(chunk);
        true
    })?;
    assert!(completed);
    Ok(all)
}

fn summary(entries: &[TreeEntry]) -> Vec<(String, EntryKind)> {
    entries.iter().map(|e| (e.rel.clone(), e.kind)).collect()
}

#[test]
fn a_tree_walk_is_pre_order_and_never_follows_links() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("photos");
    std::fs::create_dir_all(root.join("b/deep")).unwrap();
    std::fs::create_dir(root.join("a")).unwrap();
    std::fs::write(root.join("a/one.txt"), b"1").unwrap();
    std::fs::write(root.join("a/two.txt"), b"22").unwrap();
    std::fs::write(root.join("b/deep/x.bin"), b"333").unwrap();
    std::fs::write(root.join("top.txt"), b"4444").unwrap();
    // A link to a folder with content, a link to a file, a dangling link.
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"s").unwrap();
    crate::paths::symlink(&outside, root.join("link-dir")).unwrap();
    crate::paths::symlink(root.join("top.txt"), root.join("link-file")).unwrap();
    crate::paths::symlink(root.join("nowhere"), root.join("dangling")).unwrap();
    // Keepnet's own names show up as things that are never copied.
    std::fs::write(root.join(".keepnet-partial-abc"), b"p").unwrap();
    std::fs::create_dir(root.join(".keepnet-trash")).unwrap();
    std::fs::write(root.join("a/.KEEPNET-PARTIAL-x"), b"p").unwrap();
    // Permission modes exist on Unix only; Windows reports none.
    #[cfg(unix)]
    {
        std::fs::set_permissions(
            root.join("a/one.txt"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::set_permissions(root.join("b"), std::fs::Permissions::from_mode(0o750)).unwrap();
    }

    let entries = walk(&root).unwrap();
    use EntryKind::{Dir, File, Other};
    let expected: Vec<(&str, EntryKind)> = vec![
        ("", Dir),
        (".keepnet-partial-abc", Other),
        (".keepnet-trash", Other),
        ("a", Dir),
        ("a/.KEEPNET-PARTIAL-x", Other),
        ("a/one.txt", File),
        ("a/two.txt", File),
        ("b", Dir),
        ("b/deep", Dir),
        ("b/deep/x.bin", File),
        ("dangling", Other),
        ("link-dir", Other),
        ("link-file", Other),
        ("top.txt", File),
    ];
    assert_eq!(
        summary(&entries),
        expected
            .iter()
            .map(|(r, k)| (r.to_string(), *k))
            .collect::<Vec<_>>()
    );
    let by = |rel: &str| entries.iter().find(|e| e.rel == rel).unwrap();
    for link in ["dangling", "link-dir", "link-file"] {
        let e = by(link);
        assert!(e.is_symlink && e.size == 0 && e.error.is_none(), "{link}");
    }
    for internal in [
        ".keepnet-partial-abc",
        ".keepnet-trash",
        "a/.KEEPNET-PARTIAL-x",
    ] {
        let e = by(internal);
        assert!(
            !e.is_symlink && e.size == 0 && e.error.is_none(),
            "{internal}"
        );
    }
    assert!(!by("top.txt").is_symlink);
    assert_eq!(by("top.txt").size, 4);
    assert_eq!(by("a/two.txt").size, 2);
    assert_eq!(by("a").size, 0);
    let (file_mode, dir_mode) = if cfg!(unix) {
        (Some(0o600), Some(0o750))
    } else {
        (None, None)
    };
    assert_eq!(by("a/one.txt").mode, file_mode);
    assert_eq!(by("b").mode, dir_mode);
    assert!(by("a/one.txt").mtime_ms.is_some());
}

#[test]
fn walking_a_file_or_a_link_reports_just_that() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("f.txt");
    std::fs::write(&f, b"abc").unwrap();
    let entries = walk(&f).unwrap();
    assert_eq!(summary(&entries), [(String::new(), EntryKind::File)]);
    assert_eq!(entries[0].size, 3);

    // The item itself being a link is reported, not followed.
    let l = dir.path().join("l");
    crate::paths::symlink(dir.path(), &l).unwrap();
    let entries = walk(&l).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].is_symlink && entries[0].kind == EntryKind::Other);

    assert_eq!(
        walk(&dir.path().join("nope")).unwrap_err().code,
        ErrorCode::NotFound
    );
    let internal = dir.path().join(".keepnet-partial-x");
    std::fs::write(&internal, b"x").unwrap();
    assert_eq!(walk(&internal).unwrap_err().code, ErrorCode::InvalidRequest);
    assert_eq!(
        walk_tree("relative", &mut |_| true).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
}

// Unix-only: needs a folder made unreadable with Unix permission modes.
#[cfg(unix)]
#[test]
fn a_folder_that_cant_be_listed_is_reported_with_its_error() {
    // Root ignores permission bits.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("t");
    std::fs::create_dir_all(root.join("locked")).unwrap();
    std::fs::write(root.join("locked/hidden.txt"), b"h").unwrap();
    std::fs::write(root.join("ok.txt"), b"o").unwrap();
    std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let entries = walk(&root).unwrap();
    std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        summary(&entries),
        [
            (String::new(), EntryKind::Dir),
            ("locked".into(), EntryKind::Dir),
            ("ok.txt".into(), EntryKind::File),
        ]
    );
    let locked = entries.iter().find(|e| e.rel == "locked").unwrap();
    assert_eq!(
        locked.error.as_ref().map(|e| e.code),
        Some(ErrorCode::PermissionDenied)
    );
    assert!(entries.iter().filter(|e| e.error.is_some()).count() == 1);
}

#[test]
fn a_big_tree_comes_in_chunks_of_at_most_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("big");
    std::fs::create_dir(&root).unwrap();
    let total = TREE_CHUNK_ENTRIES * 2 + 37;
    for i in 0..total - 1 {
        std::fs::write(root.join(format!("f{i:05}")), b"").unwrap();
    }
    let mut sizes = Vec::new();
    walk_tree(&wire(&root), &mut |chunk| {
        sizes.push(chunk.len());
        true
    })
    .unwrap();
    assert_eq!(sizes, [TREE_CHUNK_ENTRIES, TREE_CHUNK_ENTRIES, 37]);
    // The consumer can stop the walk.
    let mut seen = 0;
    let finished = walk_tree(&wire(&root), &mut |chunk| {
        seen += chunk.len();
        false
    })
    .unwrap();
    assert!(!finished);
    assert_eq!(seen, TREE_CHUNK_ENTRIES);
}

#[tokio::test]
async fn tree_frames_end_with_more_false_and_the_error_goes_in_the_last_frame() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("t");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a"), b"1").unwrap();
    let (out, mut rx) = mpsc::channel(16);
    tree_every(&out, 3, wire(&root), Duration::from_secs(5)).await;
    let f = decode(rx.recv().await.unwrap());
    assert!(!f.more && f.id == 3);
    match f.result {
        ResponseResult::Ok(AgentResponse::Tree { entries }) => {
            assert_eq!(entries.len(), 2);
        }
        other => panic!("{other:?}"),
    }
    tree_every(
        &out,
        4,
        wire(&dir.path().join("missing")),
        Duration::from_secs(5),
    )
    .await;
    let f = decode(rx.recv().await.unwrap());
    assert!(!f.more);
    match f.result {
        ResponseResult::Err(e) => assert_eq!(e.code, ErrorCode::NotFound),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_silent_walk_sends_keepalive_frames() {
    let (out, mut out_rx) = mpsc::channel(16);
    let (tx, rx) = mpsc::channel(2);
    let entry = |rel: &str| TreeEntry {
        rel: rel.into(),
        kind: EntryKind::File,
        size: 0,
        mtime_ms: None,
        mode: None,
        is_symlink: false,
        error: None,
    };
    let producer = tokio::spawn(async move {
        tx.send(Ok(Walk::Chunk(vec![entry("a")]))).await.unwrap();
        // A silent stretch much longer than the keepalive period.
        tokio::time::sleep(Duration::from_millis(150)).await;
        tx.send(Ok(Walk::Chunk(vec![entry("b")]))).await.unwrap();
        tx.send(Ok(Walk::End)).await.unwrap();
    });
    forward_tree(&out, 9, rx, Duration::from_millis(30)).await;
    producer.await.unwrap();
    let mut frames = Vec::new();
    while let Ok(m) = out_rx.try_recv() {
        frames.push(decode(m));
    }
    let rels = |f: &ResponseFrame| match &f.result {
        ResponseResult::Ok(AgentResponse::Tree { entries }) => {
            entries.iter().map(|e| e.rel.clone()).collect::<Vec<_>>()
        }
        other => panic!("unexpected {other:?}"),
    };
    assert!(frames.len() >= 3, "{} frames", frames.len());
    assert!(frames[..frames.len() - 1].iter().all(|f| f.more));
    let last = frames.last().unwrap();
    assert!(!last.more);
    assert_eq!(rels(last), ["b"]);
    let all: Vec<String> = frames.iter().flat_map(rels).collect();
    assert_eq!(all, ["a", "b"]);
    assert!(frames.iter().any(|f| f.more && rels(f).is_empty()));

    // A walker that died without saying so is an error, never an empty tree.
    let (tx, rx) = mpsc::channel(2);
    drop(tx);
    forward_tree(&out, 10, rx, Duration::from_millis(30)).await;
    match decode(out_rx.recv().await.unwrap()).result {
        ResponseResult::Err(e) => assert_eq!(e.code, ErrorCode::Internal),
        other => panic!("{other:?}"),
    }
}

// --- A copy, end to end -----------------------------------------------------

async fn write_call(rig: &Rig, req: WriteRequest) -> Result<WriteResponse, ErrorBody> {
    let (out, mut rx) = mpsc::channel(256);
    write_handle(&rig.ctx, &out, 6, req).await;
    drop(out);
    let mut last = None;
    while let Some(m) = rx.recv().await {
        last = Some(decode(m));
    }
    match last.unwrap().result {
        ResponseResult::Ok(AgentResponse::Write(r)) => Ok(r),
        ResponseResult::Err(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn both_sides_agree_on_the_digest_across_a_resume() {
    let rig = rig().await;
    let data = bytes(1_500_000);
    let source = rig.root.join("src.bin");
    std::fs::write(&source, &data).unwrap();
    let base = baseline(&source);
    let dest = rig.root.join("out/dest.bin");
    let rid = "receive-0123456789abcdef".to_string();

    let open = write_call(
        &rig,
        WriteRequest::ReceiveOpen {
            receive_id: rid.clone(),
            path: wire(&dest),
            kind: EntryKind::File,
            size: base.size,
            conflict: ConflictMode::Ask,
        },
    )
    .await
    .unwrap();
    assert_eq!(open, WriteResponse::ReceiveState { offset: 0 });

    // First attempt: the source sends everything, but the destination only
    // keeps the first 600 000 bytes (a dropped connection).
    let first = call(&rig, read_request("a1", &source, 0, Some(base))).await;
    let (source_digest, _) = digest(final_hash(&first));
    let sent = rig.hub.body("a1").unwrap();
    rig.hub
        .state
        .bodies
        .lock()
        .unwrap()
        .insert("a1-cut".into(), sent[..600_000].to_vec());
    let r = write_call(
        &rig,
        WriteRequest::ReceiveChunk {
            receive_id: rid.clone(),
            path: wire(&dest),
            rel: String::new(),
            transfer_id: "a1-cut".into(),
            offset: 0,
            length: 600_000,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        r,
        WriteResponse::ReceiveHashed {
            offset: 600_000,
            blake3: digest_of(&data[..600_000]),
        }
    );

    // The next attempt asks for the length and both sides rehash the prefix.
    let WriteResponse::ReceiveState { offset } = write_call(
        &rig,
        WriteRequest::ReceiveStatus {
            receive_id: rid.clone(),
            path: wire(&dest),
            rel: String::new(),
        },
    )
    .await
    .unwrap() else {
        panic!("expected a state")
    };
    assert_eq!(offset, 600_000);
    let second = call(&rig, read_request("a2", &source, offset, Some(base))).await;
    let (second_digest, _) = digest(final_hash(&second));
    assert_eq!(second_digest, source_digest);
    // Hand the body over as the pull of the same id.
    let WriteResponse::ReceiveHashed {
        offset: end,
        blake3: dest_digest,
    } = write_call(
        &rig,
        WriteRequest::ReceiveChunk {
            receive_id: rid.clone(),
            path: wire(&dest),
            rel: String::new(),
            transfer_id: "a2".into(),
            offset,
            length: base.size - offset,
        },
    )
    .await
    .unwrap()
    else {
        panic!("expected a digest")
    };
    assert_eq!(end, base.size);
    assert_eq!(dest_digest, source_digest);
    assert_eq!(dest_digest, digest_of(&data));

    let done = write_call(
        &rig,
        WriteRequest::ReceiveFinish {
            receive_id: rid,
            path: wire(&dest),
            size: base.size,
            mtime_ms: base.mtime_ms,
            mode: Some(0o640),
            conflict: ConflictMode::Ask,
        },
    )
    .await
    .unwrap();
    let WriteResponse::Done { entry } = done else {
        panic!("expected done")
    };
    assert_eq!((entry.size, entry.mtime_ms), (base.size, base.mtime_ms));
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    // The mode is sent either way, but only Unix applies it.
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&dest).unwrap().permissions().mode() & 0o7777,
        0o640
    );
}
