//! Journal and sweep tests, against real temp folders. Uploads and receives
//! are driven through the real request code, so these also pin down that
//! every place that makes a partial journals it, and every place that
//! finishes one forgets it.

use super::super::guard::WriteGuard;
use super::super::trash::TrashConfig;
use super::super::upload::tests::{FakeHub, Offer};
use super::super::upload::{self, Puller, UploadLocks};
use super::super::{Work, receive};
use super::*;
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::api::ConflictMode;
use keepnet_proto::{EntryKind, ErrorBody};
#[cfg(unix)]
use std::os::unix::fs::symlink;

const CRED: &str = "kac_test.secret";
const UP: &str = "upload-0123456789abcdef";
const RID: &str = "receive-0123456789abcdef";
const HOUR_MS: i64 = 60 * 60 * 1000;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    /// Where the journal file lives.
    journal_file: PathBuf,
    ctx: Arc<WriteCtx>,
    hub: FakeHub,
}

impl Env {
    async fn new() -> Env {
        Self::with_read_only(|_| Vec::new()).await
    }

    async fn with_read_only(ro: impl FnOnce(&Path) -> Vec<PathBuf>) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("files");
        std::fs::create_dir_all(&root).unwrap();
        let ro: Vec<String> = ro(&root)
            .iter()
            .map(|p| p.to_str().unwrap().to_string())
            .collect();
        let journal_file = base.join("state").join(JOURNAL_FILE);
        std::fs::create_dir_all(journal_file.parent().unwrap()).unwrap();
        let mut env = Env {
            _dir: dir,
            root,
            journal_file,
            ctx: Arc::new(placeholder()),
            hub: FakeHub::start(CRED).await,
        };
        env.restart(&ro);
        env
    }

    /// A new agent process on the same state folder: the journal is read
    /// from its file again, the locks and receipts start empty.
    fn restart(&mut self, ro: &[String]) {
        self.ctx = Arc::new(WriteCtx {
            guard: WriteGuard::with_case(ro, false).unwrap(),
            trash: TrashConfig::default(),
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Arc::new(PartialJournal::open(&self.journal_file, GRACE)),
        });
    }

    fn restart_plain(&mut self) {
        self.restart(&[]);
    }

    fn wire(&self, name: &str) -> String {
        format!("{}/{name}", crate::paths::wire(&self.root))
    }

    fn upload_partial(&self, name: &str) -> PathBuf {
        self.root
            .join(name)
            .with_file_name(format!(".keepnet-partial-{UP}"))
    }

    #[cfg(unix)]
    fn stage(&self, name: &str) -> PathBuf {
        self.root
            .join(name)
            .with_file_name(format!(".keepnet-partial-{RID}"))
    }

    async fn open_upload(&self, name: &str) {
        let r = upload::open(
            &self.ctx,
            UP,
            &self.wire(name),
            10,
            ConflictMode::Ask,
            &Work::new(),
        )
        .await
        .unwrap();
        assert!(
            matches!(r.0, WriteResponse::UploadState { .. }),
            "{:?}",
            r.0
        );
    }

    async fn receive(&self, req: WriteRequest) -> Result<WriteResponse, ErrorBody> {
        let http = crate::tls::http_client(crate::tls::client_config(None).unwrap()).unwrap();
        let endpoints = self.hub.endpoints();
        let pull = Puller::new(&http, &endpoints, CRED);
        receive::run(&self.ctx, &pull, req, &Work::new()).await.0
    }

    async fn open_receive(&self, name: &str, kind: EntryKind) {
        let r = self
            .receive(WriteRequest::ReceiveOpen {
                receive_id: RID.into(),
                path: self.wire(name),
                kind,
                size: 4,
                conflict: ConflictMode::Ask,
            })
            .await
            .unwrap();
        assert!(matches!(r, WriteResponse::ReceiveState { .. }), "{r:?}");
    }

    /// Sweeps as the agent does, with `now` hours after the real now.
    fn sweep(&self, live_up: &[&str], live_rx: &[&str], hours_from_now: i64) -> SweepCounts {
        let up: HashSet<String> = live_up.iter().map(|s| s.to_string()).collect();
        let rx: HashSet<String> = live_rx.iter().map(|s| s.to_string()).collect();
        sweep_blocking(&self.ctx, &up, &rx, now_ms() + hours_from_now * HOUR_MS)
    }
}

fn placeholder() -> WriteCtx {
    WriteCtx {
        guard: WriteGuard::with_case(&[], false).unwrap(),
        trash: TrashConfig::default(),
        uploads: UploadLocks::default(),
        receipts: Default::default(),
        partials: Default::default(),
    }
}

/// The grace period plus a margin.
const PAST_GRACE: i64 = 7;

#[tokio::test]
async fn an_upload_is_journaled_before_it_exists_and_forgotten_when_finished() {
    let env = Env::new().await;
    let partial = env.upload_partial("a.bin");
    env.open_upload("a.bin").await;
    assert!(partial.exists());
    assert!(env.ctx.partials.contains(&partial));
    // Finishing renames it into place: nothing left to sweep.
    env.hub.offer("t1", Offer::Bytes(vec![7; 10]));
    let http = crate::tls::http_client(crate::tls::client_config(None).unwrap()).unwrap();
    let endpoints = env.hub.endpoints();
    let pull = Puller::new(&http, &endpoints, CRED);
    upload::chunk(
        &env.ctx,
        &pull,
        UP,
        &env.wire("a.bin"),
        "t1",
        0,
        10,
        &Work::new(),
    )
    .await
    .unwrap();
    upload::finish(
        &env.ctx,
        UP,
        &env.wire("a.bin"),
        10,
        None,
        ConflictMode::Ask,
        &Work::new(),
    )
    .await
    .unwrap();
    assert!(!partial.exists());
    assert!(env.ctx.partials.is_empty());
}

// Unix-only: needs symlinks, a privilege on Windows.
#[cfg(unix)]
#[tokio::test]
async fn an_aborted_upload_and_an_open_that_fails_leave_no_entry() {
    let env = Env::new().await;
    env.open_upload("a.bin").await;
    upload::abort(&env.ctx, UP, &env.wire("a.bin"))
        .await
        .unwrap();
    assert!(env.ctx.partials.is_empty());
    // A symlink at the partial name makes the open fail; nothing was made,
    // but the symlink isn't ours either: it stays, journaled or not.
    let partial = env.upload_partial("b.bin");
    symlink(env.root.join("elsewhere"), &partial).unwrap();
    let e = upload::open(
        &env.ctx,
        UP,
        &env.wire("b.bin"),
        10,
        ConflictMode::Ask,
        &Work::new(),
    )
    .await;
    assert!(e.is_err());
    assert!(std::fs::symlink_metadata(&partial).is_ok());
}

#[tokio::test]
async fn a_crashed_upload_is_swept_after_a_restart() {
    let mut env = Env::new().await;
    let partial = env.upload_partial("a.bin");
    env.open_upload("a.bin").await;
    std::fs::write(&partial, b"half").unwrap();
    // The process dies here; the next one reads the journal from disk.
    env.restart_plain();
    assert!(env.ctx.partials.contains(&partial));
    // The hub knows nothing of this upload, and it is old enough.
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_uploads, 1, "{counts:?}");
    assert!(!partial.exists());
    assert!(env.ctx.partials.is_empty());
    // And the journal on disk no longer lists it.
    env.restart_plain();
    assert!(env.ctx.partials.is_empty());
}

#[tokio::test]
async fn a_live_or_young_or_busy_upload_survives_a_sweep() {
    let mut env = Env::new().await;
    let partial = env.upload_partial("a.bin");
    env.open_upload("a.bin").await;
    std::fs::write(&partial, b"half").unwrap();
    env.restart_plain();
    // The hub still has the session (a paused or resumable job).
    let counts = env.sweep(&[UP], &[], PAST_GRACE);
    assert_eq!(counts, SweepCounts::default());
    assert!(partial.exists());
    // Not live, but younger than the grace period (a job the hub made after
    // it built its list).
    let counts = env.sweep(&[], &[], 1);
    assert_eq!(counts.kept, 1);
    assert_eq!(counts.removed_uploads, 0);
    assert!(partial.exists());
    // Not live and old, but a request is working on it right now.
    {
        let _busy = env.ctx.uploads.acquire(UP).await;
        let counts = env.sweep(&[], &[], PAST_GRACE);
        assert_eq!(counts.kept, 1);
        assert!(partial.exists());
    }
    // The lock is free again and nothing else holds it back.
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_uploads, 1);
    assert!(!partial.exists());
}

#[tokio::test]
async fn activity_moves_the_grace_period_forward() {
    let env = Env::new().await;
    let partial = env.upload_partial("a.bin");
    env.ctx.partials.record_at(
        &partial,
        &Owner::Upload(UP.into()),
        Shape::File,
        now_ms() - 10 * HOUR_MS,
    );
    std::fs::write(&partial, b"x").unwrap();
    env.ctx.partials.touch(&partial);
    let counts = env.sweep(&[], &[], 0);
    assert_eq!((counts.kept, counts.removed_uploads), (1, 0));
    assert!(partial.exists());
}

#[tokio::test]
async fn only_journaled_partials_are_ever_removed() {
    let env = Env::new().await;
    // A partial an older agent left: not in the journal, never touched.
    let old = env.root.join(".keepnet-partial-from-an-older-agent");
    std::fs::write(&old, b"old").unwrap();
    // A user's file that merely looks similar.
    let other = env.root.join(".keepnet-partial-user-file");
    std::fs::write(&other, b"mine").unwrap();
    env.open_upload("a.bin").await;
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_uploads, 1);
    assert!(old.exists() && other.exists());
}

// Unix-only: needs symlinks, a privilege on Windows.
#[cfg(unix)]
#[tokio::test]
async fn a_swapped_in_symlink_or_folder_is_left_alone() {
    let env = Env::new().await;
    let precious = env.root.join("precious");
    std::fs::create_dir(&precious).unwrap();
    std::fs::write(precious.join("keep"), b"k").unwrap();
    // The journaled upload partial (a file) was replaced by a symlink.
    let partial = env.upload_partial("a.bin");
    env.open_upload("a.bin").await;
    std::fs::remove_file(&partial).unwrap();
    symlink(&precious, &partial).unwrap();
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_uploads, 0);
    assert_eq!(counts.forgotten, 1);
    assert!(std::fs::symlink_metadata(&partial).unwrap().is_symlink());
    assert!(precious.join("keep").exists());
    assert!(env.ctx.partials.is_empty());
    // A stage journaled as a file that is now a folder with contents.
    let stage = env.stage("b");
    env.open_receive("b", EntryKind::File).await;
    std::fs::remove_file(&stage).unwrap();
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("new"), b"n").unwrap();
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_receives, 0);
    assert!(stage.join("new").exists());
}

#[tokio::test]
async fn a_read_only_path_keeps_its_partial() {
    let env = Env::with_read_only(|root| vec![root.join("ro")]).await;
    let partial = env.root.join("ro").join(format!(".keepnet-partial-{UP}"));
    std::fs::create_dir_all(env.root.join("ro")).unwrap();
    // The folder became read-only after the partial was made.
    env.ctx
        .partials
        .record(&partial, &Owner::Upload(UP.into()), Shape::File);
    std::fs::write(&partial, b"x").unwrap();
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!((counts.kept, counts.removed_uploads), (1, 0));
    assert!(partial.exists());
    assert!(env.ctx.partials.contains(&partial));
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[tokio::test]
async fn receive_stages_of_both_kinds_are_swept_unless_live() {
    let mut env = Env::new().await;
    // A folder stage with a read-only folder inside (permissions copied from
    // the source).
    let stage = env.stage("tree");
    env.open_receive("tree", EntryKind::Dir).await;
    std::fs::create_dir(stage.join("ro")).unwrap();
    std::fs::write(stage.join("ro").join("f"), b"f").unwrap();
    {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(stage.join("ro"), std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    env.restart_plain();
    // A paused or failed job still owns its stage.
    assert_eq!(env.sweep(&[], &[RID], PAST_GRACE), SweepCounts::default());
    assert!(stage.exists());
    // A job that is gone does not.
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_receives, 1, "{counts:?}");
    assert!(!stage.exists());
    // A file stage too.
    let file_stage = env.stage("one.bin");
    env.open_receive("one.bin", EntryKind::File).await;
    assert!(file_stage.exists());
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!(counts.removed_receives, 1);
    assert!(!file_stage.exists());
}

#[tokio::test]
async fn finished_and_aborted_receives_leave_no_entry() {
    let env = Env::new().await;
    env.open_receive("one.bin", EntryKind::File).await;
    env.hub.offer("rt", Offer::Bytes(b"data".to_vec()));
    env.receive(WriteRequest::ReceiveChunk {
        receive_id: RID.into(),
        path: env.wire("one.bin"),
        rel: String::new(),
        transfer_id: "rt".into(),
        offset: 0,
        length: 4,
    })
    .await
    .unwrap();
    env.receive(WriteRequest::ReceiveFinish {
        receive_id: RID.into(),
        path: env.wire("one.bin"),
        size: 4,
        mtime_ms: None,
        mode: None,
        conflict: ConflictMode::Ask,
    })
    .await
    .unwrap();
    assert!(env.root.join("one.bin").exists());
    assert!(env.ctx.partials.is_empty());
    env.open_receive("two", EntryKind::Dir).await;
    assert_eq!(env.ctx.partials.len(), 1);
    env.receive(WriteRequest::ReceiveAbort {
        receive_id: RID.into(),
        path: env.wire("two"),
    })
    .await
    .unwrap();
    assert!(env.ctx.partials.is_empty());
}

#[tokio::test]
async fn local_partials_are_journaled_while_they_exist_and_removed_at_the_next_start() {
    let mut env = Env::new().await;
    let journal = env.ctx.partials.clone();
    // A quick edit or a copy that finished: the guard forgets it.
    let done = env.root.join(".keepnet-partial-0000000000000001");
    std::fs::write(&done, b"x").unwrap();
    drop(journal.local(&done, Shape::File));
    assert!(journal.is_empty());
    // Crashes: the guard never ran, so the entries are on disk.
    let file = env.root.join(".keepnet-partial-0000000000000002");
    let dir = env.root.join(".keepnet-partial-0000000000000003");
    let mismatch = env.root.join(".keepnet-partial-0000000000000004");
    let renamed = env.root.join("not-a-partial-name");
    for (p, shape) in [
        (&file, Shape::File),
        (&dir, Shape::Dir),
        (&mismatch, Shape::Dir),
        (&renamed, Shape::File),
    ] {
        std::mem::forget(journal.local(p, shape));
    }
    std::fs::write(&file, b"half").unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("inner"), b"i").unwrap();
    // Journaled as a folder, but now a file: not what was recorded.
    std::fs::write(&mismatch, b"mine").unwrap();
    // Journaled, but without a partial name: never removed.
    std::fs::write(&renamed, b"keep").unwrap();
    env.restart_plain();
    let guard = WriteGuard::with_case(&[], false).unwrap();
    let (removed, kept) = env.ctx.partials.sweep_inherited_local(&guard);
    assert_eq!((removed, kept), (2, 0));
    assert!(!file.exists() && !dir.exists());
    assert!(mismatch.exists() && renamed.exists());
    assert!(env.ctx.partials.is_empty());
    // The same sweep run again has nothing to do.
    assert_eq!(env.ctx.partials.sweep_inherited_local(&guard), (0, 0));
}

#[tokio::test]
async fn local_partials_under_a_read_only_path_stay_journaled() {
    let mut env = Env::new().await;
    let ro = env.root.join("ro");
    std::fs::create_dir(&ro).unwrap();
    let partial = ro.join(".keepnet-partial-0000000000000005");
    std::mem::forget(env.ctx.partials.local(&partial, Shape::File));
    std::fs::write(&partial, b"x").unwrap();
    env.restart_plain();
    let guard = WriteGuard::with_case(&[ro.to_str().unwrap().to_string()], false).unwrap();
    assert_eq!(env.ctx.partials.sweep_inherited_local(&guard), (0, 1));
    assert!(partial.exists());
    assert!(env.ctx.partials.contains(&partial));
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[test]
fn the_journal_survives_a_torn_line_and_stays_small() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(JOURNAL_FILE);
    let journal = PartialJournal::open(&file, GRACE);
    let keep = dir.path().join(".keepnet-partial-keepkeepkeepkeep");
    journal.record(
        &keep,
        &Owner::Upload("keepkeepkeepkeep".into()),
        Shape::File,
    );
    for i in 0..2000 {
        let p = dir.path().join(format!(".keepnet-partial-{i:016}"));
        journal.record(&p, &Owner::Local, Shape::File);
        journal.forget(&p);
    }
    assert_eq!(journal.len(), 1);
    let lines = std::fs::read_to_string(&file).unwrap().lines().count();
    assert!(lines < 600, "{lines} lines for one live entry");
    drop(journal);
    // A crash while appending leaves half a line.
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str("{\"op\":\"add\",\"path\":\"/x\",\"ki");
    std::fs::write(&file, text).unwrap();
    let journal = PartialJournal::open(&file, GRACE);
    assert_eq!(journal.len(), 1);
    assert!(journal.contains(&keep));
    // Opening compacted the file down to the live entry.
    assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 1);
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[test]
fn the_journal_is_owner_only() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(JOURNAL_FILE);
    let journal = PartialJournal::open(&file, GRACE);
    journal.record(
        &dir.path().join(".keepnet-partial-x"),
        &Owner::Local,
        Shape::File,
    );
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
}

#[test]
fn an_unwritable_journal_doesnt_stop_the_work() {
    let dir = tempfile::tempdir().unwrap();
    // The "file" is a folder: it can be neither read nor replaced.
    let file = dir.path().join(JOURNAL_FILE);
    std::fs::create_dir(&file).unwrap();
    let journal = PartialJournal::open(&file, GRACE);
    let p = dir.path().join(".keepnet-partial-y");
    journal.record(&p, &Owner::Local, Shape::File);
    // Still tracked in memory for this process.
    assert!(journal.contains(&p));
    journal.forget(&p);
    assert!(journal.is_empty());
}

// Unix-only: needs Unix-only APIs.
#[cfg(unix)]
#[test]
fn try_acquire_never_waits_and_cleans_up() {
    let locks = UploadLocks::default();
    let first = locks.try_acquire("abc").unwrap();
    assert!(locks.try_acquire("abc").is_none());
    assert!(locks.try_acquire("other").is_some());
    drop(first);
    assert!(locks.try_acquire("abc").is_some());
    assert_eq!(locks.len(), 0);
}

#[tokio::test]
async fn copies_and_quick_edits_leave_the_journal_empty() {
    let env = Env::new().await;
    std::fs::create_dir_all(env.root.join("src/sub")).unwrap();
    std::fs::write(env.root.join("src/sub/f"), b"data").unwrap();
    std::fs::create_dir(env.root.join("dst")).unwrap();
    let ctx = env.ctx.clone();
    let (src, dst) = (env.wire("src"), env.wire("dst"));
    tokio::task::spawn_blocking(move || {
        super::super::copy::transfer(
            &ctx,
            keepnet_proto::agent::write::TransferOp::Copy,
            &src,
            &dst,
            ConflictMode::Ask,
            &Work::new(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(env.root.join("dst/src/sub/f").exists());
    assert!(env.ctx.partials.is_empty());
    // A copy that fails halfway cleans up and forgets too.
    let ctx = env.ctx.clone();
    let (src, dst) = (env.wire("src"), env.wire("dst"));
    let work = Work::new();
    work.cancel();
    let r = tokio::task::spawn_blocking(move || {
        super::super::copy::transfer(
            &ctx,
            keepnet_proto::agent::write::TransferOp::Copy,
            &src,
            &dst,
            ConflictMode::KeepBoth,
            &work,
        )
    })
    .await
    .unwrap();
    assert!(r.is_err());
    assert!(env.ctx.partials.is_empty());
    // A quick edit.
    env.hub.offer("edit", Offer::Bytes(b"new text".to_vec()));
    let http = crate::tls::http_client(crate::tls::client_config(None).unwrap()).unwrap();
    let endpoints = env.hub.endpoints();
    let pull = Puller::new(&http, &endpoints, CRED);
    upload::write_file(
        &env.ctx,
        &pull,
        &env.wire("note.txt"),
        "edit",
        8,
        None,
        &Work::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(env.root.join("note.txt")).unwrap(),
        b"new text"
    );
    assert!(env.ctx.partials.is_empty());
    // One whose bytes never come.
    env.hub.offer("gone", Offer::Gone);
    let r = upload::write_file(
        &env.ctx,
        &pull,
        &env.wire("n2.txt"),
        "gone",
        8,
        None,
        &Work::new(),
    )
    .await;
    assert!(r.is_err());
    assert!(env.ctx.partials.is_empty());
    assert!(!std::fs::read_dir(&env.root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".keepnet-partial")
    }));
}

#[tokio::test]
async fn local_partials_in_protected_places_are_never_looked_at_until_the_grant() {
    let mut env = Env::new().await;
    let docs = env.root.join("Documents");
    std::fs::create_dir(&docs).unwrap();
    // Not on disk: a look would find it gone and forget the entry, so an
    // entry that stays proves nothing was looked at.
    let partial = docs.join(".keepnet-partial-0000000000000006");
    std::mem::forget(env.ctx.partials.local(&partial, Shape::File));
    env.restart_plain();
    let policy = crate::tcc::force_policy_for_tests(&env.root, false);
    let guard = WriteGuard::with_case(&[], false).unwrap();
    assert_eq!(env.ctx.partials.sweep_inherited_local(&guard), (0, 1));
    assert!(env.ctx.partials.contains(&partial));
    // A later connect tries again and still leaves it.
    assert_eq!(env.ctx.partials.sweep_inherited_local(&guard), (0, 1));
    policy.set_granted(true);
    assert_eq!(env.ctx.partials.sweep_inherited_local(&guard), (0, 0));
    assert!(env.ctx.partials.is_empty());
}

#[tokio::test]
async fn the_sweep_leaves_partials_in_protected_places_journaled() {
    let env = Env::new().await;
    let docs = env.root.join("Documents");
    std::fs::create_dir(&docs).unwrap();
    let partial = docs.join(format!(".keepnet-partial-{UP}"));
    env.ctx
        .partials
        .record(&partial, &Owner::Upload(UP.into()), Shape::File);
    std::fs::write(&partial, b"x").unwrap();
    let policy = crate::tcc::force_policy_for_tests(&env.root, false);
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!((counts.kept, counts.removed_uploads), (1, 0));
    assert!(partial.exists());
    assert!(env.ctx.partials.contains(&partial));
    policy.set_granted(true);
    let counts = env.sweep(&[], &[], PAST_GRACE);
    assert_eq!((counts.kept, counts.removed_uploads), (0, 1));
    assert!(!partial.exists());
}
