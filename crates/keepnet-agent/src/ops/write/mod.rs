//! `fs.write` (M4): every operation that changes files. See
//! `keepnet_proto::agent::write` for the protocol and the rules.
//!
//! Layout (one owner per file):
//! - [`guard`]: read-only paths and path safety; every path that will be
//!   created, changed or removed goes through [`guard::WriteGuard::check`].
//! - [`fsutil`]: rename without overwriting, fsync, mtimes, tree removal.
//! - [`conflict`]: picks the destination under a `ConflictMode`.
//! - [`partials`]: the journal of every partial file the agent makes, and
//!   the sweep that removes the ones no job owns any more.
//! - [`upload`]: resumable uploads and whole-file writes, pulling bytes from
//!   the hub.
//! - [`basic`]: mkdir, rename, permanent delete.
//! - [`copy`]: copy and move within the node (reflink / clonefile / block
//!   cloning with a plain-copy fallback).
//! - [`trash`]: trash, list, restore, purge.
//!
//! Blocking work runs on the blocking pool with a [`Work`] handle for
//! progress and cancellation; [`handle`] turns its progress into keepalive
//! frames and tells the indexer about every change.

pub mod basic;
pub mod conflict;
pub mod copy;
pub mod fsutil;
pub mod guard;
pub mod partials;
pub mod receipt;
pub mod receive;
pub mod trash;
pub mod upload;

use crate::config::AgentConfig;
use crate::dispatch::{Ctx, Out, respond};
use crate::ops::gate;
use keepnet_proto::agent::AgentResponse;
use keepnet_proto::agent::write::{TransferOp, WriteRequest, WriteResponse};
use keepnet_proto::{ErrorBody, path};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// How often a running request tells the hub it is still alive (the hub's
/// per-frame timeout is 30 s; the protocol asks for half of
/// `WRITE_KEEPALIVE_SECS`).
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

/// Everything write operations need, built once per connection from the
/// agent config.
pub struct WriteCtx {
    pub guard: guard::WriteGuard,
    pub trash: trash::TrashConfig,
    pub uploads: upload::UploadLocks,
    /// Finished copies from other nodes, shared by every connection of the
    /// process (see [`receipt`]).
    pub receipts: Arc<receipt::Receipts>,
    /// Every partial file this agent has made and not yet finished or
    /// removed, for the sweep (see [`partials`]).
    pub partials: Arc<partials::PartialJournal>,
}

impl WriteCtx {
    /// Read-only paths and trash settings from the agent config.
    pub fn from_config(cfg: &AgentConfig) -> anyhow::Result<WriteCtx> {
        Self::from_config_with(cfg, Arc::default())
    }

    /// Like [`Self::from_config`], journaling partial files in `partials`
    /// (one journal for the whole agent process).
    pub fn from_config_with(
        cfg: &AgentConfig,
        partials: Arc<partials::PartialJournal>,
    ) -> anyhow::Result<WriteCtx> {
        let guard =
            guard::WriteGuard::new(&cfg.read_only_paths).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(WriteCtx {
            guard,
            trash: trash::TrashConfig {
                roots: cfg.trash_roots.iter().map(PathBuf::from).collect(),
                home: dirs::home_dir(),
                roots_only: cfg.trash_roots_only,
            },
            uploads: upload::UploadLocks::default(),
            receipts: receipt::Receipts::process_wide(),
            partials,
        })
    }

    /// The configured read-only paths as normalized wire paths, for the
    /// `Hello`.
    pub fn read_only_wire_paths(cfg: &AgentConfig) -> Vec<String> {
        cfg.read_only_paths
            .iter()
            .filter_map(|p| crate::readonly::to_wire(p))
            .collect()
    }
}

/// Runs blocking filesystem work on the blocking pool, on the slots of the
/// request's [`gate::Scope`] (set by [`handle`]): when the mounts it touches
/// have none free, it fails at once with `Timeout`.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ErrorBody> + Send + 'static,
) -> Result<T, ErrorBody> {
    gate::blocking("write", f).await?
}

/// The slots a write request uses: which pool of each mount it touches and
/// which mounts. Opening, probing and renaming are quick; anything that moves
/// bytes or walks a tree holds a thread for as long as it takes, so it has
/// the long pool (see [`gate`]).
fn scope_of(req: &WriteRequest) -> gate::Scope {
    use WriteRequest as R;
    use gate::{Class, Scope};
    match req {
        R::UploadOpen { path, .. }
        | R::UploadStatus { path, .. }
        | R::UploadAbort { path, .. }
        | R::Mkdir { path }
        | R::Rename { path, .. }
        | R::ReceiveOpen { path, .. }
        | R::ReceiveMkdir { path, .. }
        | R::ReceiveStatus { path, .. }
        | R::ReceiveMeta { path, .. }
        | R::ReceiveDiscard { path, .. }
        | R::ReceiveAbort { path, .. } => Scope::paths(Class::Quick, &[path]),
        R::UploadChunk { path, .. }
        | R::UploadFinish { path, .. }
        | R::WriteFile { path, .. }
        | R::Trash { path }
        | R::Delete { path }
        | R::ReceiveChunk { path, .. }
        | R::ReceiveFinish { path, .. } => Scope::paths(Class::Long, &[path]),
        R::Transfer {
            source, dest_dir, ..
        } => Scope::paths(Class::Long, &[source, dest_dir]),
        // The trash spans every volume: its own key.
        R::TrashList
        | R::Restore { .. }
        | R::Purge { .. }
        | R::PurgeExpired { .. }
        | R::EmptyTrash => Scope::named(Class::Long, "the trash"),
    }
}

/// Progress and cancellation shared between [`handle`] and blocking work.
/// Cheap to clone. Dropping the request (hub `Cancel`) sets `cancel`.
#[derive(Clone, Default)]
pub struct Work {
    cancel: Arc<AtomicBool>,
    bytes_done: Arc<AtomicU64>,
    /// `u64::MAX` = unknown.
    bytes_total: Arc<AtomicU64>,
}

impl Work {
    pub fn new() -> Self {
        let w = Self::default();
        w.bytes_total.store(u64::MAX, Ordering::Relaxed);
        w
    }
    /// True once the request was cancelled; long loops check it between
    /// steps and stop (cleaning up partial results).
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    /// `Err(Cancelled)` once cancelled.
    pub fn check(&self) -> Result<(), ErrorBody> {
        if self.cancelled() {
            Err(ErrorBody::new(
                keepnet_proto::ErrorCode::Cancelled,
                "the request was cancelled",
            ))
        } else {
            Ok(())
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn add_bytes(&self, n: u64) {
        self.bytes_done.fetch_add(n, Ordering::Relaxed);
    }
    pub fn set_total(&self, n: u64) {
        self.bytes_total.store(n, Ordering::Relaxed);
    }
    pub fn bytes_done(&self) -> u64 {
        self.bytes_done.load(Ordering::Relaxed)
    }
    pub fn bytes_total(&self) -> Option<u64> {
        match self.bytes_total.load(Ordering::Relaxed) {
            u64::MAX => None,
            n => Some(n),
        }
    }
}

/// Sets the request's [`Work`] to cancelled when dropped: the hub's `Cancel`
/// aborts the request's task, and the blocking work notices at its next check.
pub(crate) struct CancelOnDrop(pub(crate) Work);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// What a finished operation tells the dispatcher: the answer and the paths
/// the index should look at again.
struct Finished {
    result: Result<WriteResponse, ErrorBody>,
    changed: Vec<String>,
}

impl Finished {
    fn of(
        result: Result<WriteResponse, ErrorBody>,
        changed: impl FnOnce(&WriteResponse) -> Vec<String>,
    ) -> Self {
        let changed = result.as_ref().map(changed).unwrap_or_default();
        Finished { result, changed }
    }

    /// The answer's entry path (`Done`), if it has one.
    fn entry_path(r: &WriteResponse) -> Vec<String> {
        match r {
            WriteResponse::Done { entry } => vec![entry.path.clone()],
            _ => Vec::new(),
        }
    }
}

fn normalized(p: &str) -> String {
    path::normalize(p).unwrap_or_else(|_| p.to_string())
}

/// Serves one `fs.write` request to completion (called by `dispatch`).
pub async fn handle(ctx: &Ctx, out: &Out, id: u64, req: WriteRequest) {
    handle_every(ctx, out, id, req, PROGRESS_EVERY).await;
}

async fn handle_every(ctx: &Ctx, out: &Out, id: u64, req: WriteRequest, every: Duration) {
    let work = Work::new();
    let _cancel = CancelOnDrop(work.clone());
    let write = ctx.write.clone();
    let scope = scope_of(&req);
    let run = scope.run(run(ctx, &write, &work, req));
    tokio::pin!(run);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let finished = loop {
        tokio::select! {
            f = &mut run => break f,
            _ = ticker.tick() => {
                let progress = WriteResponse::Progress {
                    bytes_done: work.bytes_done(),
                    bytes_total: work.bytes_total(),
                };
                if !respond(out, id, true, Ok(AgentResponse::Write(progress))).await {
                    // The connection is gone: stop the work.
                    return;
                }
            }
        }
    };
    if !finished.changed.is_empty() {
        ctx.index.note_written(finished.changed);
    }
    respond(out, id, false, finished.result.map(AgentResponse::Write)).await;
}

async fn run(ctx: &Ctx, write: &Arc<WriteCtx>, work: &Work, req: WriteRequest) -> Finished {
    let pull = upload::Puller::new(&ctx.http, &ctx.endpoints, &ctx.credential);
    // Runs `f` on the blocking pool with this request's context and work.
    macro_rules! on_pool {
        ($f:expr) => {{
            let (write, work) = (write.clone(), work.clone());
            blocking(move || $f(&write, &work)).await
        }};
    }
    match req {
        WriteRequest::UploadOpen {
            upload_id,
            path,
            size,
            conflict,
        } => match upload::open(write, &upload_id, &path, size, conflict, work).await {
            Ok((response, created)) => Finished {
                result: Ok(response),
                changed: created.into_iter().collect(),
            },
            Err(e) => Finished {
                result: Err(e),
                changed: Vec::new(),
            },
        },
        WriteRequest::UploadChunk {
            upload_id,
            path,
            transfer_id,
            offset,
            length,
        } => {
            let r = upload::chunk(
                write,
                &pull,
                &upload_id,
                &path,
                &transfer_id,
                offset,
                length,
                work,
            )
            .await;
            Finished::of(r, |_| Vec::new())
        }
        WriteRequest::UploadStatus { upload_id, path } => {
            Finished::of(upload::status(write, &upload_id, &path).await, |_| {
                Vec::new()
            })
        }
        WriteRequest::UploadFinish {
            upload_id,
            path,
            size,
            mtime_ms,
            conflict,
        } => {
            let r = upload::finish(write, &upload_id, &path, size, mtime_ms, conflict, work).await;
            Finished::of(r, Finished::entry_path)
        }
        WriteRequest::UploadAbort { upload_id, path } => {
            Finished::of(upload::abort(write, &upload_id, &path).await, |_| {
                Vec::new()
            })
        }
        WriteRequest::WriteFile {
            path,
            transfer_id,
            length,
            expect,
        } => {
            let r =
                upload::write_file(write, &pull, &path, &transfer_id, length, expect, work).await;
            Finished::of(r, Finished::entry_path)
        }
        WriteRequest::Mkdir { path } => {
            let r = on_pool!(move |w: &WriteCtx, k: &Work| basic::mkdir(w, &path, k));
            Finished::of(r, Finished::entry_path)
        }
        WriteRequest::Rename { path, new_name } => {
            let old = normalized(&path);
            let r = on_pool!(move |w: &WriteCtx, k: &Work| basic::rename(w, &path, &new_name, k));
            Finished::of(r, |r| {
                let mut v = vec![old];
                v.extend(Finished::entry_path(r));
                v
            })
        }
        WriteRequest::Delete { path } => {
            // Even a delete that failed halfway changed things.
            let changed = vec![normalized(&path)];
            let r = on_pool!(move |w: &WriteCtx, k: &Work| basic::delete(w, &path, k));
            Finished { result: r, changed }
        }
        WriteRequest::Transfer {
            transfer_op,
            source,
            dest_dir,
            conflict,
        } => {
            let moved = (transfer_op == TransferOp::Move).then(|| normalized(&source));
            let r = on_pool!(move |w: &WriteCtx, k: &Work| copy::transfer(
                w,
                transfer_op,
                &source,
                &dest_dir,
                conflict,
                k
            ));
            Finished::of(r, |r| {
                let mut v = Finished::entry_path(r);
                if matches!(r, WriteResponse::Done { .. }) {
                    v.extend(moved);
                }
                v
            })
        }
        WriteRequest::Trash { path } => {
            let original = normalized(&path);
            let r = on_pool!(move |w: &WriteCtx, k: &Work| trash::trash(w, &path, k)
                .map(|item| WriteResponse::Trashed { item }));
            Finished::of(r, |_| vec![original])
        }
        WriteRequest::TrashList => {
            let r = on_pool!(move |w: &WriteCtx, k: &Work| trash::list(w, k)
                .map(|(items, unreadable)| WriteResponse::TrashItems { items, unreadable }));
            Finished::of(r, |_| Vec::new())
        }
        WriteRequest::Restore { id } => {
            let r = on_pool!(move |w: &WriteCtx, k: &Work| trash::restore(w, &id, k)
                .map(|entry| WriteResponse::Done { entry }));
            Finished::of(r, Finished::entry_path)
        }
        WriteRequest::Purge { id } => {
            let r =
                on_pool!(move |w: &WriteCtx, k: &Work| trash::purge(w, &id, k)
                    .map(|()| WriteResponse::Ack));
            Finished::of(r, |_| Vec::new())
        }
        WriteRequest::PurgeExpired { max_age_ms } => {
            // The cutoff comes from this machine's clock, the same one that stamped the items.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            let older_than_ms = now.saturating_sub(max_age_ms.max(0));
            let r =
                on_pool!(
                    move |w: &WriteCtx, k: &Work| trash::purge_expired(w, older_than_ms, k)
                        .map(|count| WriteResponse::Purged { count })
                );
            Finished::of(r, |_| Vec::new())
        }
        WriteRequest::EmptyTrash => {
            let r = on_pool!(move |w: &WriteCtx, k: &Work| trash::empty(w, k)
                .map(|count| WriteResponse::Purged { count }));
            Finished::of(r, |_| Vec::new())
        }
        req @ (WriteRequest::ReceiveOpen { .. }
        | WriteRequest::ReceiveMkdir { .. }
        | WriteRequest::ReceiveChunk { .. }
        | WriteRequest::ReceiveStatus { .. }
        | WriteRequest::ReceiveMeta { .. }
        | WriteRequest::ReceiveDiscard { .. }
        | WriteRequest::ReceiveFinish { .. }
        | WriteRequest::ReceiveAbort { .. }) => {
            let (result, changed) = receive::run(write, &pull, req, work).await;
            Finished { result, changed }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::upload::tests::{FakeHub, Offer};
    use super::*;
    use crate::config::IndexConfig;
    use crate::index::Indexer;
    use keepnet_proto::ErrorCode;
    use keepnet_proto::agent::{AgentMessage, ResponseFrame, ResponseResult};
    use keepnet_proto::api::ConflictMode;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_util::sync::CancellationToken;

    struct Rig {
        _dir: tempfile::TempDir,
        root: PathBuf,
        ctx: Ctx,
        hub: FakeHub,
        stop: CancellationToken,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.stop.cancel();
        }
    }

    async fn rig(read_only: impl FnOnce(&std::path::Path) -> Vec<PathBuf>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("files");
        std::fs::create_dir_all(&root).unwrap();
        let hub = FakeHub::start("kac_test.secret").await;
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
            credential: "kac_test.secret".into(),
            allow_insecure_http: false,
            ca_cert: None,
            read_only_paths: read_only(&root).iter().map(|p| wire(p)).collect(),
            trash_roots: vec![base.join("trash").to_str().unwrap().to_string()],
            trash_roots_only: true,
            start_path: None,
            places: Vec::new(),
            default_places: true,
            index: IndexConfig::default(),
        };
        std::fs::create_dir_all(base.join("trash")).unwrap();
        let ctx = Ctx {
            http: crate::tls::http_client(crate::tls::client_config(None).unwrap()).unwrap(),
            endpoints: hub.endpoints(),
            credential: "kac_test.secret".into(),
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

    fn decode(msg: Message) -> ResponseFrame {
        let Message::Text(text) = msg else {
            panic!("not a text frame")
        };
        match serde_json::from_str::<AgentMessage>(&text).unwrap() {
            AgentMessage::Response(r) => r,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Runs a request to its end and returns every frame it sent.
    async fn call(rig: &Rig, req: WriteRequest) -> Vec<ResponseFrame> {
        let (out, mut rx) = mpsc::channel(64);
        handle_every(&rig.ctx, &out, 7, req, Duration::from_millis(40)).await;
        drop(out);
        let mut frames = Vec::new();
        while let Some(m) = rx.recv().await {
            frames.push(decode(m));
        }
        assert!(frames.iter().all(|f| f.id == 7));
        let last = frames.last().expect("no answer");
        assert!(!last.more, "the last frame must end the answer");
        assert!(frames[..frames.len() - 1].iter().all(|f| f.more));
        frames
    }

    fn final_response(frames: &[ResponseFrame]) -> Result<WriteResponse, ErrorBody> {
        match &frames.last().unwrap().result {
            ResponseResult::Ok(AgentResponse::Write(r)) => Ok(r.clone()),
            ResponseResult::Err(e) => Err(e.clone()),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn wire(p: &std::path::Path) -> String {
        crate::paths::wire(p)
    }

    /// A native absolute path for the Unix-style `p`: `/srv/data` is
    /// `C:\srv\data` on Windows (a doubled slash stays one separator there).
    fn native(p: &str) -> String {
        if cfg!(windows) {
            format!("C:{}", p.replace('/', "\\"))
        } else {
            p.to_string()
        }
    }

    /// The wire form of [`native`] for a normalized `p`.
    fn on_drive(p: &str) -> String {
        if cfg!(windows) {
            format!("/C:{p}")
        } else {
            p.to_string()
        }
    }

    #[test]
    fn requests_are_classed_by_what_they_do_and_keyed_by_where() {
        use gate::Class;
        let key = |p: &str| gate::Gate::system().key(p);
        let quick = scope_of(&WriteRequest::Mkdir {
            path: "/data/new".into(),
        });
        assert_eq!(quick.class(), Class::Quick);
        assert_eq!(quick.keys(), [key("/data/new")]);
        let long = scope_of(&WriteRequest::Delete {
            path: "/data/tree".into(),
        });
        assert_eq!(long.class(), Class::Long);
        // A copy holds a slot on the mount it reads and the one it writes.
        let copy = scope_of(&WriteRequest::Transfer {
            transfer_op: TransferOp::Copy,
            source: "/data/a".into(),
            dest_dir: "/data/b".into(),
            conflict: ConflictMode::Ask,
        });
        assert_eq!(copy.class(), Class::Long);
        assert_eq!(copy.keys(), [key("/data/a")]);
        // The trash spans volumes and has a key of its own.
        let trash = scope_of(&WriteRequest::EmptyTrash);
        assert_eq!(trash.class(), Class::Long);
        assert_eq!(trash.keys(), [gate::MountKey::named("the trash")]);
    }

    #[tokio::test]
    async fn write_work_on_a_key_with_every_slot_stuck_fails_fast_and_other_keys_run() {
        use super::super::gate::hang::Hang;
        use gate::{Class, Gate, Scope};
        // A key of this test's own, so nothing else running is affected.
        let stuck_scope = Scope::named(Class::Quick, "write test: stuck mount");
        let hang = Hang::new();
        let stuck: Vec<_> = (0..gate::QUICK_SLOTS)
            .map(|_| Gate::system().spawn(&stuck_scope, hang.work()).unwrap())
            .collect();
        hang.started(gate::QUICK_SLOTS).await;
        let refused = stuck_scope
            .clone()
            .run(async { blocking(|| Ok(1)).await })
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Timeout);
        let other = Scope::named(Class::Quick, "write test: other mount");
        assert_eq!(
            other.run(async { blocking(|| Ok(2)).await }).await.unwrap(),
            2
        );
        hang.release_all().await;
        for h in stuck {
            h.await.unwrap();
        }
    }

    #[tokio::test]
    async fn config_builds_the_guard_and_the_trash_settings() {
        let cfg = AgentConfig {
            hub_url: "https://hub.example.lan".into(),
            node_id: "n".into(),
            node_name: "node-a".into(),
            credential: "c".into(),
            allow_insecure_http: false,
            ca_cert: None,
            read_only_paths: vec![native("//srv/data//backup/"), native("/srv/other")],
            trash_roots: vec![native("/srv/data/trash")],
            trash_roots_only: true,
            start_path: None,
            places: Vec::new(),
            default_places: true,
            index: IndexConfig::default(),
        };
        let w = WriteCtx::from_config(&cfg).unwrap();
        assert_eq!(w.trash.roots, [PathBuf::from(native("/srv/data/trash"))]);
        assert!(w.trash.roots_only);
        assert_eq!(
            w.guard
                .check(&on_drive("/srv/data/backup/a"))
                .unwrap_err()
                .code,
            ErrorCode::ReadOnlyPath
        );
        assert!(w.guard.check(&on_drive("/srv/data/a")).is_ok());
        // The hello carries them as normalized wire paths.
        assert_eq!(
            WriteCtx::read_only_wire_paths(&cfg),
            [on_drive("/srv/data/backup"), on_drive("/srv/other")]
        );
        let mut bad = cfg.clone();
        bad.read_only_paths = vec!["relative".into()];
        assert!(WriteCtx::from_config(&bad).is_err());
    }

    #[tokio::test]
    async fn folders_rename_and_delete_run_through_the_dispatcher() {
        let rig = rig(|_| Vec::new()).await;
        let dir = rig.root.join("new");
        let frames = call(&rig, WriteRequest::Mkdir { path: wire(&dir) }).await;
        assert!(matches!(
            final_response(&frames),
            Ok(WriteResponse::Done { .. })
        ));
        assert!(dir.is_dir());

        let again = call(&rig, WriteRequest::Mkdir { path: wire(&dir) }).await;
        assert_eq!(
            final_response(&again).unwrap_err().code,
            ErrorCode::Conflict
        );

        let frames = call(
            &rig,
            WriteRequest::Rename {
                path: wire(&dir),
                new_name: "renamed".into(),
            },
        )
        .await;
        match final_response(&frames).unwrap() {
            WriteResponse::Done { entry } => assert_eq!(entry.name, "renamed"),
            other => panic!("{other:?}"),
        }
        assert!(rig.root.join("renamed").is_dir());

        let frames = call(
            &rig,
            WriteRequest::Delete {
                path: wire(&rig.root.join("renamed")),
            },
        )
        .await;
        assert_eq!(final_response(&frames).unwrap(), WriteResponse::Ack);
        assert!(!rig.root.join("renamed").exists());
    }

    #[tokio::test]
    async fn read_only_refusals_come_back_as_errors_and_change_nothing() {
        let rig = rig(|root| vec![root.join("ro")]).await;
        let ro = rig.root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::write(ro.join("f.txt"), b"x").unwrap();
        crate::paths::symlink(&ro, rig.root.join("alias")).unwrap();
        for req in [
            WriteRequest::Mkdir {
                path: wire(&ro.join("x")),
            },
            WriteRequest::Mkdir {
                path: wire(&rig.root.join("alias/x")),
            },
            WriteRequest::Delete { path: wire(&ro) },
            WriteRequest::Delete {
                path: wire(&rig.root.join("alias/f.txt")),
            },
            WriteRequest::Rename {
                path: wire(&ro),
                new_name: "y".into(),
            },
            WriteRequest::Trash {
                path: wire(&ro.join("f.txt")),
            },
            WriteRequest::Transfer {
                transfer_op: TransferOp::Move,
                source: wire(&ro.join("f.txt")),
                dest_dir: wire(&rig.root),
                conflict: keepnet_proto::api::ConflictMode::Ask,
            },
            WriteRequest::Transfer {
                transfer_op: TransferOp::Copy,
                source: wire(&ro.join("f.txt")),
                dest_dir: wire(&ro),
                conflict: keepnet_proto::api::ConflictMode::KeepBoth,
            },
        ] {
            let frames = call(&rig, req.clone()).await;
            assert_eq!(
                final_response(&frames).unwrap_err().code,
                ErrorCode::ReadOnlyPath,
                "{req:?}"
            );
        }
        let names: Vec<_> = std::fs::read_dir(&ro)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["f.txt"]);
        assert_eq!(std::fs::read(ro.join("f.txt")).unwrap(), b"x");
    }

    #[tokio::test]
    async fn a_running_chunk_sends_progress_and_stops_when_cancelled() {
        let rig = rig(|_| Vec::new()).await;
        rig.hub.offer("slow", Offer::Stall(vec![1; 7]));
        let up = "upload-0123456789abcdef".to_string();
        let target = wire(&rig.root.join("big.bin"));
        let open = WriteRequest::UploadOpen {
            upload_id: up.clone(),
            path: target.clone(),
            size: 100,
            conflict: ConflictMode::Ask,
        };
        let frames = call(&rig, open).await;
        assert_eq!(
            final_response(&frames).unwrap(),
            WriteResponse::UploadState { offset: 0 }
        );

        let ctx = Arc::new(rig);
        let (out, mut rx) = mpsc::channel(64);
        let task = {
            let ctx = ctx.clone();
            let req = WriteRequest::UploadChunk {
                upload_id: up.clone(),
                path: target.clone(),
                transfer_id: "slow".into(),
                offset: 0,
                length: 100,
            };
            tokio::spawn(async move {
                handle_every(&ctx.ctx, &out, 9, req, Duration::from_millis(40)).await;
            })
        };
        // Progress frames keep coming while the bytes are stuck.
        let mut progress = Vec::new();
        while progress.len() < 3 {
            let f = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("no progress frame")
                .unwrap();
            let f = decode(f);
            assert!(f.more && f.id == 9, "{f:?}");
            match f.result {
                ResponseResult::Ok(AgentResponse::Write(WriteResponse::Progress {
                    bytes_done,
                    bytes_total,
                })) => progress.push((bytes_done, bytes_total)),
                other => panic!("{other:?}"),
            }
        }
        assert!(progress.contains(&(7, Some(100))), "{progress:?}");
        // The hub cancels: the task is aborted. No final frame is sent, and
        // the upload can go on from what arrived.
        task.abort();
        let _ = task.await;
        while let Ok(m) = rx.try_recv() {
            assert!(decode(m).more);
        }
        let status = call(
            &ctx,
            WriteRequest::UploadStatus {
                upload_id: up,
                path: target,
            },
        )
        .await;
        match final_response(&status).unwrap() {
            WriteResponse::UploadState { offset } => assert!(offset <= 7),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn an_upload_end_to_end_through_the_dispatcher() {
        let rig = rig(|_| Vec::new()).await;
        rig.hub.offer("c1", Offer::Bytes(b"hello ".to_vec()));
        rig.hub.offer("c2", Offer::Bytes(b"world".to_vec()));
        let up = "upload-aaaaaaaaaaaaaaaa".to_string();
        let path = wire(&rig.root.join("deep/er/hello.txt"));
        let reqs = vec![
            WriteRequest::UploadOpen {
                upload_id: up.clone(),
                path: path.clone(),
                size: 11,
                conflict: ConflictMode::Ask,
            },
            WriteRequest::UploadChunk {
                upload_id: up.clone(),
                path: path.clone(),
                transfer_id: "c1".into(),
                offset: 0,
                length: 6,
            },
            WriteRequest::UploadChunk {
                upload_id: up.clone(),
                path: path.clone(),
                transfer_id: "c2".into(),
                offset: 6,
                length: 5,
            },
            WriteRequest::UploadFinish {
                upload_id: up,
                path,
                size: 11,
                mtime_ms: Some(1_600_000_000_000),
                conflict: ConflictMode::Ask,
            },
        ];
        let mut last = None;
        for req in reqs {
            last = Some(final_response(&call(&rig, req).await).unwrap());
        }
        match last.unwrap() {
            WriteResponse::Done { entry } => {
                assert_eq!((entry.size, entry.mtime_ms), (11, Some(1_600_000_000_000)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            std::fs::read(rig.root.join("deep/er/hello.txt")).unwrap(),
            b"hello world"
        );
    }
}
