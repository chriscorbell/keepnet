//! Upload and quick-edit tests: a tiny in-process "hub" serves the pull
//! endpoint, everything else runs against real temp folders.

use super::*;
use crate::ops::write::guard::WriteGuard;
use crate::ops::write::trash::TrashConfig;
use crate::paths::symlink;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use futures_util::stream;
use keepnet_proto::EntryKind;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What the fake hub does for one transfer id.
#[derive(Clone)]
pub(crate) enum Offer {
    /// The bytes, then the end of the body.
    Bytes(Vec<u8>),
    /// The bytes, then the connection breaks.
    Break(Vec<u8>),
    /// The bytes, then silence.
    Stall(Vec<u8>),
    /// Silence for a while (the hub's source is still rehashing), then the
    /// bytes and the end of the body.
    Late(Duration, Vec<u8>),
    /// 410: the hub no longer has it.
    Gone,
}

type Offers = Arc<Mutex<HashMap<String, Offer>>>;

#[derive(Clone)]
struct HubState {
    offers: Offers,
    credential: String,
    hits: Arc<AtomicUsize>,
}

/// A stand-in for the hub's `GET /api/agent/v1/pull/{id}`.
pub(crate) struct FakeHub {
    addr: SocketAddr,
    offers: Offers,
    pub hits: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeHub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn pull_handler(
    State(st): State<HubState>,
    AxPath(id): AxPath<String>,
    headers: HeaderMap,
) -> Response {
    st.hits.fetch_add(1, Ordering::SeqCst);
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        == Some(format!("Bearer {}", st.credential).as_str());
    if !authorized {
        return reply_status(StatusCode::UNAUTHORIZED);
    }
    let offer = st.offers.lock().unwrap().get(&id).cloned();
    match offer {
        None | Some(Offer::Gone) => reply_status(StatusCode::GONE),
        Some(Offer::Bytes(b)) => Response::new(Body::from(b)),
        Some(Offer::Break(b)) => {
            // The bytes get on the wire first; the break comes a moment later.
            let first = stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(b))]);
            let breakage = stream::once(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                Err(std::io::Error::other("connection broke"))
            });
            Response::new(Body::from_stream(first.chain(breakage)))
        }
        Some(Offer::Late(wait, b)) => {
            let late = stream::once(async move {
                tokio::time::sleep(wait).await;
                Ok::<_, std::io::Error>(Bytes::from(b))
            });
            Response::new(Body::from_stream(late))
        }
        Some(Offer::Stall(b)) => {
            let first = stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(b))]);
            Response::new(Body::from_stream(first.chain(stream::pending())))
        }
    }
}

fn reply_status(code: StatusCode) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

impl FakeHub {
    pub(crate) async fn start(credential: &str) -> FakeHub {
        let offers: Offers = Arc::default();
        let hits = Arc::new(AtomicUsize::new(0));
        let state = HubState {
            offers: offers.clone(),
            credential: credential.to_string(),
            hits: hits.clone(),
        };
        let app = Router::new()
            .route("/api/agent/v1/pull/{transfer_id}", get(pull_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        FakeHub {
            addr,
            offers,
            hits,
            task,
        }
    }

    pub(crate) fn offer(&self, id: &str, offer: Offer) {
        self.offers.lock().unwrap().insert(id.to_string(), offer);
    }

    pub(crate) fn endpoints(&self) -> HubEndpoints {
        HubEndpoints::parse(&format!("http://{}", self.addr), true).unwrap()
    }
}

const CRED: &str = "kac_test.secret";
const UP: &str = "upload-0123456789abcdef";

struct Env {
    _dir: tempfile::TempDir,
    /// Where the files live.
    root: PathBuf,
    /// The trash root (outside `root`).
    trash_root: PathBuf,
    ctx: Arc<WriteCtx>,
    hub: FakeHub,
    http: reqwest::Client,
    endpoints: HubEndpoints,
}

impl Env {
    async fn new() -> Env {
        Self::with_read_only(|_| Vec::new()).await
    }

    async fn with_read_only(ro: impl FnOnce(&Path) -> Vec<PathBuf>) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("files");
        let trash_root = base.join("trash");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&trash_root).unwrap();
        let ro: Vec<String> = ro(&root)
            .iter()
            .map(|p| p.to_str().unwrap().to_string())
            .collect();
        let ctx = Arc::new(WriteCtx {
            guard: WriteGuard::with_case(&ro, false).unwrap(),
            trash: TrashConfig {
                roots: vec![trash_root.clone()],
                home: None,
                roots_only: true,
            },
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Default::default(),
        });
        let hub = FakeHub::start(CRED).await;
        let endpoints = hub.endpoints();
        Env {
            _dir: dir,
            root,
            trash_root,
            ctx,
            hub,
            http: crate::tls::http_client(crate::tls::client_config(None).unwrap()).unwrap(),
            endpoints,
        }
    }

    fn puller(&self) -> Puller<'_> {
        Puller::new(&self.http, &self.endpoints, CRED)
    }

    fn wire(&self, name: &str) -> String {
        format!("{}/{name}", crate::paths::wire(&self.root))
    }

    async fn open(
        &self,
        name: &str,
        size: u64,
        mode: ConflictMode,
    ) -> Result<WriteResponse, ErrorBody> {
        open(&self.ctx, UP, &self.wire(name), size, mode, &Work::new())
            .await
            .map(|(r, _)| r)
    }

    async fn chunk(
        &self,
        name: &str,
        transfer: &str,
        offset: u64,
        length: u64,
    ) -> Result<WriteResponse, ErrorBody> {
        chunk(
            &self.ctx,
            &self.puller(),
            UP,
            &self.wire(name),
            transfer,
            offset,
            length,
            &Work::new(),
        )
        .await
    }

    async fn finish(
        &self,
        name: &str,
        size: u64,
        mode: ConflictMode,
    ) -> Result<WriteResponse, ErrorBody> {
        finish(
            &self.ctx,
            UP,
            &self.wire(name),
            size,
            None,
            mode,
            &Work::new(),
        )
        .await
    }

    fn partial(&self, name: &str) -> PathBuf {
        self.root
            .join(name)
            .with_file_name(format!(".keepnet-partial-{UP}"))
    }

    fn partials_in(&self, dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".keepnet-partial"))
            .collect()
    }
}

fn offset(r: Result<WriteResponse, ErrorBody>) -> u64 {
    match r.unwrap() {
        WriteResponse::UploadState { offset } => offset,
        other => panic!("expected an upload state, got {other:?}"),
    }
}

fn done(r: Result<WriteResponse, ErrorBody>) -> keepnet_proto::FileEntry {
    match r.unwrap() {
        WriteResponse::Done { entry } => entry,
        other => panic!("expected done, got {other:?}"),
    }
}

fn code(r: Result<WriteResponse, ErrorBody>) -> ErrorCode {
    r.unwrap_err().code
}

#[tokio::test]
async fn a_whole_upload_in_chunks_lands_atomically() {
    let env = Env::new().await;
    let data: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
    env.hub.offer("t1", Offer::Bytes(data[..6000].to_vec()));
    env.hub.offer("t2", Offer::Bytes(data[6000..].to_vec()));

    assert_eq!(
        offset(env.open("big.bin", 10_000, ConflictMode::Ask).await),
        0
    );
    assert!(env.partial("big.bin").exists());
    assert!(!env.root.join("big.bin").exists());

    assert_eq!(offset(env.chunk("big.bin", "t1", 0, 6000).await), 6000);
    assert!(
        !env.root.join("big.bin").exists(),
        "nothing at the target before finish"
    );
    assert_eq!(offset(env.chunk("big.bin", "t2", 6000, 4000).await), 10_000);
    assert_eq!(
        offset(status(&env.ctx, UP, &env.wire("big.bin")).await),
        10_000
    );

    let finished = finish(
        &env.ctx,
        UP,
        &env.wire("big.bin"),
        10_000,
        Some(1_500_000_000_123),
        ConflictMode::Ask,
        &Work::new(),
    )
    .await;
    let entry = done(finished);
    assert_eq!((entry.name.as_str(), entry.size), ("big.bin", 10_000));
    assert_eq!(entry.mtime_ms, Some(1_500_000_000_123));
    assert_eq!(std::fs::read(env.root.join("big.bin")).unwrap(), data);
    assert!(
        env.partials_in(&env.root).is_empty(),
        "the partial was renamed away"
    );
}

#[tokio::test]
async fn an_empty_file_uploads_without_pulling_anything() {
    let env = Env::new().await;
    assert_eq!(offset(env.open("empty", 0, ConflictMode::Ask).await), 0);
    let entry = done(env.finish("empty", 0, ConflictMode::Ask).await);
    assert_eq!(entry.size, 0);
    assert!(env.root.join("empty").is_file());
    assert_eq!(env.hub.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_chunk_that_stops_early_resumes_from_what_arrived() {
    let env = Env::new().await;
    let data: Vec<u8> = (0..100u8).collect();
    env.open("f.bin", 100, ConflictMode::Ask).await.unwrap();

    // The hub only delivers 40 of the 60 bytes it promised.
    env.hub.offer("short", Offer::Bytes(data[..40].to_vec()));
    let err = env.chunk("f.bin", "short", 0, 60).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Io, "{err:?}");
    assert!(err.message.contains("40 of 60"), "{}", err.message);
    // What arrived is on disk, and the status says so.
    assert_eq!(offset(status(&env.ctx, UP, &env.wire("f.bin")).await), 40);
    assert_eq!(std::fs::metadata(env.partial("f.bin")).unwrap().len(), 40);
    assert!(!env.root.join("f.bin").exists());

    // A connection that breaks mid-body keeps what came before.
    env.hub.offer("broken", Offer::Break(data[40..70].to_vec()));
    let err = env.chunk("f.bin", "broken", 40, 60).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Io);
    assert_eq!(offset(status(&env.ctx, UP, &env.wire("f.bin")).await), 70);

    // Finishing now is refused: the upload isn't complete.
    assert_eq!(
        code(env.finish("f.bin", 100, ConflictMode::Ask).await),
        ErrorCode::InvalidRequest
    );
    assert!(!env.root.join("f.bin").exists());

    // Resume from the partial's length: the right bytes end up in the file.
    env.hub.offer("rest", Offer::Bytes(data[70..].to_vec()));
    assert_eq!(offset(env.chunk("f.bin", "rest", 70, 30).await), 100);
    done(env.finish("f.bin", 100, ConflictMode::Ask).await);
    assert_eq!(std::fs::read(env.root.join("f.bin")).unwrap(), data);
}

#[tokio::test]
async fn reopening_an_upload_reports_how_far_it_got() {
    let env = Env::new().await;
    env.hub.offer("t", Offer::Bytes(vec![7; 25]));
    env.open("r.bin", 100, ConflictMode::Ask).await.unwrap();
    env.chunk("r.bin", "t", 0, 25).await.unwrap();
    // The browser came back (a new request, the same upload id).
    assert_eq!(offset(env.open("r.bin", 100, ConflictMode::Ask).await), 25);
    // A partial longer than the file it was started for is not trusted.
    assert_eq!(offset(env.open("r.bin", 10, ConflictMode::Ask).await), 0);
    assert_eq!(std::fs::metadata(env.partial("r.bin")).unwrap().len(), 0);
}

#[tokio::test]
async fn chunks_must_start_where_the_partial_ends() {
    let env = Env::new().await;
    env.hub.offer("a", Offer::Bytes(vec![1; 10]));
    env.hub.offer("b", Offer::Bytes(vec![2; 10]));
    env.open("o.bin", 30, ConflictMode::Ask).await.unwrap();
    env.chunk("o.bin", "a", 0, 10).await.unwrap();
    let hits = env.hub.hits.load(Ordering::SeqCst);

    for wrong in [0, 5, 20] {
        let err = env.chunk("o.bin", "b", wrong, 10).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::RangeNotSatisfiable, "{wrong}");
        assert!(
            err.message.contains("expected offset 10"),
            "{}",
            err.message
        );
    }
    // Refused before any bytes were fetched, and nothing was written.
    assert_eq!(env.hub.hits.load(Ordering::SeqCst), hits);
    assert_eq!(std::fs::metadata(env.partial("o.bin")).unwrap().len(), 10);
    // No partial at all: not found.
    let err = chunk(
        &env.ctx,
        &env.puller(),
        "upload-fedcba9876543210",
        &env.wire("o.bin"),
        "b",
        0,
        10,
        &Work::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn requests_for_one_upload_never_run_at_the_same_time() {
    let env = Env::new().await;
    env.hub.offer("a", Offer::Bytes(vec![1; 10]));
    env.open("c.bin", 20, ConflictMode::Ask).await.unwrap();
    // Two requests race for the same offset: one wins, the other is told
    // where the partial really ends.
    let (x, y) = tokio::join!(
        env.chunk("c.bin", "a", 0, 10),
        env.chunk("c.bin", "a", 0, 10)
    );
    let mut results = [x, y];
    results.sort_by_key(Result::is_err);
    assert_eq!(offset(results[0].clone()), 10);
    let err = results[1].clone().unwrap_err();
    assert_eq!(err.code, ErrorCode::RangeNotSatisfiable);
    assert_eq!(std::fs::metadata(env.partial("c.bin")).unwrap().len(), 10);
    // The lock table doesn't grow.
    assert_eq!(env.ctx.uploads.len(), 0);
}

#[tokio::test]
async fn a_stalled_hub_times_out_and_keeps_what_arrived() {
    let env = Env::new().await;
    env.hub.offer("s", Offer::Stall(vec![9; 12]));
    env.open("s.bin", 100, ConflictMode::Ask).await.unwrap();
    let mut pull = env.puller();
    pull.idle = Duration::from_millis(150);
    let work = Work::new();
    let err = chunk(&env.ctx, &pull, UP, &env.wire("s.bin"), "s", 0, 100, &work)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout);
    assert_eq!(work.bytes_done(), 12);
    assert_eq!(work.bytes_total(), Some(100));
    assert_eq!(offset(status(&env.ctx, UP, &env.wire("s.bin")).await), 12);
}

#[tokio::test]
async fn a_cancelled_chunk_leaves_a_consistent_partial() {
    let env = Env::new().await;
    env.hub.offer("s", Offer::Stall(vec![5; 4096]));
    env.open("x.bin", 10_000, ConflictMode::Ask).await.unwrap();
    // The request future is dropped while bytes are still due (the hub's
    // `Cancel` aborts the task).
    let cancelled = tokio::time::timeout(
        Duration::from_millis(300),
        chunk(
            &env.ctx,
            &env.puller(),
            UP,
            &env.wire("x.bin"),
            "s",
            0,
            10_000,
            &Work::new(),
        ),
    )
    .await;
    assert!(cancelled.is_err());
    // The lock was released, and the next chunk can start where the partial
    // really ends.
    let len = offset(status(&env.ctx, UP, &env.wire("x.bin")).await);
    assert!(len <= 4096);
    env.hub.offer("r", Offer::Bytes(vec![6; 10]));
    assert_eq!(offset(env.chunk("x.bin", "r", len, 10).await), len + 10);
    assert!(!env.root.join("x.bin").exists());
}

#[tokio::test]
async fn the_hub_refusing_or_dropping_the_bytes_fails_the_chunk() {
    let env = Env::new().await;
    env.open("g.bin", 10, ConflictMode::Ask).await.unwrap();
    env.hub.offer("gone", Offer::Gone);
    let err = env.chunk("g.bin", "gone", 0, 10).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Io);
    assert!(err.message.contains("410"), "{}", err.message);
    // An unknown transfer is the same as a dropped one.
    assert_eq!(
        code(env.chunk("g.bin", "never-offered", 0, 10).await),
        ErrorCode::Io
    );
    // Wrong credential.
    env.hub.offer("ok", Offer::Bytes(vec![0; 10]));
    let bad = Puller::new(&env.http, &env.endpoints, "wrong");
    let err = chunk(
        &env.ctx,
        &bad,
        UP,
        &env.wire("g.bin"),
        "ok",
        0,
        10,
        &Work::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Io);
    assert!(err.message.contains("401"), "{}", err.message);
    assert_eq!(std::fs::metadata(env.partial("g.bin")).unwrap().len(), 0);
    // An empty transfer id.
    assert_eq!(
        code(env.chunk("g.bin", "", 0, 10).await),
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn extra_bytes_from_the_hub_are_ignored() {
    let env = Env::new().await;
    env.hub.offer("long", Offer::Bytes(vec![3; 50]));
    env.open("l.bin", 10, ConflictMode::Ask).await.unwrap();
    assert_eq!(offset(env.chunk("l.bin", "long", 0, 10).await), 10);
    assert_eq!(std::fs::metadata(env.partial("l.bin")).unwrap().len(), 10);
}

#[tokio::test]
async fn an_interrupted_upload_never_touches_the_existing_file() {
    let env = Env::new().await;
    std::fs::write(env.root.join("doc.txt"), b"precious old content").unwrap();
    env.hub.offer("t", Offer::Break(vec![b'n'; 5]));
    // `replace` is applied at finish: opening and chunking leave the file alone.
    env.open("doc.txt", 100, ConflictMode::Replace)
        .await
        .unwrap();
    env.chunk("doc.txt", "t", 0, 100).await.unwrap_err();
    assert_eq!(
        std::fs::read(env.root.join("doc.txt")).unwrap(),
        b"precious old content"
    );
    // Finishing an incomplete upload is refused, and the target is intact.
    assert_eq!(
        code(env.finish("doc.txt", 100, ConflictMode::Replace).await),
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        std::fs::read(env.root.join("doc.txt")).unwrap(),
        b"precious old content"
    );
    // Aborting removes the partial and still leaves the target alone.
    assert_eq!(
        abort(&env.ctx, UP, &env.wire("doc.txt")).await.unwrap(),
        WriteResponse::Ack
    );
    assert!(env.partials_in(&env.root).is_empty());
    assert_eq!(
        std::fs::read(env.root.join("doc.txt")).unwrap(),
        b"precious old content"
    );
    // Aborting again is fine.
    assert_eq!(
        abort(&env.ctx, UP, &env.wire("doc.txt")).await.unwrap(),
        WriteResponse::Ack
    );
}

#[tokio::test]
async fn open_creates_missing_parent_folders_and_names_the_topmost() {
    let env = Env::new().await;
    std::fs::create_dir(env.root.join("have")).unwrap();
    let (r, created) = open(
        &env.ctx,
        UP,
        &env.wire("have/new/deeper/f.txt"),
        3,
        ConflictMode::Ask,
        &Work::new(),
    )
    .await
    .unwrap();
    assert_eq!(r, WriteResponse::UploadState { offset: 0 });
    assert_eq!(created, Some(env.wire("have/new")));
    assert!(env.root.join("have/new/deeper").is_dir());
    assert!(env.partial("have/new/deeper/f.txt").exists());
    // Nothing missing: nothing reported.
    let (_, created) = open(
        &env.ctx,
        "upload-2222222222222222",
        &env.wire("have/g.txt"),
        3,
        ConflictMode::Ask,
        &Work::new(),
    )
    .await
    .unwrap();
    assert_eq!(created, None);
    // A file in the way of a folder.
    std::fs::write(env.root.join("blocker"), b"x").unwrap();
    let err = env
        .open("blocker/f.txt", 1, ConflictMode::Ask)
        .await
        .unwrap_err();
    assert!(
        matches!(err.code, ErrorCode::NotADirectory | ErrorCode::Io),
        "{err:?}"
    );
}

#[tokio::test]
async fn conflicts_at_open_follow_the_mode() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"existing").unwrap();
    match env.open("a.txt", 5, ConflictMode::Ask).await.unwrap() {
        WriteResponse::Conflict { existing } => {
            assert_eq!((existing.name.as_str(), existing.size), ("a.txt", 8))
        }
        other => panic!("{other:?}"),
    }
    match env.open("a.txt", 5, ConflictMode::Skip).await.unwrap() {
        WriteResponse::Skipped { existing } => assert_eq!(existing.path, env.wire("a.txt")),
        other => panic!("{other:?}"),
    }
    // Nothing was created for either.
    assert!(env.partials_in(&env.root).is_empty());
    // `replace` and `keep_both` go ahead: they are applied at finish.
    for mode in [ConflictMode::Replace, ConflictMode::KeepBoth] {
        assert_eq!(offset(env.open("a.txt", 5, mode).await), 0, "{mode:?}");
    }
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"existing");
}

#[tokio::test]
async fn finish_applies_the_conflict_mode() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"existing").unwrap();
    env.hub.offer("t", Offer::Bytes(b"hello".to_vec()));
    env.open("a.txt", 5, ConflictMode::KeepBoth).await.unwrap();
    env.chunk("a.txt", "t", 0, 5).await.unwrap();

    // The name got taken in the meantime and the mode is `ask`: the partial
    // stays so the client can pick again.
    match env.finish("a.txt", 5, ConflictMode::Ask).await.unwrap() {
        WriteResponse::Conflict { existing } => assert_eq!(existing.size, 8),
        other => panic!("{other:?}"),
    }
    assert!(env.partial("a.txt").exists());
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"existing");

    // keep_both: the first free numbered name.
    std::fs::write(env.root.join("a (1).txt"), b"taken too").unwrap();
    let entry = done(env.finish("a.txt", 5, ConflictMode::KeepBoth).await);
    assert_eq!(entry.name, "a (2).txt");
    assert_eq!(std::fs::read(env.root.join("a (2).txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"existing");
    assert_eq!(
        std::fs::read(env.root.join("a (1).txt")).unwrap(),
        b"taken too"
    );
    assert!(env.partials_in(&env.root).is_empty());
}

#[tokio::test]
async fn finish_with_skip_removes_the_partial_and_changes_nothing() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"existing").unwrap();
    env.hub.offer("t", Offer::Bytes(b"hello".to_vec()));
    env.open("a.txt", 5, ConflictMode::Replace).await.unwrap();
    env.chunk("a.txt", "t", 0, 5).await.unwrap();
    match env.finish("a.txt", 5, ConflictMode::Skip).await.unwrap() {
        WriteResponse::Skipped { existing } => assert_eq!(existing.size, 8),
        other => panic!("{other:?}"),
    }
    assert!(env.partials_in(&env.root).is_empty());
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"existing");
}

#[tokio::test]
async fn finish_with_replace_sends_the_old_file_to_the_trash() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"old version").unwrap();
    env.hub.offer("t", Offer::Bytes(b"new!".to_vec()));
    env.open("a.txt", 4, ConflictMode::Replace).await.unwrap();
    env.chunk("a.txt", "t", 0, 4).await.unwrap();
    let entry = done(env.finish("a.txt", 4, ConflictMode::Replace).await);
    assert_eq!(entry.path, env.wire("a.txt"));
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"new!");
    // The old content is still around, in the trash.
    let found = walk_files(&env.trash_root)
        .into_iter()
        .any(|p| std::fs::read(&p).is_ok_and(|b| b == b"old version"));
    assert!(found, "the replaced file isn't in the trash");
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk_files(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[tokio::test]
async fn finish_without_a_trash_keeps_everything_when_replacing() {
    let env = Env::new().await;
    let no_trash = Arc::new(WriteCtx {
        guard: WriteGuard::with_case(&[], false).unwrap(),
        trash: TrashConfig {
            roots: vec![],
            home: None,
            roots_only: true,
        },
        uploads: UploadLocks::default(),
        receipts: Default::default(),
        partials: Default::default(),
    });
    std::fs::write(env.root.join("a.txt"), b"old").unwrap();
    env.hub.offer("t", Offer::Bytes(b"new".to_vec()));
    open(
        &no_trash,
        UP,
        &env.wire("a.txt"),
        3,
        ConflictMode::Replace,
        &Work::new(),
    )
    .await
    .unwrap();
    chunk(
        &no_trash,
        &env.puller(),
        UP,
        &env.wire("a.txt"),
        "t",
        0,
        3,
        &Work::new(),
    )
    .await
    .unwrap();
    let err = finish(
        &no_trash,
        UP,
        &env.wire("a.txt"),
        3,
        None,
        ConflictMode::Replace,
        &Work::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::CannotTrash);
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"old");
    assert!(env.partial("a.txt").exists());
}

#[tokio::test]
async fn read_only_paths_are_enforced_for_every_upload_request() {
    let env = Env::with_read_only(|root| vec![root.join("ro")]).await;
    std::fs::create_dir(env.root.join("ro")).unwrap();
    symlink(env.root.join("ro"), env.root.join("alias")).unwrap();
    env.hub.offer("t", Offer::Bytes(vec![0; 3]));
    for target in [
        "ro/a.txt",
        "ro/new/dir/a.txt",
        "alias/a.txt",
        "alias/new/a.txt",
    ] {
        assert_eq!(
            code(env.open(target, 3, ConflictMode::Ask).await),
            ErrorCode::ReadOnlyPath,
            "{target}"
        );
        assert_eq!(
            code(env.chunk(target, "t", 0, 3).await),
            ErrorCode::ReadOnlyPath,
            "{target}"
        );
        assert_eq!(
            code(env.finish(target, 3, ConflictMode::Ask).await),
            ErrorCode::ReadOnlyPath,
            "{target}"
        );
        assert_eq!(
            code(status(&env.ctx, UP, &env.wire(target)).await),
            ErrorCode::ReadOnlyPath,
            "{target}"
        );
        assert_eq!(
            code(abort(&env.ctx, UP, &env.wire(target)).await),
            ErrorCode::ReadOnlyPath,
            "{target}"
        );
        let r = write_file(
            &env.ctx,
            &env.puller(),
            &env.wire(target),
            "t",
            3,
            None,
            &Work::new(),
        )
        .await;
        assert_eq!(code(r), ErrorCode::ReadOnlyPath, "{target}");
    }
    // Nothing was created anywhere, not even folders.
    assert_eq!(std::fs::read_dir(env.root.join("ro")).unwrap().count(), 0);
    assert_eq!(env.hub.hits.load(Ordering::SeqCst), 0);
    // An unrelated folder is fine.
    assert_eq!(
        offset(env.open("fine/a.txt", 3, ConflictMode::Ask).await),
        0
    );
}

#[tokio::test]
async fn reserved_names_and_bad_ids_are_refused() {
    let env = Env::new().await;
    for name in [
        ".keepnet-trash/x",
        ".keepnet-partial-abc",
        "d/.Keepnet-Partial-1/f",
    ] {
        assert_eq!(
            code(env.open(name, 1, ConflictMode::Ask).await),
            ErrorCode::InvalidRequest,
            "{name}"
        );
    }
    for bad in [
        "short",
        "has/slash/in/it/0123456789",
        "../../etc/passwd-0123456789",
    ] {
        let r = open(
            &env.ctx,
            bad,
            &env.wire("x"),
            1,
            ConflictMode::Ask,
            &Work::new(),
        )
        .await;
        assert_eq!(r.unwrap_err().code, ErrorCode::InvalidRequest, "{bad}");
        assert_eq!(
            code(status(&env.ctx, bad, &env.wire("x")).await),
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            code(abort(&env.ctx, bad, &env.wire("x")).await),
            ErrorCode::InvalidRequest
        );
    }
    assert_eq!(
        code(env.open("../escape", 1, ConflictMode::Ask).await),
        ErrorCode::InvalidRequest
    );
    let err = status(&env.ctx, UP, &env.wire("never-opened"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn a_planted_symlink_at_the_partial_name_is_not_followed() {
    let env = Env::new().await;
    let victim = env.root.join("victim.txt");
    std::fs::write(&victim, b"do not touch").unwrap();
    symlink(&victim, env.partial("f.bin")).unwrap();
    let err = env.open("f.bin", 5, ConflictMode::Ask).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
    assert_eq!(std::fs::read(&victim).unwrap(), b"do not touch");
}

// ---- WriteFile ----

fn mtime_of(p: &Path) -> i64 {
    crate::ops::fs::mtime_ms(&std::fs::metadata(p).unwrap()).unwrap()
}

#[tokio::test]
async fn a_quick_edit_replaces_the_file_atomically_and_keeps_its_permissions() {
    let env = Env::new().await;
    let f = env.root.join("notes.txt");
    std::fs::write(&f, b"first draft").unwrap();
    // Permission modes exist on Unix only.
    #[cfg(unix)]
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
    env.hub
        .offer("e", Offer::Bytes(b"second draft, longer".to_vec()));
    let expect = FileBaseline {
        size: 11,
        mtime_ms: Some(mtime_of(&f)),
    };
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("notes.txt"),
        "e",
        20,
        Some(expect),
        &Work::new(),
    )
    .await;
    let entry = done(r);
    assert_eq!((entry.name.as_str(), entry.size), ("notes.txt", 20));
    assert_eq!(std::fs::read(&f).unwrap(), b"second draft, longer");
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(env.partials_in(&env.root).is_empty());
}

#[tokio::test]
async fn a_quick_edit_that_fails_leaves_the_old_file_and_no_partial() {
    let env = Env::new().await;
    let f = env.root.join("notes.txt");
    std::fs::write(&f, b"keep me").unwrap();
    let edit = |id: &'static str| {
        let env = &env;
        async move {
            write_file(
                &env.ctx,
                &env.puller(),
                &env.wire("notes.txt"),
                id,
                50,
                None,
                &Work::new(),
            )
            .await
        }
    };
    env.hub.offer("short", Offer::Bytes(vec![b'x'; 10]));
    env.hub.offer("broken", Offer::Break(vec![b'x'; 10]));
    env.hub.offer("gone", Offer::Gone);
    for id in ["short", "broken", "gone", "unknown"] {
        let err = edit(id).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Io, "{id}: {err:?}");
        assert_eq!(std::fs::read(&f).unwrap(), b"keep me", "{id}");
        assert!(env.partials_in(&env.root).is_empty(), "{id}");
    }
}

#[tokio::test]
async fn a_cancelled_quick_edit_cleans_up_its_partial() {
    let env = Env::new().await;
    std::fs::write(env.root.join("n.txt"), b"old").unwrap();
    env.hub.offer("s", Offer::Stall(vec![b'z'; 100]));
    let r = tokio::time::timeout(
        Duration::from_millis(300),
        write_file(
            &env.ctx,
            &env.puller(),
            &env.wire("n.txt"),
            "s",
            1000,
            None,
            &Work::new(),
        ),
    )
    .await;
    assert!(r.is_err(), "the edit was supposed to be stuck");
    assert!(
        env.partials_in(&env.root).is_empty(),
        "{:?}",
        env.partials_in(&env.root)
    );
    assert_eq!(std::fs::read(env.root.join("n.txt")).unwrap(), b"old");
}

#[tokio::test]
async fn a_quick_edit_is_stale_when_the_file_changed_since_it_was_opened() {
    let env = Env::new().await;
    let f = env.root.join("n.txt");
    std::fs::write(&f, b"original").unwrap();
    let baseline = FileBaseline {
        size: 8,
        mtime_ms: Some(mtime_of(&f)),
    };
    env.hub.offer("e", Offer::Bytes(b"edited".to_vec()));
    let attempt = |expect: Option<FileBaseline>| {
        let env = &env;
        async move {
            write_file(
                &env.ctx,
                &env.puller(),
                &env.wire("n.txt"),
                "e",
                6,
                expect,
                &Work::new(),
            )
            .await
        }
    };

    // Same size, different mtime (an editor saved over it).
    std::fs::write(&f, b"changed!").unwrap();
    crate::ops::write::fsutil::set_mtime(&f, baseline.mtime_ms.unwrap() + 5_000).unwrap();
    let err = attempt(Some(baseline)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Stale);
    assert!(err.message.contains("changed on disk"), "{}", err.message);
    assert_eq!(std::fs::read(&f).unwrap(), b"changed!");

    // Different size.
    let err = attempt(Some(FileBaseline {
        size: 99,
        mtime_ms: Some(mtime_of(&f)),
    }))
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Stale);

    // The file is gone.
    std::fs::remove_file(&f).unwrap();
    let err = attempt(Some(baseline)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Stale);
    assert!(!f.exists());
    assert!(env.partials_in(&env.root).is_empty());

    // Without an expectation the file is created.
    done(attempt(None).await);
    assert_eq!(std::fs::read(&f).unwrap(), b"edited");

    // A baseline without an mtime compares sizes only.
    env.hub.offer("e", Offer::Bytes(b"third".to_vec()));
    let ok = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("n.txt"),
        "e",
        5,
        Some(FileBaseline {
            size: 6,
            mtime_ms: None,
        }),
        &Work::new(),
    )
    .await;
    done(ok);
    assert_eq!(std::fs::read(&f).unwrap(), b"third");
}

#[tokio::test]
async fn a_quick_edit_goes_through_a_symlink_to_a_file_and_keeps_the_link() {
    let env = Env::new().await;
    std::fs::write(env.root.join("real.txt"), b"real").unwrap();
    symlink(env.root.join("real.txt"), env.root.join("link.txt")).unwrap();
    env.hub.offer("e", Offer::Bytes(b"edited".to_vec()));
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("link.txt"),
        "e",
        6,
        None,
        &Work::new(),
    )
    .await;
    let entry = done(r);
    assert!(entry.is_symlink);
    assert_eq!(entry.path, env.wire("link.txt"));
    assert_eq!(std::fs::read(env.root.join("real.txt")).unwrap(), b"edited");
    assert!(
        std::fs::symlink_metadata(env.root.join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[tokio::test]
async fn a_quick_edit_through_a_link_into_a_read_only_folder_is_refused() {
    let env = Env::with_read_only(|root| vec![root.join("ro")]).await;
    std::fs::create_dir(env.root.join("ro")).unwrap();
    std::fs::write(env.root.join("ro/secret.txt"), b"protected").unwrap();
    symlink(env.root.join("ro/secret.txt"), env.root.join("sneaky.txt")).unwrap();
    env.hub.offer("e", Offer::Bytes(b"vandal".to_vec()));
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("sneaky.txt"),
        "e",
        6,
        None,
        &Work::new(),
    )
    .await;
    assert_eq!(code(r), ErrorCode::ReadOnlyPath);
    assert_eq!(
        std::fs::read(env.root.join("ro/secret.txt")).unwrap(),
        b"protected"
    );
    assert!(
        std::fs::symlink_metadata(env.root.join("sneaky.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // A dangling link is refused too.
    symlink(env.root.join("missing"), env.root.join("dead.txt")).unwrap();
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("dead.txt"),
        "e",
        6,
        None,
        &Work::new(),
    )
    .await;
    assert_eq!(code(r), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn a_quick_edit_of_a_folder_is_refused() {
    let env = Env::new().await;
    std::fs::create_dir(env.root.join("d")).unwrap();
    env.hub.offer("e", Offer::Bytes(b"x".to_vec()));
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("d"),
        "e",
        1,
        None,
        &Work::new(),
    )
    .await;
    assert_eq!(code(r), ErrorCode::IsADirectory);
    assert!(
        std::fs::read_dir(env.root.join("d"))
            .unwrap()
            .next()
            .is_none()
    );
    // A missing parent folder is not created.
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("nope/f.txt"),
        "e",
        1,
        None,
        &Work::new(),
    )
    .await;
    assert_eq!(code(r), ErrorCode::NotFound);
    assert!(!env.root.join("nope").exists());
    // Reserved names.
    let r = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire(".keepnet-trash"),
        "e",
        1,
        None,
        &Work::new(),
    )
    .await;
    assert_eq!(code(r), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn entries_of_uploads_describe_files() {
    let env = Env::new().await;
    env.hub.offer("t", Offer::Bytes(b"abc".to_vec()));
    env.open("sub/x.txt", 3, ConflictMode::Ask).await.unwrap();
    env.chunk("sub/x.txt", "t", 0, 3).await.unwrap();
    let e = done(env.finish("sub/x.txt", 3, ConflictMode::Ask).await);
    assert_eq!(e.kind, EntryKind::File);
    assert_eq!(e.path, env.wire("sub/x.txt"));
}

#[tokio::test]
async fn names_the_agent_creates_are_validated() {
    let env = Env::new().await;
    std::fs::create_dir(env.root.join("have")).unwrap();
    // The final name.
    for bad in [
        "have/bad\u{1}name.txt".to_string(),
        format!("have/{}", "x".repeat(300)),
    ] {
        let err = env.open(&bad, 1, ConflictMode::Ask).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{bad}");
    }
    // A folder the upload would create.
    let err = env
        .open("have/bad\u{2}dir/f.txt", 1, ConflictMode::Ask)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    assert_eq!(std::fs::read_dir(env.root.join("have")).unwrap().count(), 0);
    // An existing odd name isn't judged: it is replaced like any other
    // (Windows can't hold a name with a control character).
    #[cfg(unix)]
    {
        let odd = env.root.join("have/odd\u{3}name.txt");
        std::fs::write(&odd, b"x").unwrap();
        assert_eq!(
            env.open("have/odd\u{3}name.txt", 1, ConflictMode::Ask)
                .await
                .unwrap(),
            {
                let existing = fsutil::entry_for(&odd, &env.wire("have/odd\u{3}name.txt")).unwrap();
                WriteResponse::Conflict { existing }
            }
        );
    }
    // Finishing checks the name again.
    let err = finish(
        &env.ctx,
        UP,
        &env.wire("have/bad\u{1}name.txt"),
        0,
        None,
        ConflictMode::Ask,
        &Work::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    // A quick edit that would create a file.
    env.hub.offer("n", Offer::Bytes(b"abc".to_vec()));
    let err = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("have/bad\u{1}file"),
        "n",
        3,
        None,
        &Work::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    assert!(env.partials_in(&env.root.join("have")).is_empty());
    assert!(!env.root.join("have/bad\u{1}file").exists());
}

// Unix-only: the agent can only count a file's hard links on Unix (`has_other_links`).
#[cfg(unix)]
#[tokio::test]
async fn a_quick_edit_of_a_file_with_other_hard_links_is_refused() {
    let env = Env::new().await;
    let f = env.root.join("notes.txt");
    std::fs::write(&f, b"shared").unwrap();
    std::fs::hard_link(&f, env.root.join("alias.txt")).unwrap();
    env.hub.offer("h", Offer::Bytes(b"changed".to_vec()));
    let err = write_file(
        &env.ctx,
        &env.puller(),
        &env.wire("notes.txt"),
        "h",
        7,
        None,
        &Work::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    assert!(
        err.message.contains("notes.txt has other hard links"),
        "{}",
        err.message
    );
    assert_eq!(std::fs::read(&f).unwrap(), b"shared");
    assert_eq!(
        std::fs::read(env.root.join("alias.txt")).unwrap(),
        b"shared"
    );
    assert!(env.partials_in(&env.root).is_empty());
    // Once the other name is gone the edit goes through.
    std::fs::remove_file(env.root.join("alias.txt")).unwrap();
    env.hub.offer("h2", Offer::Bytes(b"changed".to_vec()));
    done(
        write_file(
            &env.ctx,
            &env.puller(),
            &env.wire("notes.txt"),
            "h2",
            7,
            None,
            &Work::new(),
        )
        .await,
    );
    assert_eq!(std::fs::read(&f).unwrap(), b"changed");
}

#[tokio::test]
async fn pulling_into_an_open_file_on_a_mount_with_every_slot_stuck_fails_fast() {
    use crate::ops::gate::{Class, Gate, Mounts, Scope, hang::Hang};
    let env = Env::new().await;
    env.hub.offer("t1", Offer::Bytes(vec![1u8; 5000]));
    let path = env.root.join("f.bin");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let wire = env.wire("f.bin");
    // The file opened, then its mount hung: its long slot is taken by a call
    // stuck in the kernel.
    let gate = Arc::new(Gate::new(
        Mounts::fixed(crate::paths::Flavor::Unix, &["/"]),
        crate::ops::gate::Limits {
            quick: 2,
            long: 1,
            optional: 1,
            global: 10,
        },
    ));
    let hang = Hang::new();
    let stuck = gate
        .spawn(&Scope::paths_on(&gate, Class::Long, &[&wire]), hang.work())
        .unwrap();
    hang.started(1).await;
    let url = pull_url(&env.endpoints, "t1").unwrap();
    let mut gated = GatedFile::new(Arc::clone(&gate), &wire, file);
    let (received, failure) =
        pull_into(&env.puller(), &url, &mut gated, 5000, &Work::new(), None).await;
    // The bytes were refused at the file, not parked on a thread of their own.
    assert_eq!(received, 0);
    assert_eq!(failure.unwrap().code, ErrorCode::Timeout);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    assert_eq!(gate.free_global(), 9);
    hang.release_all().await;
    stuck.await.unwrap();
    // With the slot back the same pull lands.
    let (received, failure) =
        pull_into(&env.puller(), &url, &mut gated, 5000, &Work::new(), None).await;
    assert!(failure.is_none(), "{failure:?}");
    assert_eq!(received, 5000);
    assert_eq!(std::fs::read(&path).unwrap(), vec![1u8; 5000]);
}

#[tokio::test]
async fn a_quick_edit_slot_refused_by_the_gate_still_forgets_its_journal_entry() {
    use crate::ops::gate::{Class, Gate, Scope, hang::Hang};
    let env = Env::new().await;
    let entry = env
        .ctx
        .partials
        .local(&env.root.join(".a-partial"), Shape::File);
    assert_eq!(env.ctx.partials.len(), 1);
    let mut slot = PartialSlot(Some(entry));
    // Every long slot of a key of its own is stuck; releasing the entry goes
    // through the gate and is refused.
    let name = "partial-slot-test";
    let hang = Hang::new();
    let scope = Scope::named(Class::Long, name);
    let stuck: Vec<_> = (0..crate::ops::gate::LONG_SLOTS)
        .map(|_| Gate::system().spawn(&scope, hang.work()).unwrap())
        .collect();
    hang.started(stuck.len()).await;
    scope.clone().run(slot.release()).await;
    // The entry was still dropped (off the async worker), not leaked.
    let forgotten = tokio::time::timeout(Duration::from_secs(5), async {
        while !env.ctx.partials.is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(forgotten.is_ok(), "the journal entry was never forgotten");
    hang.release_all().await;
    for h in stuck {
        h.await.unwrap();
    }
}
