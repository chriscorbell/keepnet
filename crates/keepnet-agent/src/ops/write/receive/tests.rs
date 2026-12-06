//! Receive tests: a tiny in-process "hub" serves the pull endpoint
//! (the upload tests' `FakeHub`), everything else runs against real temp
//! folders.

use super::super::guard::WriteGuard;
use super::super::trash::TrashConfig;
use super::super::upload::UploadLocks;
use super::super::upload::tests::{FakeHub, Offer};
use super::*;
use crate::endpoint::HubEndpoints;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

const CRED: &str = "kac_test.secret";
const RID: &str = "receive-0123456789abcdef";

struct Env {
    _dir: tempfile::TempDir,
    /// Where the items go.
    root: PathBuf,
    /// The trash root (outside `root`).
    trash_root: PathBuf,
    ctx: Arc<WriteCtx>,
    hub: FakeHub,
    http: reqwest::Client,
    endpoints: HubEndpoints,
    /// Overrides the first-byte limit of a copy's pulls (milliseconds, 0:
    /// the default).
    first_byte_ms: std::sync::atomic::AtomicU64,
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
            first_byte_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn wire(&self, name: &str) -> String {
        format!("{}/{name}", crate::paths::wire(&self.root))
    }

    /// The stage of the item `name`.
    fn stage(&self, name: &str) -> PathBuf {
        self.root
            .join(name)
            .with_file_name(format!(".keepnet-partial-{RID}"))
    }

    fn stages_in(&self, dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".keepnet-partial"))
            .collect()
    }

    /// Runs a request with a puller that gives up on a silent hub quickly.
    async fn run(&self, req: WriteRequest) -> (Result<WriteResponse, ErrorBody>, Vec<String>) {
        self.run_with(req, &Work::new()).await
    }

    async fn run_with(
        &self,
        req: WriteRequest,
        work: &Work,
    ) -> (Result<WriteResponse, ErrorBody>, Vec<String>) {
        let mut pull = Puller::new(&self.http, &self.endpoints, CRED);
        pull.idle = Duration::from_millis(300);
        pull.first_byte = Some(self.first_byte_ms.load(std::sync::atomic::Ordering::SeqCst))
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis);
        run(&self.ctx, &pull, req, work).await
    }

    async fn call(&self, req: WriteRequest) -> Result<WriteResponse, ErrorBody> {
        self.run(req).await.0
    }

    async fn open(
        &self,
        name: &str,
        kind: EntryKind,
        size: u64,
        conflict: ConflictMode,
    ) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveOpen {
            receive_id: RID.into(),
            path: self.wire(name),
            kind,
            size,
            conflict,
        })
        .await
    }

    async fn chunk(
        &self,
        name: &str,
        rel: &str,
        transfer: &str,
        offset: u64,
        length: u64,
    ) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveChunk {
            receive_id: RID.into(),
            path: self.wire(name),
            rel: rel.into(),
            transfer_id: transfer.into(),
            offset,
            length,
        })
        .await
    }

    async fn status(&self, name: &str, rel: &str) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveStatus {
            receive_id: RID.into(),
            path: self.wire(name),
            rel: rel.into(),
        })
        .await
    }

    async fn mkdir(&self, name: &str, rel: &str) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveMkdir {
            receive_id: RID.into(),
            path: self.wire(name),
            rel: rel.into(),
        })
        .await
    }

    async fn meta(
        &self,
        name: &str,
        rel: &str,
        mtime_ms: Option<i64>,
        mode: Option<u32>,
    ) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveMeta {
            receive_id: RID.into(),
            path: self.wire(name),
            rel: rel.into(),
            mtime_ms,
            mode,
        })
        .await
    }

    async fn discard(&self, name: &str, rel: &str) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveDiscard {
            receive_id: RID.into(),
            path: self.wire(name),
            rel: rel.into(),
        })
        .await
    }

    async fn finish(
        &self,
        name: &str,
        size: u64,
        conflict: ConflictMode,
    ) -> Result<WriteResponse, ErrorBody> {
        self.finish_with(name, size, None, None, conflict).await
    }

    async fn finish_with(
        &self,
        name: &str,
        size: u64,
        mtime_ms: Option<i64>,
        mode: Option<u32>,
        conflict: ConflictMode,
    ) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveFinish {
            receive_id: RID.into(),
            path: self.wire(name),
            size,
            mtime_ms,
            mode,
            conflict,
        })
        .await
    }

    async fn abort(&self, name: &str) -> Result<WriteResponse, ErrorBody> {
        self.call(WriteRequest::ReceiveAbort {
            receive_id: RID.into(),
            path: self.wire(name),
        })
        .await
    }
}

fn bytes(n: usize) -> Vec<u8> {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

fn digest_of(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

fn state(r: Result<WriteResponse, ErrorBody>) -> u64 {
    match r.unwrap() {
        WriteResponse::ReceiveState { offset } => offset,
        other => panic!("expected a state, got {other:?}"),
    }
}

fn hashed(r: Result<WriteResponse, ErrorBody>) -> (u64, String) {
    match r.unwrap() {
        WriteResponse::ReceiveHashed { offset, blake3 } => (offset, blake3),
        other => panic!("expected a digest, got {other:?}"),
    }
}

fn done(r: Result<WriteResponse, ErrorBody>) -> keepnet_proto::FileEntry {
    match r.unwrap() {
        WriteResponse::Done { entry } => entry,
        other => panic!("expected done, got {other:?}"),
    }
}

fn code<T: std::fmt::Debug>(r: Result<T, ErrorBody>) -> ErrorCode {
    r.unwrap_err().code
}

fn ack(r: Result<WriteResponse, ErrorBody>) {
    assert_eq!(r.unwrap(), WriteResponse::Ack);
}

// --- A file item ------------------------------------------------------------

#[tokio::test]
async fn a_file_arrives_in_chunks_with_a_digest_over_the_whole_file() {
    let env = Env::new().await;
    let data = bytes(900_000);
    env.hub.offer("t1", Offer::Bytes(data[..400_000].to_vec()));
    env.hub.offer("t2", Offer::Bytes(data[400_000..].to_vec()));

    let (r, changed) = env
        .run(WriteRequest::ReceiveOpen {
            receive_id: RID.into(),
            path: env.wire("deep/er/big.bin"),
            kind: EntryKind::File,
            size: 900_000,
            conflict: ConflictMode::Ask,
        })
        .await;
    assert_eq!(state(r), 0);
    // The topmost created folder is reported for the index.
    assert_eq!(changed, [env.wire("deep")]);
    assert!(env.stage("deep/er/big.bin").is_file());
    assert!(!env.root.join("deep/er/big.bin").exists());

    let (off, digest) = hashed(env.chunk("deep/er/big.bin", "", "t1", 0, 400_000).await);
    assert_eq!((off, digest), (400_000, digest_of(&data[..400_000])));
    // The second chunk rehashes what is on disk: the digest covers all.
    let (off, digest) = hashed(
        env.chunk("deep/er/big.bin", "", "t2", 400_000, 500_000)
            .await,
    );
    assert_eq!((off, digest), (900_000, digest_of(&data)));
    assert_eq!(state(env.status("deep/er/big.bin", "").await), 900_000);

    let (r, changed) = env
        .run(WriteRequest::ReceiveFinish {
            receive_id: RID.into(),
            path: env.wire("deep/er/big.bin"),
            size: 900_000,
            mtime_ms: Some(1_500_000_000_123),
            mode: Some(0o640),
            conflict: ConflictMode::Ask,
        })
        .await;
    let entry = done(r);
    assert_eq!((entry.name.as_str(), entry.size), ("big.bin", 900_000));
    assert_eq!(entry.mtime_ms, Some(1_500_000_000_123));
    assert_eq!(changed, [env.wire("deep/er/big.bin")]);
    let target = env.root.join("deep/er/big.bin");
    assert_eq!(std::fs::read(&target).unwrap(), data);
    // Windows has no permission modes; the agent leaves the mode alone there.
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert!(env.stages_in(&env.root.join("deep/er")).is_empty());
}

#[tokio::test]
async fn an_interrupted_chunk_resumes_with_hash_continuity() {
    let env = Env::new().await;
    let data = bytes(500_000);
    assert_eq!(
        state(
            env.open("f.bin", EntryKind::File, 500_000, ConflictMode::Ask)
                .await
        ),
        0
    );

    // 180 000 bytes arrive, then the hub goes silent: the request fails
    // after the idle limit, and what arrived stays.
    env.hub.offer("cut", Offer::Stall(data[..180_000].to_vec()));
    let e = env.chunk("f.bin", "", "cut", 0, 500_000).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    assert_eq!(state(env.status("f.bin", "").await), 180_000);
    assert_eq!(
        std::fs::metadata(env.stage("f.bin")).unwrap().len(),
        180_000
    );

    // A broken connection keeps the bytes too.
    env.hub
        .offer("brk", Offer::Break(data[180_000..250_000].to_vec()));
    assert!(
        env.chunk("f.bin", "", "brk", 180_000, 320_000)
            .await
            .is_err()
    );
    let have = state(env.status("f.bin", "").await);
    assert!((180_000..=250_000).contains(&have), "{have}");

    // A chunk at the wrong offset is refused and changes nothing.
    env.hub.offer(
        "rest",
        Offer::Bytes(data[usize::try_from(have).unwrap()..].to_vec()),
    );
    assert_eq!(
        code(env.chunk("f.bin", "", "rest", 7, 1).await),
        ErrorCode::RangeNotSatisfiable
    );
    // Resuming rehashes the prefix from disk: the digest is of the whole.
    let (off, digest) = hashed(env.chunk("f.bin", "", "rest", have, 500_000 - have).await);
    assert_eq!((off, digest), (500_000, digest_of(&data)));
}

#[tokio::test]
async fn aborting_a_chunk_mid_stream_leaves_a_resumable_stage() {
    let env = Arc::new(Env::new().await);
    let data = bytes(300_000);
    env.open("f.bin", EntryKind::File, 300_000, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub
        .offer("slow", Offer::Stall(data[..120_000].to_vec()));
    let task = {
        let env = env.clone();
        tokio::spawn(async move {
            let mut pull = Puller::new(&env.http, &env.endpoints, CRED);
            pull.idle = Duration::from_secs(60);
            let work = Work::new();
            let _cancel = super::super::CancelOnDrop(work.clone());
            let req = WriteRequest::ReceiveChunk {
                receive_id: RID.into(),
                path: env.wire("f.bin"),
                rel: String::new(),
                transfer_id: "slow".into(),
                offset: 0,
                length: 300_000,
            };
            run(&env.ctx, &pull, req, &work).await
        })
    };
    // Wait until the bytes are in.
    for _ in 0..200 {
        if env.hub.hits.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    task.abort();
    let _ = task.await;
    // Whatever was fsynced is a prefix of the file; resume from there.
    let have = state(env.status("f.bin", "").await);
    assert!(have <= 120_000);
    env.hub.offer(
        "rest",
        Offer::Bytes(data[usize::try_from(have).unwrap()..].to_vec()),
    );
    let (off, digest) = hashed(env.chunk("f.bin", "", "rest", have, 300_000 - have).await);
    assert_eq!((off, digest), (300_000, digest_of(&data)));
}

#[tokio::test]
async fn a_zero_length_chunk_hashes_without_pulling() {
    let env = Env::new().await;
    env.open("empty", EntryKind::File, 0, ConflictMode::Ask)
        .await
        .unwrap();
    // No transfer id needed.
    let (off, digest) = hashed(env.chunk("empty", "", "", 0, 0).await);
    assert_eq!((off, digest), (0, digest_of(b"")));
    assert_eq!(env.hub.hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    let entry = done(env.finish("empty", 0, ConflictMode::Ask).await);
    assert_eq!(entry.size, 0);
    assert!(env.root.join("empty").is_file());
    // Hashing what is already there needs no pull either.
    env.open("two", EntryKind::File, 5, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"hello".to_vec()));
    hashed(env.chunk("two", "", "t", 0, 5).await);
    let (off, digest) = hashed(env.chunk("two", "", "", 5, 0).await);
    assert_eq!((off, digest), (5, digest_of(b"hello")));
}

#[tokio::test]
async fn opening_resumes_an_existing_stage_and_restarts_an_oversized_one() {
    let env = Env::new().await;
    env.open("f", EntryKind::File, 10, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"abcd".to_vec()));
    hashed(env.chunk("f", "", "t", 0, 4).await);
    assert_eq!(
        state(env.open("f", EntryKind::File, 10, ConflictMode::Ask).await),
        4
    );
    // A smaller file under the same id: begin again.
    assert_eq!(
        state(env.open("f", EntryKind::File, 3, ConflictMode::Ask).await),
        0
    );
    // A folder stage can't be reused as a file.
    env.abort("f").await.unwrap();
    env.open("f", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    assert_eq!(
        code(env.open("f", EntryKind::File, 3, ConflictMode::Ask).await),
        ErrorCode::IsADirectory
    );
}

// --- Conflicts --------------------------------------------------------------

#[tokio::test]
async fn open_answers_conflicts_before_creating_anything() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"old").unwrap();
    std::fs::create_dir(env.root.join("d")).unwrap();
    for (name, kind) in [("a.txt", EntryKind::File), ("d", EntryKind::Dir)] {
        match env.open(name, kind, 3, ConflictMode::Ask).await.unwrap() {
            WriteResponse::Conflict { existing } => assert_eq!(existing.name, name),
            other => panic!("{other:?}"),
        }
        match env.open(name, kind, 3, ConflictMode::Skip).await.unwrap() {
            WriteResponse::Skipped { existing } => assert_eq!(existing.name, name),
            other => panic!("{other:?}"),
        }
        assert!(env.stages_in(&env.root).is_empty(), "{name}");
        // `replace` and `keep_both` are applied at finish: the stage opens.
        for mode in [ConflictMode::Replace, ConflictMode::KeepBoth] {
            assert_eq!(state(env.open(name, kind, 3, mode).await), 0);
            env.abort(name).await.unwrap();
        }
    }
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"old");
}

#[tokio::test]
async fn finishing_a_file_applies_the_conflict_mode() {
    let env = Env::new().await;
    for (mode, expect_name) in [
        (ConflictMode::KeepBoth, "a (1).txt"),
        (ConflictMode::Replace, "a.txt"),
    ] {
        std::fs::write(env.root.join("a.txt"), b"old").unwrap();
        env.open("a.txt", EntryKind::File, 3, mode).await.unwrap();
        env.hub.offer("t", Offer::Bytes(b"new".to_vec()));
        hashed(env.chunk("a.txt", "", "t", 0, 3).await);
        let entry = done(env.finish("a.txt", 3, mode).await);
        assert_eq!(entry.name, expect_name);
        assert_eq!(std::fs::read(env.root.join(expect_name)).unwrap(), b"new");
        if mode == ConflictMode::KeepBoth {
            assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"old");
        } else {
            // The old file went to the trash, not nowhere.
            let trashed: Vec<_> = std::fs::read_dir(env.trash_root.join(".keepnet-trash"))
                .unwrap()
                .collect();
            assert_eq!(trashed.len(), 1);
        }
        assert!(env.stages_in(&env.root).is_empty());
        std::fs::remove_file(env.root.join(expect_name)).unwrap();
    }
}

#[tokio::test]
async fn a_name_taken_meanwhile_is_a_conflict_that_keeps_the_stage() {
    let env = Env::new().await;
    env.open("a.txt", EntryKind::File, 3, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"new".to_vec()));
    hashed(env.chunk("a.txt", "", "t", 0, 3).await);
    std::fs::write(env.root.join("a.txt"), b"someone else").unwrap();
    match env.finish("a.txt", 3, ConflictMode::Ask).await.unwrap() {
        WriteResponse::Conflict { existing } => assert_eq!(existing.size, 12),
        other => panic!("{other:?}"),
    }
    assert!(env.stage("a.txt").is_file(), "the stage stays");
    // Skip removes the stage and touches nothing.
    match env.finish("a.txt", 3, ConflictMode::Skip).await.unwrap() {
        WriteResponse::Skipped { .. } => {}
        other => panic!("{other:?}"),
    }
    assert!(env.stages_in(&env.root).is_empty());
    assert_eq!(
        std::fs::read(env.root.join("a.txt")).unwrap(),
        b"someone else"
    );
}

#[tokio::test]
async fn finish_checks_the_size_and_that_the_stage_exists() {
    let env = Env::new().await;
    env.open("f", EntryKind::File, 5, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"abc".to_vec()));
    hashed(env.chunk("f", "", "t", 0, 3).await);
    assert_eq!(
        code(env.finish("f", 5, ConflictMode::Ask).await),
        ErrorCode::InvalidRequest
    );
    assert!(!env.root.join("f").exists());
    env.abort("f").await.unwrap();
    assert_eq!(
        code(env.finish("f", 3, ConflictMode::Ask).await),
        ErrorCode::NotFound
    );
}

// --- A folder item ----------------------------------------------------------

#[tokio::test]
async fn a_folder_is_built_in_the_stage_and_renamed_into_place() {
    let env = Env::new().await;
    let one = bytes(70_000);
    let two = b"two".to_vec();
    env.hub.offer("o", Offer::Bytes(one.clone()));
    env.hub.offer("w", Offer::Bytes(two.clone()));
    assert_eq!(
        state(
            env.open("photos", EntryKind::Dir, 0, ConflictMode::Ask)
                .await
        ),
        0
    );
    assert!(env.stage("photos").is_dir());
    ack(env.mkdir("photos", "2024").await);
    ack(env.mkdir("photos", "2024/trip").await);
    ack(env.mkdir("photos", "2024").await); // already there: fine
    ack(env.mkdir("photos", "").await);

    // A file without its folder can't be created.
    assert_eq!(
        code(env.chunk("photos", "missing/x.bin", "o", 0, 70_000).await),
        ErrorCode::NotFound
    );
    let (off, digest) = hashed(env.chunk("photos", "2024/trip/a.bin", "o", 0, 70_000).await);
    assert_eq!((off, digest), (70_000, digest_of(&one)));
    hashed(env.chunk("photos", "top.txt", "w", 0, 3).await);
    assert_eq!(state(env.status("photos", "2024/trip/a.bin").await), 70_000);
    assert_eq!(
        code(env.status("photos", "nope.bin").await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(env.status("photos", "2024").await),
        ErrorCode::IsADirectory
    );

    // Metadata, deepest first, the item's own at finish.
    ack(env
        .meta(
            "photos",
            "2024/trip/a.bin",
            Some(1_000_000_000_000),
            Some(0o600),
        )
        .await);
    ack(env
        .meta("photos", "top.txt", Some(1_100_000_000_000), None)
        .await);
    ack(env
        .meta("photos", "2024/trip", Some(1_200_000_000_000), Some(0o750))
        .await);
    ack(env
        .meta("photos", "2024", Some(1_300_000_000_000), None)
        .await);
    let entry = done(
        env.finish_with(
            "photos",
            0,
            Some(1_400_000_000_000),
            Some(0o755),
            ConflictMode::Ask,
        )
        .await,
    );
    assert_eq!(
        (entry.name.as_str(), entry.mtime_ms),
        ("photos", Some(1_400_000_000_000))
    );
    let root = env.root.join("photos");
    assert_eq!(std::fs::read(root.join("2024/trip/a.bin")).unwrap(), one);
    assert_eq!(std::fs::read(root.join("top.txt")).unwrap(), two);
    let stat = |p: &str| std::fs::metadata(root.join(p)).unwrap();
    let ms = |p: &str| super::super::super::fs::mtime_ms(&stat(p));
    assert_eq!(ms("2024/trip/a.bin"), Some(1_000_000_000_000));
    assert_eq!(ms("top.txt"), Some(1_100_000_000_000));
    assert_eq!(ms("2024/trip"), Some(1_200_000_000_000));
    assert_eq!(ms("2024"), Some(1_300_000_000_000));
    // Windows has no permission modes; the agent leaves the mode alone there.
    #[cfg(unix)]
    {
        assert_eq!(stat("2024/trip/a.bin").permissions().mode() & 0o7777, 0o600);
        assert_eq!(stat("2024/trip").permissions().mode() & 0o7777, 0o750);
    }
    assert!(env.stages_in(&env.root).is_empty());
}

#[tokio::test]
async fn finishing_a_folder_applies_the_conflict_mode() {
    let env = Env::new().await;
    for mode in [ConflictMode::KeepBoth, ConflictMode::Replace] {
        std::fs::create_dir_all(env.root.join("d")).unwrap();
        std::fs::write(env.root.join("d/old.txt"), b"old").unwrap();
        env.hub.offer("t", Offer::Bytes(b"new".to_vec()));
        env.open("d", EntryKind::Dir, 0, mode).await.unwrap();
        hashed(env.chunk("d", "new.txt", "t", 0, 3).await);
        let entry = done(env.finish("d", 0, mode).await);
        match mode {
            ConflictMode::KeepBoth => {
                assert_eq!(entry.name, "d (1)");
                assert_eq!(
                    std::fs::read(env.root.join("d (1)/new.txt")).unwrap(),
                    b"new"
                );
                assert!(env.root.join("d/old.txt").exists());
                std::fs::remove_dir_all(env.root.join("d (1)")).unwrap();
            }
            _ => {
                assert_eq!(entry.name, "d");
                assert_eq!(std::fs::read(env.root.join("d/new.txt")).unwrap(), b"new");
                assert!(!env.root.join("d/old.txt").exists());
                let trashed: Vec<_> = std::fs::read_dir(env.trash_root.join(".keepnet-trash"))
                    .unwrap()
                    .collect();
                assert_eq!(trashed.len(), 1, "the old folder is in the trash");
            }
        }
        std::fs::remove_dir_all(env.root.join("d")).unwrap();
    }
    // `ask` and `skip` against a folder that appeared meanwhile.
    for mode in [ConflictMode::Ask, ConflictMode::Skip] {
        env.open("e", EntryKind::Dir, 0, ConflictMode::Ask)
            .await
            .unwrap();
        std::fs::create_dir(env.root.join("e")).unwrap();
        let r = env.finish("e", 0, mode).await.unwrap();
        match (mode, r) {
            (ConflictMode::Ask, WriteResponse::Conflict { .. }) => {
                assert!(env.stage("e").is_dir());
                env.abort("e").await.unwrap();
            }
            (ConflictMode::Skip, WriteResponse::Skipped { .. }) => {
                assert!(env.stages_in(&env.root).is_empty());
            }
            other => panic!("{other:?}"),
        }
        std::fs::remove_dir(env.root.join("e")).unwrap();
    }
}

#[tokio::test]
async fn replace_that_cant_trash_changes_nothing() {
    let env = Env::new().await;
    // No trash anywhere that fits.
    let ctx = Arc::new(WriteCtx {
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
    let env = Env { ctx, ..env };
    std::fs::write(env.root.join("a.txt"), b"old").unwrap();
    env.open("a.txt", EntryKind::File, 3, ConflictMode::Replace)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"new".to_vec()));
    hashed(env.chunk("a.txt", "", "t", 0, 3).await);
    assert_eq!(
        code(env.finish("a.txt", 3, ConflictMode::Replace).await),
        ErrorCode::CannotTrash
    );
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"old");
    assert!(env.stage("a.txt").is_file(), "the copy is kept");
}

// --- Discard and abort ------------------------------------------------------

#[tokio::test]
async fn discard_removes_one_file_or_empties_the_file_stage() {
    let env = Env::new().await;
    env.open("d", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    env.mkdir("d", "sub").await.unwrap();
    env.hub.offer("t", Offer::Bytes(b"abc".to_vec()));
    hashed(env.chunk("d", "sub/a", "t", 0, 3).await);
    ack(env.discard("d", "sub/a").await);
    assert!(!env.stage("d").join("sub/a").exists());
    assert!(env.stage("d").join("sub").is_dir());
    ack(env.discard("d", "sub/a").await); // already gone
    assert_eq!(code(env.discard("d", "sub").await), ErrorCode::IsADirectory);
    // A folder stage has no single file to empty.
    assert_eq!(code(env.discard("d", "").await), ErrorCode::IsADirectory);

    env.abort("d").await.unwrap();
    env.open("f", EntryKind::File, 3, ConflictMode::Ask)
        .await
        .unwrap();
    hashed(env.chunk("f", "", "t", 0, 3).await);
    assert_eq!(state(env.status("f", "").await), 3);
    ack(env.discard("f", "").await);
    assert_eq!(state(env.status("f", "").await), 0);
    env.abort("f").await.unwrap();
    ack(env.discard("f", "").await); // no stage at all: fine
}

#[tokio::test]
async fn abort_removes_the_whole_stage_even_with_locked_folders() {
    let env = Env::new().await;
    env.open("d", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    env.mkdir("d", "a").await.unwrap();
    env.mkdir("d", "a/b").await.unwrap();
    env.hub.offer("t", Offer::Bytes(b"abc".to_vec()));
    hashed(env.chunk("d", "a/b/f", "t", 0, 3).await);
    // Folders copied from a read-only source keep their modes.
    ack(env.meta("d", "a/b", None, Some(0o555)).await);
    ack(env.meta("d", "a", None, Some(0o555)).await);
    ack(env.abort("d").await);
    assert!(env.stages_in(&env.root).is_empty());
    ack(env.abort("d").await); // already gone: fine
    // Another stage in the same folder isn't touched.
    std::fs::write(env.root.join(".keepnet-partial-other-id-0123456789"), b"x").unwrap();
    ack(env.abort("d").await);
    assert_eq!(env.stages_in(&env.root).len(), 1);
}

// --- Meta -------------------------------------------------------------------

// Unix-only: setuid and setgid bits exist on Unix only.
#[cfg(unix)]
#[tokio::test]
async fn meta_masks_setuid_and_setgid_and_needs_the_entry() {
    let env = Env::new().await;
    env.open("f", EntryKind::File, 1, ConflictMode::Ask)
        .await
        .unwrap();
    ack(env
        .meta("f", "", Some(1_234_567_890_000), Some(0o7755))
        .await);
    let m = std::fs::metadata(env.stage("f")).unwrap();
    assert_eq!(m.permissions().mode() & 0o7777, 0o1755);
    assert_eq!(
        super::super::super::fs::mtime_ms(&m),
        Some(1_234_567_890_000)
    );
    // Stages are named by receive id and folder: one item at a time here.
    env.abort("f").await.unwrap();
    env.open("d", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    assert_eq!(
        code(env.meta("d", "nope", Some(1), None).await),
        ErrorCode::NotFound
    );
    // Nothing to set is fine.
    ack(env.meta("d", "", None, None).await);
}

// --- What the hub may not do -------------------------------------------------

#[tokio::test]
async fn paths_inside_the_stage_are_checked_segment_by_segment() {
    let env = Env::new().await;
    env.open("d", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    std::fs::create_dir(env.root.join("outside")).unwrap();
    std::fs::write(env.root.join("outside/target"), b"keep").unwrap();
    crate::paths::symlink(env.root.join("outside"), env.stage("d").join("lnk")).unwrap();
    crate::paths::symlink(env.root.join("outside/target"), env.stage("d").join("flnk")).unwrap();
    env.hub.offer("t", Offer::Bytes(b"abc".to_vec()));
    let long = "a/".repeat(3000);
    for rel in [
        "..",
        "../x",
        "a/../b",
        ".",
        "./a",
        "/abs",
        "a//b",
        "a/",
        ".keepnet-partial-x",
        "a/.keepnet-trash",
        "a/.KEEPNET-PARTIAL-x/y",
        "a\0b",
        "lnk/inside",
        "flnk",
        long.as_str(),
    ] {
        let reqs = [
            env.mkdir("d", rel).await.map(|_| ()),
            env.chunk("d", rel, "t", 0, 3).await.map(|_| ()),
            env.status("d", rel).await.map(|_| ()),
            env.meta("d", rel, Some(1), Some(0o600)).await.map(|_| ()),
            env.discard("d", rel).await.map(|_| ()),
        ];
        for r in reqs {
            assert_eq!(code(r), ErrorCode::InvalidRequest, "{rel:?}");
        }
    }
    assert_eq!(
        std::fs::read(env.root.join("outside/target")).unwrap(),
        b"keep"
    );
    assert_eq!(
        std::fs::read_dir(env.root.join("outside")).unwrap().count(),
        1
    );
    // The stage itself replaced by a link is refused too.
    env.abort("d").await.unwrap();
    crate::paths::symlink(env.root.join("outside"), env.stage("d")).unwrap();
    assert_eq!(
        code(env.open("d", EntryKind::Dir, 0, ConflictMode::Ask).await),
        ErrorCode::InvalidRequest
    );
    assert_eq!(code(env.mkdir("d", "x").await), ErrorCode::InvalidRequest);
    assert_eq!(
        code(env.finish("d", 0, ConflictMode::Ask).await),
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        std::fs::read_dir(env.root.join("outside")).unwrap().count(),
        1
    );
}

#[tokio::test]
async fn bad_ids_targets_and_kinds_are_refused() {
    let env = Env::new().await;
    for id in [
        "short",
        "has/slash-0123456789abcdef",
        "../../etc-0123456789abcd",
    ] {
        let r = env
            .call(WriteRequest::ReceiveOpen {
                receive_id: id.into(),
                path: env.wire("x"),
                kind: EntryKind::File,
                size: 0,
                conflict: ConflictMode::Ask,
            })
            .await;
        assert_eq!(code(r), ErrorCode::InvalidRequest, "{id}");
    }
    // Reserved and invalid names, the root.
    for target in [
        ".keepnet-partial-abc",
        ".keepnet-trash",
        "a/.keepnet-trash/b",
        "bad\0name",
        "..",
    ] {
        assert_eq!(
            code(
                env.open(target, EntryKind::File, 0, ConflictMode::Ask)
                    .await
            ),
            ErrorCode::InvalidRequest,
            "{target}"
        );
    }
    let r = env
        .call(WriteRequest::ReceiveOpen {
            receive_id: RID.into(),
            path: "/".into(),
            kind: EntryKind::File,
            size: 0,
            conflict: ConflictMode::Ask,
        })
        .await;
    assert_eq!(code(r), ErrorCode::InvalidRequest);
    assert_eq!(
        code(env.open("x", EntryKind::Other, 0, ConflictMode::Ask).await),
        ErrorCode::InvalidRequest
    );
    assert!(env.stages_in(&env.root).is_empty());
}

#[tokio::test]
async fn a_read_only_target_is_refused_by_every_request() {
    let env = Env::with_read_only(|root| vec![root.join("ro")]).await;
    std::fs::create_dir(env.root.join("ro")).unwrap();
    std::fs::create_dir(env.root.join("ro/existing")).unwrap();
    let reqs = |name: &str| {
        let path = env.wire(name);
        let id = || RID.to_string();
        vec![
            WriteRequest::ReceiveOpen {
                receive_id: id(),
                path: path.clone(),
                kind: EntryKind::File,
                size: 1,
                conflict: ConflictMode::Ask,
            },
            WriteRequest::ReceiveMkdir {
                receive_id: id(),
                path: path.clone(),
                rel: "x".into(),
            },
            WriteRequest::ReceiveChunk {
                receive_id: id(),
                path: path.clone(),
                rel: String::new(),
                transfer_id: "t".into(),
                offset: 0,
                length: 1,
            },
            WriteRequest::ReceiveStatus {
                receive_id: id(),
                path: path.clone(),
                rel: String::new(),
            },
            WriteRequest::ReceiveMeta {
                receive_id: id(),
                path: path.clone(),
                rel: String::new(),
                mtime_ms: Some(1),
                mode: None,
            },
            WriteRequest::ReceiveDiscard {
                receive_id: id(),
                path: path.clone(),
                rel: String::new(),
            },
            WriteRequest::ReceiveFinish {
                receive_id: id(),
                path: path.clone(),
                size: 0,
                mtime_ms: None,
                mode: None,
                conflict: ConflictMode::Replace,
            },
            WriteRequest::ReceiveAbort {
                receive_id: id(),
                path,
            },
        ]
    };
    env.hub.offer("t", Offer::Bytes(b"a".to_vec()));
    for name in ["ro/new.txt", "ro", "ro/existing"] {
        for req in reqs(name) {
            assert_eq!(
                code(env.call(req.clone()).await),
                ErrorCode::ReadOnlyPath,
                "{name}: {req:?}"
            );
        }
    }
    let names: Vec<_> = std::fs::read_dir(env.root.join("ro"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["existing"]);
    // Next to it is fine.
    assert_eq!(
        state(env.open("ok", EntryKind::File, 1, ConflictMode::Ask).await),
        0
    );
}

#[tokio::test]
async fn a_cancelled_request_does_nothing() {
    let env = Env::new().await;
    let work = Work::new();
    work.cancel();
    let (r, _) = env
        .run_with(
            WriteRequest::ReceiveOpen {
                receive_id: RID.into(),
                path: env.wire("x"),
                kind: EntryKind::File,
                size: 0,
                conflict: ConflictMode::Ask,
            },
            &work,
        )
        .await;
    assert_eq!(code(r), ErrorCode::Cancelled);
    assert!(env.stages_in(&env.root).is_empty());
}

#[tokio::test]
async fn a_chunk_counts_rehashed_and_received_bytes_as_progress() {
    let env = Env::new().await;
    let data = bytes(200_000);
    env.open("f", EntryKind::File, 200_000, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("a", Offer::Bytes(data[..120_000].to_vec()));
    hashed(env.chunk("f", "", "a", 0, 120_000).await);
    env.hub.offer("b", Offer::Bytes(data[120_000..].to_vec()));
    let work = Work::new();
    let (r, _) = env
        .run_with(
            WriteRequest::ReceiveChunk {
                receive_id: RID.into(),
                path: env.wire("f"),
                rel: String::new(),
                transfer_id: "b".into(),
                offset: 120_000,
                length: 80_000,
            },
            &work,
        )
        .await;
    assert_eq!(hashed(r), (200_000, digest_of(&data)));
    // 120 000 rehashed plus 80 000 received, out of 200 000.
    assert_eq!(
        (work.bytes_done(), work.bytes_total()),
        (200_000, Some(200_000))
    );
}

// --- Read-only modes ----------------------------------------------------------

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[tokio::test]
async fn a_file_with_a_read_only_mode_finishes() {
    let env = Env::new().await;
    for (name, mode) in [("ro.txt", 0o444), ("owner-ro.txt", 0o400)] {
        env.open(name, EntryKind::File, 5, ConflictMode::Ask)
            .await
            .unwrap();
        env.hub.offer("t", Offer::Bytes(b"hello".to_vec()));
        hashed(env.chunk(name, "", "t", 0, 5).await);
        let entry = done(
            env.finish_with(
                name,
                5,
                Some(1_000_000_000_000),
                Some(mode),
                ConflictMode::Ask,
            )
            .await,
        );
        assert_eq!(entry.mtime_ms, Some(1_000_000_000_000));
        let meta = std::fs::metadata(env.root.join(name)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, mode, "{name}");
        assert_eq!(std::fs::read(env.root.join(name)).unwrap(), b"hello");
        assert!(env.stages_in(&env.root).is_empty());
    }
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[tokio::test]
async fn a_read_only_stage_survives_a_conflict_and_resumes() {
    let env = Env::new().await;
    env.open("a.txt", EntryKind::File, 3, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"new".to_vec()));
    hashed(env.chunk("a.txt", "", "t", 0, 3).await);
    std::fs::write(env.root.join("a.txt"), b"someone else").unwrap();
    // The finish stamps the mode, then finds the name taken.
    match env
        .finish_with("a.txt", 3, None, Some(0o444), ConflictMode::Ask)
        .await
        .unwrap()
    {
        WriteResponse::Conflict { .. } => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(
        std::fs::metadata(env.stage("a.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o444
    );
    // The hub opens the stage again with the answer: it holds all 3 bytes.
    assert_eq!(
        state(
            env.open("a.txt", EntryKind::File, 3, ConflictMode::Replace)
                .await
        ),
        3
    );
    let entry = done(
        env.finish_with("a.txt", 3, None, Some(0o444), ConflictMode::Replace)
            .await,
    );
    assert_eq!(entry.size, 3);
    assert_eq!(std::fs::read(env.root.join("a.txt")).unwrap(), b"new");
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[tokio::test]
async fn read_only_files_in_a_folder_item_can_be_hashed_and_resumed_after_meta() {
    let env = Env::new().await;
    let data = bytes(10_000);
    env.open("dir", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("a", Offer::Bytes(data[..4_000].to_vec()));
    hashed(env.chunk("dir", "ro.bin", "a", 0, 4_000).await);
    // Meta lands (a verified file), then the hub asks again after a restart.
    ack(env.meta("dir", "ro.bin", None, Some(0o444)).await);
    // A zero-length chunk only hashes (and syncs) what is there.
    let (off, digest) = hashed(env.chunk("dir", "ro.bin", "", 4_000, 0).await);
    assert_eq!((off, digest), (4_000, digest_of(&data[..4_000])));
    // More bytes append to it even though its mode says read-only.
    env.hub.offer("b", Offer::Bytes(data[4_000..].to_vec()));
    let (off, digest) = hashed(env.chunk("dir", "ro.bin", "b", 4_000, 6_000).await);
    assert_eq!((off, digest), (10_000, digest_of(&data)));
    ack(env.meta("dir", "ro.bin", None, Some(0o400)).await);
    // A complete read-only file in a read-only folder hashes too.
    ack(env.meta("dir", "", None, Some(0o555)).await);
    let (off, digest) = hashed(env.chunk("dir", "ro.bin", "", 10_000, 0).await);
    assert_eq!((off, digest), (10_000, digest_of(&data)));
    done(
        env.finish_with("dir", 0, None, Some(0o555), ConflictMode::Ask)
            .await,
    );
    let meta = std::fs::metadata(env.root.join("dir/ro.bin")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o7777, 0o400);
    assert_eq!(std::fs::read(env.root.join("dir/ro.bin")).unwrap(), data);
    // Leave something the temp dir cleanup can remove.
    std::fs::set_permissions(env.root.join("dir"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[tokio::test]
async fn a_new_file_can_be_created_in_a_folder_stamped_read_only() {
    let env = Env::new().await;
    env.open("dir", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    ack(env.mkdir("dir", "sub").await);
    ack(env.meta("dir", "sub", None, Some(0o555)).await);
    env.hub.offer("t", Offer::Bytes(b"late".to_vec()));
    hashed(env.chunk("dir", "sub/late.txt", "t", 0, 4).await);
    ack(env.meta("dir", "sub", None, Some(0o555)).await);
    done(env.finish("dir", 0, ConflictMode::Ask).await);
    assert_eq!(
        std::fs::read(env.root.join("dir/sub/late.txt")).unwrap(),
        b"late"
    );
    std::fs::set_permissions(
        env.root.join("dir/sub"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[tokio::test]
async fn a_read_only_destination_folder_stays_read_only_and_refuses_the_copy() {
    let env = Env::new().await;
    let archive = env.root.join("archive");
    std::fs::create_dir(&archive).unwrap();
    std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Not for root: it writes anywhere, so there is nothing to refuse.
    let probe = archive.join("probe");
    let writable = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    if !writable {
        let err = env
            .open("archive/f.txt", EntryKind::File, 4, ConflictMode::Ask)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied, "{}", err.message);
        let err = env
            .open("archive/d", EntryKind::Dir, 0, ConflictMode::Ask)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied, "{}", err.message);
        // A chunk and a discard for a stage that can't exist there don't
        // loosen the folder either.
        let _ = env.chunk("archive/f.txt", "", "t", 0, 4).await;
        let _ = env.discard("archive/f.txt", "").await;
        assert_eq!(
            std::fs::metadata(&archive).unwrap().permissions().mode() & 0o7777,
            0o555
        );
        assert!(std::fs::read_dir(&archive).unwrap().next().is_none());
    }
    std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// --- Finishing twice ----------------------------------------------------------

#[tokio::test]
async fn finishing_twice_answers_with_the_copy_that_is_in_place() {
    let env = Env::new().await;
    for mode in [
        ConflictMode::Ask,
        ConflictMode::Replace,
        ConflictMode::Skip,
        ConflictMode::KeepBoth,
    ] {
        let name = format!("{mode:?}.txt");
        env.open(&name, EntryKind::File, 4, mode).await.unwrap();
        env.hub.offer("t", Offer::Bytes(b"data".to_vec()));
        hashed(env.chunk(&name, "", "t", 0, 4).await);
        let first = done(
            env.finish_with(&name, 4, Some(1_500_000_000_000), Some(0o644), mode)
                .await,
        );
        // The stage is gone; the reply was lost and the hub asks again.
        let second = done(
            env.finish_with(&name, 4, Some(1_500_000_000_000), Some(0o644), mode)
                .await,
        );
        assert_eq!(first.path, second.path, "{mode:?}");
        assert_eq!(second.size, 4);
        assert!(env.stages_in(&env.root).is_empty());
    }
}

#[tokio::test]
async fn a_replayed_keep_both_finish_finds_the_numbered_copy() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"old!").unwrap();
    std::fs::write(env.root.join("a (1).txt"), b"older").unwrap();
    env.open("a.txt", EntryKind::File, 4, ConflictMode::KeepBoth)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"data".to_vec()));
    hashed(env.chunk("a.txt", "", "t", 0, 4).await);
    let first = done(
        env.finish_with(
            "a.txt",
            4,
            Some(1_500_000_000_000),
            None,
            ConflictMode::KeepBoth,
        )
        .await,
    );
    assert_eq!(first.name, "a (2).txt");
    let second = done(
        env.finish_with(
            "a.txt",
            4,
            Some(1_500_000_000_000),
            None,
            ConflictMode::KeepBoth,
        )
        .await,
    );
    assert_eq!(second.name, "a (2).txt");
    // Nothing new was made.
    assert!(!env.root.join("a (3).txt").exists());
}

#[tokio::test]
async fn a_replayed_folder_finish_finds_the_folder() {
    let env = Env::new().await;
    env.open("photos", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"x".to_vec()));
    hashed(env.chunk("photos", "x", "t", 0, 1).await);
    let first = done(
        env.finish_with(
            "photos",
            0,
            Some(1_400_000_000_000),
            None,
            ConflictMode::Replace,
        )
        .await,
    );
    let second = done(
        env.finish_with(
            "photos",
            0,
            Some(1_400_000_000_000),
            None,
            ConflictMode::Replace,
        )
        .await,
    );
    assert_eq!(first.path, second.path);
    assert_eq!(second.kind, EntryKind::Dir);
}

/// Finishes a 4-byte file `name` with a fixed mtime; the stage is gone after.
async fn finish_a_file(env: &Env, name: &str, mode: ConflictMode) -> keepnet_proto::FileEntry {
    env.open(name, EntryKind::File, 4, mode).await.unwrap();
    env.hub.offer("t", Offer::Bytes(b"data".to_vec()));
    hashed(env.chunk(name, "", "t", 0, 4).await);
    done(
        env.finish_with(name, 4, Some(1_500_000_000_000), None, mode)
            .await,
    )
}

fn set_mtime_ms(path: &std::path::Path, ms: u64) {
    // Windows needs a write handle, and a special flag for folders.
    crate::ops::write::fsutil::set_mtime(path, ms as i64).unwrap();
}

#[tokio::test]
async fn a_finish_without_a_stage_or_a_receipt_is_not_found_in_every_mode() {
    let env = Env::new().await;
    for mode in [
        ConflictMode::Ask,
        ConflictMode::Skip,
        ConflictMode::Replace,
        ConflictMode::KeepBoth,
    ] {
        // The user's own file with the request's size and mtime (a `cp -p`
        // of the source, say) is not this agent's copy.
        let name = format!("{mode:?}.txt");
        std::fs::write(env.root.join(&name), b"data").unwrap();
        set_mtime_ms(&env.root.join(&name), 1_500_000_000_000);
        let err = env
            .finish_with(&name, 4, Some(1_500_000_000_000), None, mode)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound, "{mode:?}");
        assert!(err.message.contains("stage"), "{}", err.message);
        // The same for an old folder with the same mtime, and for the
        // numbered name `keep_both` would have picked.
        let dir = format!("{mode:?}-dir");
        std::fs::create_dir(env.root.join(&dir)).unwrap();
        set_mtime_ms(&env.root.join(&dir), 1_400_000_000_000);
        assert_eq!(
            code(
                env.finish_with(&dir, 0, Some(1_400_000_000_000), None, mode)
                    .await
            ),
            ErrorCode::NotFound,
            "{mode:?}"
        );
        let numbered = format!("{mode:?}-n.txt");
        std::fs::write(env.root.join(format!("{mode:?}-n (2).txt")), b"data").unwrap();
        set_mtime_ms(
            &env.root.join(format!("{mode:?}-n (2).txt")),
            1_500_000_000_000,
        );
        assert_eq!(
            code(
                env.finish_with(&numbered, 4, Some(1_500_000_000_000), None, mode)
                    .await
            ),
            ErrorCode::NotFound,
            "{mode:?}"
        );
    }
    // Nothing was touched.
    assert_eq!(std::fs::read(env.root.join("Ask.txt")).unwrap(), b"data");
}

#[tokio::test]
async fn a_replayed_finish_is_answered_with_the_receipts_numbered_name() {
    let env = Env::new().await;
    std::fs::write(env.root.join("a.txt"), b"old!").unwrap();
    let first = finish_a_file(&env, "a.txt", ConflictMode::KeepBoth).await;
    assert_eq!(first.name, "a (1).txt");
    // The user's own `a (2).txt` with the same size and mtime lies around:
    // the copy is `a (1).txt`, whatever else looks like it.
    std::fs::write(env.root.join("a (2).txt"), b"data").unwrap();
    set_mtime_ms(&env.root.join("a (2).txt"), 1_500_000_000_000);
    let second = done(
        env.finish_with(
            "a.txt",
            4,
            Some(1_500_000_000_000),
            None,
            ConflictMode::KeepBoth,
        )
        .await,
    );
    assert_eq!(second.path, first.path);
    assert_eq!(second.name, "a (1).txt");
}

#[tokio::test]
async fn a_replayed_finish_for_another_target_is_not_found() {
    let env = Env::new().await;
    finish_a_file(&env, "a.txt", ConflictMode::Ask).await;
    assert_eq!(
        code(
            env.finish_with("b.txt", 4, Some(1_500_000_000_000), None, ConflictMode::Ask)
                .await
        ),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn a_replayed_finish_is_not_found_once_the_copy_was_replaced() {
    let env = Env::new().await;
    // A file: the copy is moved away and another file with the same size and
    // mtime takes its name. Unix-only: Windows tunnels the creation time of
    // the name that was just freed onto a file made under it within seconds,
    // so the replacement would look like the copy there.
    #[cfg(unix)]
    {
        finish_a_file(&env, "f.txt", ConflictMode::Ask).await;
        std::fs::rename(env.root.join("f.txt"), env.root.join("kept.txt")).unwrap();
        std::fs::write(env.root.join("f.txt"), b"data").unwrap();
        set_mtime_ms(&env.root.join("f.txt"), 1_500_000_000_000);
        assert_eq!(
            code(
                env.finish_with("f.txt", 4, Some(1_500_000_000_000), None, ConflictMode::Ask)
                    .await
            ),
            ErrorCode::NotFound
        );
    }
    // A folder: replaced by an older folder with the same mtime.
    env.open("d", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("x", Offer::Bytes(b"x".to_vec()));
    hashed(env.chunk("d", "x", "x", 0, 1).await);
    done(
        env.finish_with("d", 0, Some(1_400_000_000_000), None, ConflictMode::Ask)
            .await,
    );
    std::fs::rename(env.root.join("d"), env.root.join("d-kept")).unwrap();
    std::fs::create_dir(env.root.join("d")).unwrap();
    set_mtime_ms(&env.root.join("d"), 1_400_000_000_000);
    assert_eq!(
        code(
            env.finish_with("d", 0, Some(1_400_000_000_000), None, ConflictMode::Ask)
                .await
        ),
        ErrorCode::NotFound
    );
    // And a link at the name is no copy either.
    std::fs::remove_dir(env.root.join("d")).unwrap();
    crate::paths::symlink(env.root.join("d-kept"), env.root.join("d")).unwrap();
    assert_eq!(
        code(
            env.finish_with("d", 0, Some(1_400_000_000_000), None, ConflictMode::Ask)
                .await
        ),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn an_abort_drops_the_receipt_of_a_finished_copy() {
    let env = Env::new().await;
    finish_a_file(&env, "f.txt", ConflictMode::Ask).await;
    assert_eq!(env.ctx.receipts.len(), 1);
    ack(env.abort("f.txt").await);
    assert_eq!(env.ctx.receipts.len(), 0);
    // The copy stays; only the agent's memory of it is gone.
    assert_eq!(std::fs::read(env.root.join("f.txt")).unwrap(), b"data");
    assert_eq!(
        code(
            env.finish_with("f.txt", 4, Some(1_500_000_000_000), None, ConflictMode::Ask)
                .await
        ),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn a_new_stage_under_the_same_id_drops_the_old_receipt() {
    let env = Env::new().await;
    finish_a_file(&env, "f.txt", ConflictMode::Ask).await;
    env.open("g.txt", EntryKind::File, 4, ConflictMode::Ask)
        .await
        .unwrap();
    assert_eq!(env.ctx.receipts.len(), 0);
}

// --- Cancelled requests ---------------------------------------------------------

#[tokio::test]
async fn a_cancelled_chunk_that_waited_for_the_lock_creates_nothing() {
    let env = Env::new().await;
    // A file item that was aborted: the late chunk neither runs (cancelled
    // while it waited) nor brings the stage back (not cancelled at all).
    env.open("f", EntryKind::File, 5, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("t", Offer::Bytes(b"hello".to_vec()));
    let held = env.ctx.uploads.acquire(RID).await;
    let work = Work::new();
    let late = env.run_with(
        WriteRequest::ReceiveChunk {
            receive_id: RID.into(),
            path: env.wire("f"),
            rel: String::new(),
            transfer_id: "t".into(),
            offset: 0,
            length: 5,
        },
        &work,
    );
    let release = async {
        work.cancel();
        drop(held);
    };
    let (r, ()) = tokio::join!(late, release);
    assert_eq!(code(r.0), ErrorCode::Cancelled);
    assert_eq!(
        env.hub.hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was pulled"
    );
    env.abort("f").await.unwrap();
    assert!(env.stages_in(&env.root).is_empty());
    // The same chunk, not cancelled, after the abort: still no stage.
    assert_eq!(
        code(env.chunk("f", "", "t", 0, 5).await),
        ErrorCode::NotFound
    );
    assert!(env.stages_in(&env.root).is_empty());
    // A zero-length one neither.
    assert_eq!(
        code(env.chunk("f", "", "", 0, 0).await),
        ErrorCode::NotFound
    );
    assert!(env.stages_in(&env.root).is_empty());
}

// --- A slow first byte --------------------------------------------------------

#[tokio::test]
async fn the_first_byte_may_take_far_longer_than_the_idle_limit() {
    let env = Env::new().await;
    let data = bytes(50_000);
    env.open("f", EntryKind::File, 50_000, ConflictMode::Ask)
        .await
        .unwrap();
    // The hub keeps the request open for 3 idle limits before the source's
    // bytes start to flow (a long rehash on the other side).
    env.hub.offer(
        "a",
        Offer::Late(Duration::from_millis(900), data[..20_000].to_vec()),
    );
    assert_eq!(
        hashed(env.chunk("f", "", "a", 0, 20_000).await),
        (20_000, digest_of(&data[..20_000]))
    );
    // Resuming rehashes the part that is there, then waits for the rest.
    env.hub.offer(
        "b",
        Offer::Late(Duration::from_millis(900), data[20_000..].to_vec()),
    );
    assert_eq!(
        hashed(env.chunk("f", "", "b", 20_000, 30_000).await),
        (50_000, digest_of(&data))
    );
}

#[tokio::test]
async fn a_pull_that_stalls_between_bytes_still_times_out() {
    let env = Env::new().await;
    env.open("f", EntryKind::File, 10, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub.offer("s", Offer::Stall(b"abc".to_vec()));
    assert_eq!(
        code(env.chunk("f", "", "s", 0, 10).await),
        ErrorCode::Timeout
    );
    // The bytes that arrived stay.
    assert_eq!(state(env.status("f", "").await), 3);
}

#[tokio::test]
async fn a_hub_that_never_sends_the_first_byte_times_out_in_the_end() {
    let env = Env::new().await;
    env.first_byte_ms
        .store(400, std::sync::atomic::Ordering::SeqCst);
    env.open("f", EntryKind::File, 10, ConflictMode::Ask)
        .await
        .unwrap();
    env.hub
        .offer("late", Offer::Late(Duration::from_secs(5), b"abc".to_vec()));
    assert_eq!(
        code(env.chunk("f", "", "late", 0, 10).await),
        ErrorCode::Timeout
    );
}

#[tokio::test]
async fn an_empty_file_of_a_folder_item_is_created_by_its_zero_length_chunk() {
    let env = Env::new().await;
    env.open("dir", EntryKind::Dir, 0, ConflictMode::Ask)
        .await
        .unwrap();
    let (off, digest) = hashed(env.chunk("dir", "zero.bin", "", 0, 0).await);
    assert_eq!((off, digest), (0, digest_of(b"")));
    assert_eq!(state(env.status("dir", "zero.bin").await), 0);
    // Still no file out of thin air for a file item that was aborted, and
    // none below a folder that doesn't exist.
    assert_eq!(
        code(env.chunk("dir", "missing/zero.bin", "", 0, 0).await),
        ErrorCode::NotFound
    );
    done(env.finish("dir", 0, ConflictMode::Ask).await);
    assert!(env.root.join("dir/zero.bin").is_file());
}
