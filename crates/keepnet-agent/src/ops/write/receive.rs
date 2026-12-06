//! Receiving a copy from another node (M5): the `receive_*` write requests.
//! Builds the item in a hidden stage next to its target and renames it into
//! place once every file is verified. See `keepnet_proto::agent::write`.
//!
//! The stage is `<folder of the target>/.keepnet-partial-<receive id>`: a
//! file for a file item, a folder for a folder item. The agent builds every
//! path inside it from `rel` itself, after checking each segment, so the hub
//! can't reach outside the stage. Files grow by [`chunk`]: the part already
//! on disk is rehashed, the new bytes are hashed as they are written, and
//! the digest covers the whole file however often the copy was interrupted.

use super::conflict::{self, Target};
use super::fsutil::{entry_for, remove_tree, rename_noreplace, set_mtime, sync_dir};
use super::guard::{self, Checked};
use super::partials::{Owner, Shape};
use super::receipt::{Identity, Receipt};
use super::upload::{
    Puller, create_parents, invalid, open_partial, partial_error, pull_into, pull_url,
};
use super::{Work, WriteCtx, blocking};
use crate::ops::hash::hash_prefix;
use crate::ops::io_error;
use keepnet_proto::agent::write::{WriteRequest, WriteResponse, valid_upload_id};
use keepnet_proto::api::ConflictMode;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, names, path};
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The longest `rel` accepted.
const MAX_REL_BYTES: usize = 4096;

/// Runs one `receive_*` request. The second value lists wire paths the
/// index should look at again (the finished item, created parents).
pub async fn run(
    ctx: &Arc<WriteCtx>,
    pull: &Puller<'_>,
    req: WriteRequest,
    work: &Work,
) -> (Result<WriteResponse, ErrorBody>, Vec<String>) {
    match req {
        WriteRequest::ReceiveOpen {
            receive_id,
            path,
            kind,
            size,
            conflict,
        } => match open(ctx, &receive_id, &path, kind, size, conflict, work).await {
            Ok((response, created)) => (Ok(response), created.into_iter().collect()),
            Err(e) => (Err(e), Vec::new()),
        },
        WriteRequest::ReceiveMkdir {
            receive_id,
            path,
            rel,
        } => (mkdir(ctx, &receive_id, &path, &rel, work).await, Vec::new()),
        WriteRequest::ReceiveChunk {
            receive_id,
            path,
            rel,
            transfer_id,
            offset,
            length,
        } => {
            let r = chunk(
                ctx,
                pull,
                &receive_id,
                &path,
                &rel,
                &transfer_id,
                offset,
                length,
                work,
            )
            .await;
            (r, Vec::new())
        }
        WriteRequest::ReceiveStatus {
            receive_id,
            path,
            rel,
        } => (status(ctx, &receive_id, &path, &rel).await, Vec::new()),
        WriteRequest::ReceiveMeta {
            receive_id,
            path,
            rel,
            mtime_ms,
            mode,
        } => {
            let r = meta(ctx, &receive_id, &path, &rel, mtime_ms, mode).await;
            (r, Vec::new())
        }
        WriteRequest::ReceiveDiscard {
            receive_id,
            path,
            rel,
        } => (discard(ctx, &receive_id, &path, &rel).await, Vec::new()),
        WriteRequest::ReceiveFinish {
            receive_id,
            path,
            size,
            mtime_ms,
            mode,
            conflict,
        } => {
            let r = finish(
                ctx,
                &receive_id,
                &path,
                size,
                mtime_ms,
                mode,
                conflict,
                work,
            )
            .await;
            let changed = match &r {
                Ok(WriteResponse::Done { entry }) => vec![entry.path.clone()],
                _ => Vec::new(),
            };
            (r, changed)
        }
        WriteRequest::ReceiveAbort { receive_id, path } => {
            (abort(ctx, &receive_id, &path, work).await, Vec::new())
        }
        // Not a receive request: `write::run` never sends these here.
        _ => (
            Err(ErrorBody::new(ErrorCode::Internal, "not a receive request")),
            Vec::new(),
        ),
    }
}

fn check_id(id: &str) -> Result<(), ErrorBody> {
    if valid_upload_id(id) {
        Ok(())
    } else {
        Err(invalid("invalid receive id"))
    }
}

/// Where one item is being built.
struct Stage {
    /// The final target, checked.
    target: Checked,
    /// The stage itself (checked as an internal path).
    native: PathBuf,
}

impl Stage {
    /// Checks `wire` (the final target) and the stage name next to it
    /// against the write guard: read-only paths, odd names, the root.
    fn of(ctx: &WriteCtx, receive_id: &str, wire: &str) -> Result<Stage, ErrorBody> {
        check_id(receive_id)?;
        let target = ctx.guard.check(wire)?;
        let parent = path::parent(&target.wire)
            .ok_or_else(|| invalid("the root can't be changed"))?
            .to_string();
        let name = format!("{}-{receive_id}", names::PARTIAL_PREFIX);
        let stage = ctx.guard.check_internal(&path::join(&parent, &name))?;
        Ok(Stage {
            target,
            native: stage.native,
        })
    }

    /// The native path of `rel` inside the stage. Every segment must be a
    /// valid name for this OS (which also refuses `.`, `..` and Keepnet's
    /// internal names), and nothing on the way may be a link.
    fn native_of(&self, rel: &str) -> Result<PathBuf, ErrorBody> {
        if is_link(&self.native) {
            return Err(invalid("the receive stage is a link"));
        }
        let mut native = self.native.clone();
        if rel.is_empty() {
            return Ok(native);
        }
        if rel.len() > MAX_REL_BYTES {
            return Err(invalid("the path inside the item is too long"));
        }
        for segment in rel.split('/') {
            names::validate_name(segment, cfg!(windows))
                .map_err(|e| invalid(format!("\"{rel}\" isn't a usable path: {e}")))?;
            native.push(segment);
            if is_link(&native) {
                return Err(invalid(format!("\"{rel}\" goes through a link")));
            }
        }
        Ok(native)
    }

    /// How a file inside the stage is named in messages.
    fn shown(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.target.wire.clone()
        } else {
            format!("{}/{rel}", self.target.wire)
        }
    }

    /// Ok when the stage is a folder.
    fn require_dir(&self) -> Result<(), ErrorBody> {
        match std::fs::symlink_metadata(&self.native) {
            Ok(m) if m.is_dir() => Ok(()),
            Ok(_) => Err(invalid(format!("{} isn't a folder item", self.target.wire))),
            Err(e) => Err(io_error(&e, &self.target.wire)),
        }
    }
}

fn is_link(native: &Path) -> bool {
    std::fs::symlink_metadata(native).is_ok_and(|m| m.file_type().is_symlink())
}

/// Opens a file of the stage (`stage_root` is the stage itself) for reading
/// and writing. `ReceiveMeta` and `ReceiveFinish` may already have copied the
/// source's permissions onto it (a read-only file, a folder without write
/// access), so a refusal is met by giving the owner write access back, once:
/// the next `ReceiveMeta` or `ReceiveFinish` sets the real mode again. Only
/// entries of the stage are ever loosened (see [`make_owner_writable`]).
fn open_stage_file(stage_root: &Path, native: &Path, create: bool) -> io::Result<std::fs::File> {
    match open_partial(native, create) {
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied
                && make_owner_writable(stage_root, native) =>
        {
            open_partial(native, create)
        }
        other => other,
    }
}

/// Gives the owner write access to `native` (or, if it doesn't exist yet,
/// to the folder it would be created in), but only when that entry is the
/// stage itself or inside it. A file item's stage sits in the user's own
/// folder: that folder, and anything else outside the stage, keeps whatever
/// permissions the user gave it, and the open stays refused. Whether
/// anything changed.
#[cfg(unix)]
fn make_owner_writable(stage_root: &Path, native: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let target = if std::fs::symlink_metadata(native).is_ok() {
        native
    } else if let Some(parent) = native.parent() {
        parent
    } else {
        return false;
    };
    if !target.starts_with(stage_root) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(target) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    let owner = if meta.is_dir() { 0o700 } else { 0o200 };
    let mode = meta.permissions().mode();
    mode & owner != owner
        && std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode | owner)).is_ok()
}

#[cfg(not(unix))]
fn make_owner_writable(_stage_root: &Path, _native: &Path) -> bool {
    false
}

/// Opens an existing file of the stage without needing write access (a
/// read-only file can be hashed and fsynced all the same). Links and
/// non-files are refused like in [`open_partial`].
fn open_stage_readonly(native: &Path) -> io::Result<std::fs::File> {
    if is_link(native) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the partial file is a symlink",
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Windows can only flush a file that is open for writing.
    #[cfg(windows)]
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(native)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the partial file isn't a regular file",
        ));
    }
    Ok(file)
}

/// `ReceiveOpen`. Also returns the topmost folder it had to create.
async fn open(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    kind: EntryKind,
    size: u64,
    mode: ConflictMode,
    work: &Work,
) -> Result<(WriteResponse, Option<String>), ErrorBody> {
    check_id(receive_id)?;
    work.check()?;
    if !matches!(kind, EntryKind::File | EntryKind::Dir) {
        return Err(invalid("only files and folders can be received"));
    }
    let _lock = ctx.uploads.acquire(receive_id).await;
    // Whatever queued behind another request on this stage may be a request
    // the hub gave up on meanwhile.
    work.check()?;
    let (ctx, id, wire) = (ctx.clone(), receive_id.to_string(), wire.to_string());
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        let target = &stage.target;
        let exists = std::fs::symlink_metadata(&target.native).is_ok();
        if !exists || mode == ConflictMode::KeepBoth {
            guard::validate_new_name(&target.wire)?;
        }
        match std::fs::symlink_metadata(&target.native) {
            Ok(_) => match mode {
                ConflictMode::Ask => {
                    let existing = entry_for(&target.native, &target.wire)?;
                    return Ok((WriteResponse::Conflict { existing }, None));
                }
                ConflictMode::Skip => {
                    let existing = entry_for(&target.native, &target.wire)?;
                    return Ok((WriteResponse::Skipped { existing }, None));
                }
                ConflictMode::Replace | ConflictMode::KeepBoth => {}
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(&e, &target.wire)),
        }
        // A stage starts again under this id: an older finish it left a
        // receipt for is not what a later finish means.
        ctx.receipts.forget(&id);
        let created = create_parents(target)?;
        // Journaled before it exists, so a crash can't leave a stage the
        // sweep doesn't know about. Opening again (a resume) only refreshes it.
        let shape = if kind == EntryKind::Dir {
            Shape::Dir
        } else {
            Shape::File
        };
        ctx.partials
            .record(&stage.native, &Owner::Receive(id.clone()), shape);
        let built = (|| -> Result<u64, ErrorBody> {
            match kind {
                EntryKind::Dir => {
                    ensure_stage_dir(&stage)?;
                    Ok(0)
                }
                _ => {
                    let file = open_stage_file(&stage.native, &stage.native, true)
                        .map_err(|e| partial_error(&e, &target.wire))?;
                    let len = file
                        .metadata()
                        .map_err(|e| io_error(&e, &target.wire))?
                        .len();
                    if len > size {
                        // Not the file this stage was started for: begin again.
                        file.set_len(0).map_err(|e| io_error(&e, &target.wire))?;
                        Ok(0)
                    } else {
                        Ok(len)
                    }
                }
            }
        })();
        if built.is_err()
            && std::fs::symlink_metadata(&stage.native)
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            ctx.partials.forget(&stage.native);
        }
        let offset = built?;
        Ok((WriteResponse::ReceiveState { offset }, created))
    })
    .await
}

/// Creates the stage folder, or accepts the one that exists.
fn ensure_stage_dir(stage: &Stage) -> Result<(), ErrorBody> {
    match std::fs::symlink_metadata(&stage.native) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(invalid(format!(
            "{} has a receive stage that isn't a folder",
            stage.target.wire
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir(&stage.native).map_err(|e| io_error(&e, &stage.target.wire))
        }
        Err(e) => Err(io_error(&e, &stage.target.wire)),
    }
}

/// `ReceiveMkdir`.
async fn mkdir(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    rel: &str,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    work.check()?;
    let _lock = ctx.uploads.acquire(receive_id).await;
    work.check()?;
    let (ctx, id, wire, rel) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        rel.to_string(),
    );
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        let native = stage.native_of(&rel)?;
        if rel.is_empty() {
            ensure_stage_dir(&stage)?;
            return Ok(WriteResponse::Ack);
        }
        stage.require_dir()?;
        match std::fs::create_dir(&native) {
            Ok(()) => Ok(WriteResponse::Ack),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if std::fs::symlink_metadata(&native).is_ok_and(|m| m.is_dir()) {
                    Ok(WriteResponse::Ack)
                } else {
                    Err(ErrorBody::new(
                        ErrorCode::Conflict,
                        format!(
                            "{} is taken by something that isn't a folder",
                            stage.shown(&rel)
                        ),
                    ))
                }
            }
            Err(e) => Err(io_error(&e, &stage.shown(&rel))),
        }
    })
    .await
}

/// `ReceiveChunk`: rehash what is on disk, then append and hash the pull.
#[allow(clippy::too_many_arguments)]
async fn chunk(
    ctx: &Arc<WriteCtx>,
    pull: &Puller<'_>,
    receive_id: &str,
    wire: &str,
    rel: &str,
    transfer_id: &str,
    offset: u64,
    length: u64,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    work.check()?;
    // The hub starts feeding this pull only once the source has rehashed
    // its part of the file too: don't give up on the first byte early.
    let pull = &pull.for_copy();
    // `length: 0` pulls nothing, so it needs no transfer.
    let url = if length > 0 {
        Some(pull_url(pull.endpoints, transfer_id)?)
    } else {
        None
    };
    let _lock = ctx.uploads.acquire(receive_id).await;
    // A request the hub cancelled while it waited for the lock (say, behind
    // a `ReceiveAbort`) must not run: it would build a stage again.
    work.check()?;
    let (ctx, id, wire, rel, w) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        rel.to_string(),
        work.clone(),
    );
    let (file, mut hasher, shown) = blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        ctx.partials.touch(&stage.native);
        let native = stage.native_of(&rel)?;
        let shown = stage.shown(&rel);
        if !rel.is_empty() {
            stage.require_dir()?;
        }
        // Only a file inside a folder is created here; a file item's stage
        // exists since `ReceiveOpen` (one that is gone stays gone).
        let mut file = if length == 0 {
            match open_stage_readonly(&native) {
                // An empty file of a folder item is made right here.
                Err(e) if e.kind() == io::ErrorKind::NotFound && !rel.is_empty() => {
                    open_stage_file(&stage.native, &native, true)
                }
                other => other,
            }
        } else {
            open_stage_file(&stage.native, &native, !rel.is_empty())
        }
        .map_err(|e| partial_error(&e, &shown))?;
        let len = file.metadata().map_err(|e| io_error(&e, &shown))?.len();
        if len != offset {
            return Err(ErrorBody::new(
                ErrorCode::RangeNotSatisfiable,
                format!("expected offset {len}, got {offset}"),
            ));
        }
        w.set_total(offset.saturating_add(length));
        let mut hasher = blake3::Hasher::new();
        hash_prefix(&mut file, offset, &mut hasher, &w, &shown, ErrorCode::Io)?;
        if length == 0 {
            // Nothing is appended, but the digest tells the hub the bytes
            // are there: make sure they are on disk.
            file.sync_all().map_err(|e| io_error(&e, &shown))?;
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| io_error(&e, &shown))?;
        Ok((file, hasher, shown))
    })
    .await?;
    let Some(url) = url else {
        return Ok(hashed(offset, &hasher));
    };
    let mut file = tokio::fs::File::from_std(file);
    let (received, failure) = pull_into(
        pull,
        &url,
        &mut file,
        length,
        work,
        &shown,
        Some(&mut hasher),
    )
    .await;
    if let Some(e) = failure {
        return Err(e);
    }
    if received < length {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("the bytes ended early: received {received} of {length}"),
        ));
    }
    Ok(hashed(offset + received, &hasher))
}

fn hashed(offset: u64, hasher: &blake3::Hasher) -> WriteResponse {
    WriteResponse::ReceiveHashed {
        offset,
        blake3: hasher.finalize().to_hex().to_string(),
    }
}

/// `ReceiveStatus`.
async fn status(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    rel: &str,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    let _lock = ctx.uploads.acquire(receive_id).await;
    let (ctx, id, wire, rel) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        rel.to_string(),
    );
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        let native = stage.native_of(&rel)?;
        let shown = stage.shown(&rel);
        let meta = std::fs::symlink_metadata(&native).map_err(|e| io_error(&e, &shown))?;
        if meta.is_dir() {
            return Err(ErrorBody::new(
                ErrorCode::IsADirectory,
                format!("is a folder: {shown}"),
            ));
        }
        if !meta.is_file() {
            return Err(invalid(format!("{shown} isn't a file")));
        }
        Ok(WriteResponse::ReceiveState { offset: meta.len() })
    })
    .await
}

/// `ReceiveMeta`.
async fn meta(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    rel: &str,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    let _lock = ctx.uploads.acquire(receive_id).await;
    let (ctx, id, wire, rel) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        rel.to_string(),
    );
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        let native = stage.native_of(&rel)?;
        let shown = stage.shown(&rel);
        std::fs::symlink_metadata(&native).map_err(|e| io_error(&e, &shown))?;
        apply_meta(&native, mtime_ms, mode, &shown)?;
        Ok(WriteResponse::Ack)
    })
    .await
}

/// Sets the modification time, then (on Unix) the permission bits, with
/// setuid and setgid left out.
fn apply_meta(
    native: &Path,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
    shown: &str,
) -> Result<(), ErrorBody> {
    if let Some(ms) = mtime_ms {
        set_mtime(native, ms).map_err(|e| io_error(&e, shown))?;
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(native, std::fs::Permissions::from_mode(mode & 0o1777))
            .map_err(|e| io_error(&e, shown))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// `ReceiveDiscard`.
async fn discard(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    rel: &str,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    let _lock = ctx.uploads.acquire(receive_id).await;
    let (ctx, id, wire, rel) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        rel.to_string(),
    );
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        let native = stage.native_of(&rel)?;
        let shown = stage.shown(&rel);
        if rel.is_empty() {
            // A file item's stage goes back to nothing; a folder has no
            // single file to discard.
            return match open_stage_file(&stage.native, &native, false) {
                Ok(file) => file
                    .set_len(0)
                    .map(|()| WriteResponse::Ack)
                    .map_err(|e| io_error(&e, &shown)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(WriteResponse::Ack),
                Err(e) => Err(partial_error(&e, &shown)),
            };
        }
        match std::fs::symlink_metadata(&native) {
            Ok(m) if m.is_dir() => Err(ErrorBody::new(
                ErrorCode::IsADirectory,
                format!("is a folder: {shown}"),
            )),
            Ok(_) => match std::fs::remove_file(&native) {
                Ok(()) => Ok(WriteResponse::Ack),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(WriteResponse::Ack),
                Err(e) => Err(io_error(&e, &shown)),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(WriteResponse::Ack),
            Err(e) => Err(io_error(&e, &shown)),
        }
    })
    .await
}

/// `ReceiveFinish`.
#[allow(clippy::too_many_arguments)]
async fn finish(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    size: u64,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
    conflict_mode: ConflictMode,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    work.check()?;
    let _lock = ctx.uploads.acquire(receive_id).await;
    work.check()?;
    let (ctx, id, wire, work) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        work.clone(),
    );
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        let target = &stage.target;
        if conflict_mode == ConflictMode::KeepBoth
            || std::fs::symlink_metadata(&target.native).is_err()
        {
            guard::validate_new_name(&target.wire)?;
        }
        if is_link(&stage.native) {
            return Err(invalid("the receive stage is a link"));
        }
        let held = match std::fs::symlink_metadata(&stage.native) {
            Ok(held) => held,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A finish the agent already carried out (the reply was
                // lost, or the hub crashed before it wrote the result down)
                // finds the stage gone: answer with the copy it made, if
                // its receipt says so and that copy is still there.
                return match finished_copy(&ctx, &id, target)? {
                    Some(entry) => Ok(WriteResponse::Done { entry }),
                    None => Err(ErrorBody::new(
                        ErrorCode::NotFound,
                        format!(
                            "the receive stage for {} is gone and this agent has no record of a finished copy",
                            target.wire
                        ),
                    )),
                };
            }
            Err(e) => return Err(io_error(&e, &target.wire)),
        };
        let is_dir = held.is_dir();
        if is_dir {
            // The files were synced as they arrived; make the folders'
            // entries durable too, then stamp the folder last (nothing
            // below changes it any more).
            sync_stage_dirs(&stage.native, &work)?;
            apply_meta(&stage.native, mtime_ms, mode, &target.wire)?;
        } else if held.is_file() {
            if held.len() != size {
                return Err(invalid(format!(
                    "the copy holds {} of {size} bytes",
                    held.len()
                )));
            }
            // Sync first: the permissions that follow may take away the
            // write access a reopened file would need (and the sync needs
            // none). Setting the mtime doesn't change the data.
            open_stage_readonly(&stage.native)
                .and_then(|f| f.sync_all())
                .map_err(|e| partial_error(&e, &target.wire))?;
            apply_meta(&stage.native, mtime_ms, mode, &target.wire)?;
        } else {
            return Err(invalid(format!("{} isn't a file or a folder", target.wire)));
        }
        // A name can be taken between choosing it and renaming into it: ask
        // again (a few times) before giving up.
        for _ in 0..16 {
            match conflict::resolve(&ctx, target, conflict_mode, is_dir, &work)? {
                Target::Conflict(existing) => return Ok(WriteResponse::Conflict { existing }),
                Target::Skip(existing) => {
                    remove_stage(&stage.native, &work)?;
                    ctx.partials.forget(&stage.native);
                    return Ok(WriteResponse::Skipped { existing });
                }
                Target::Free { wire, native } => match rename_noreplace(&stage.native, &native) {
                    Ok(()) => {
                        ctx.partials.forget(&stage.native);
                        if let Some(parent) = native.parent() {
                            let _ = sync_dir(parent);
                        }
                        // The receipt a replayed finish is answered from.
                        if let Some(identity) = std::fs::symlink_metadata(&native)
                            .ok()
                            .and_then(|m| Identity::of(&m))
                        {
                            ctx.receipts.record(
                                &id,
                                Receipt::new(
                                    target.wire.clone(),
                                    wire.clone(),
                                    native.clone(),
                                    identity,
                                ),
                            );
                        }
                        let entry = entry_for(&native, &wire)?;
                        return Ok(WriteResponse::Done { entry });
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(io_error(&e, &wire)),
                },
            }
            work.check()?;
        }
        Err(ErrorBody::new(
            ErrorCode::Conflict,
            format!("{} keeps being taken", target.wire),
        ))
    })
    .await
}

/// The item a `ReceiveFinish` already put in place, found again after its
/// stage is gone. Only the receipt that finish left counts: it must be for
/// this receive and this target, and the entry at the path it names must
/// still be the very file or folder that was renamed into place (not
/// replaced by another, not a link). Nothing else is guessed from names,
/// sizes or times, in any conflict mode.
fn finished_copy(
    ctx: &WriteCtx,
    receive_id: &str,
    target: &Checked,
) -> Result<Option<keepnet_proto::FileEntry>, ErrorBody> {
    let Some(receipt) = ctx.receipts.get(receive_id) else {
        return Ok(None);
    };
    if receipt.requested != target.wire || !receipt.still_holds() {
        return Ok(None);
    }
    entry_for(&receipt.native, &receipt.wire).map(Some)
}

/// fsyncs every folder of the stage (not the files: they were synced when
/// their bytes arrived), deepest last. Links are never followed.
fn sync_stage_dirs(root: &Path, work: &Work) -> Result<(), ErrorBody> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        work.check()?;
        let shown = dir.display().to_string();
        for item in std::fs::read_dir(&dir).map_err(|e| io_error(&e, &shown))? {
            let item = item.map_err(|e| io_error(&e, &shown))?;
            if item.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(item.path());
            }
        }
        let _ = sync_dir(&dir);
    }
    Ok(())
}

/// `ReceiveAbort`: the stage and everything in it goes.
async fn abort(
    ctx: &Arc<WriteCtx>,
    receive_id: &str,
    wire: &str,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    check_id(receive_id)?;
    let _lock = ctx.uploads.acquire(receive_id).await;
    let (ctx, id, wire, work) = (
        ctx.clone(),
        receive_id.to_string(),
        wire.to_string(),
        work.clone(),
    );
    blocking(move || {
        let stage = Stage::of(&ctx, &id, &wire)?;
        remove_stage(&stage.native, &work)?;
        ctx.partials.forget(&stage.native);
        // The hub is done with this receive: no replay will come.
        ctx.receipts.forget(&id);
        Ok(WriteResponse::Ack)
    })
    .await
}

/// Removes the stage (fine if it's gone). A folder that was given
/// permissions without write access (copied from the source) is made
/// writable first, so the removal can't get stuck on it.
pub(super) fn remove_stage(native: &Path, work: &Work) -> Result<(), ErrorBody> {
    let shown = native.display().to_string();
    let result = match remove_tree(native, work) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_writable(native, work);
            remove_tree(native, work)
        }
        other => other,
    };
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) if work.cancelled() => work.check(),
        Err(e) => Err(io_error(&e, &shown)),
    }
}

/// Gives every folder below `root` (and `root`) owner read, write and
/// search permission. Never follows links.
#[cfg(unix)]
fn make_writable(root: &Path, work: &Work) {
    use std::os::unix::fs::PermissionsExt;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if work.cancelled() {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let mode = meta.permissions().mode();
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode | 0o700));
        if let Ok(items) = std::fs::read_dir(&dir) {
            stack.extend(items.flatten().map(|i| i.path()));
        }
    }
}

#[cfg(not(unix))]
fn make_writable(_root: &Path, _work: &Work) {}

#[cfg(all(test, unix))]
mod tests;
