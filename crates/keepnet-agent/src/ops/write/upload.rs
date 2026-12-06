//! Resumable uploads and whole-file writes (owner: A1).
//!
//! An upload is a partial file next to its target,
//! `<folder>/.keepnet-partial-<upload id>`, that grows chunk by chunk. Each
//! chunk is fetched from the hub (`GET` [`routes::AGENT_PULL`]) straight
//! into the file and fsynced, so what the agent reports as the partial's
//! length is on disk. Nothing touches the target's name until
//! [`finish`] renames the complete partial into place without overwriting.
//! A quick edit ([`write_file`]) pulls into a partial of its own and
//! replaces the file with one atomic rename.

use super::conflict::{self, Target};
use super::fsutil::{self, entry_for, rename_noreplace, set_mtime, sync_dir};
use super::guard::{self, Checked};
use super::partials::{LocalPartial, Owner, Shape};
use super::{Work, WriteCtx, blocking};
use crate::endpoint::HubEndpoints;
use crate::ops::{fs as opfs, io_error};
use futures_util::StreamExt;
use keepnet_proto::agent::write::{FileBaseline, WriteResponse, valid_upload_id};
use keepnet_proto::api::ConflictMode;
use keepnet_proto::{ErrorBody, ErrorCode, names, path, routes};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

/// How long the hub may stay silent while sending a chunk. The HTTP client
/// has no overall timeout (a big chunk over a slow link is fine); this only
/// catches a stalled connection.
pub const PULL_IDLE: Duration = Duration::from_secs(60);

/// How long a copy between nodes may wait for the *first* byte of a pull.
/// The hub only starts feeding the destination once the source has rehashed
/// what the destination already holds, and that rehash of a huge file can
/// take far longer than [`PULL_IDLE`]. The wait is still bounded by the
/// connection to the hub (a hub that goes away cancels the request), and by
/// the hub itself, which ends the pull as soon as the source fails.
pub const PULL_FIRST_BYTE: Duration = Duration::from_secs(6 * 60 * 60);

/// Serializes requests that touch the same upload id.
#[derive(Default)]
pub struct UploadLocks {
    map: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

/// Held while one request works on an upload.
pub struct UploadGuard {
    // Dropped first (field order), so waiters can proceed.
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
    lock: Arc<tokio::sync::Mutex<()>>,
    map: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    id: String,
}

impl UploadLocks {
    /// Waits for any other request on `upload_id` to finish.
    pub async fn acquire(&self, upload_id: &str) -> UploadGuard {
        let lock = {
            let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
            map.entry(upload_id.to_string()).or_default().clone()
        };
        let held = lock.clone().lock_owned().await;
        UploadGuard {
            held: Some(held),
            lock,
            map: self.map.clone(),
            id: upload_id.to_string(),
        }
    }

    /// Takes the lock of `upload_id` unless a request holds it or waits for
    /// it (`None`): what the sweep of stale partials uses, so it never waits
    /// behind (or in front of) a live upload.
    pub fn try_acquire(&self, upload_id: &str) -> Option<UploadGuard> {
        let lock = {
            let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
            map.entry(upload_id.to_string()).or_default().clone()
        };
        // A lock that isn't held was just created or is about to be dropped
        // by its last guard; a held one keeps its owner's entry.
        let held = lock.clone().try_lock_owned().ok()?;
        Some(UploadGuard {
            held: Some(held),
            lock,
            map: self.map.clone(),
            id: upload_id.to_string(),
        })
    }

    /// How many uploads have a lock entry (tests).
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        self.held = None;
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        // The map and this guard hold the lock: nobody else is waiting.
        if Arc::strong_count(&self.lock) == 2 {
            map.remove(&self.id);
        }
    }
}

/// How the agent fetches bytes from the hub.
#[derive(Clone, Copy)]
pub struct Puller<'a> {
    pub http: &'a reqwest::Client,
    pub endpoints: &'a HubEndpoints,
    pub credential: &'a str,
    /// See [`PULL_IDLE`]: the longest silence between two pieces of a pull.
    pub idle: Duration,
    /// How long the first piece may take (`None`: the same as `idle`). See
    /// [`PULL_FIRST_BYTE`].
    pub first_byte: Option<Duration>,
}

impl<'a> Puller<'a> {
    pub fn new(
        http: &'a reqwest::Client,
        endpoints: &'a HubEndpoints,
        credential: &'a str,
    ) -> Self {
        Self {
            http,
            endpoints,
            credential,
            idle: PULL_IDLE,
            first_byte: None,
        }
    }

    /// The same puller, with the long first-byte wait copies between nodes
    /// need (unless one was set already).
    pub fn for_copy(&self) -> Puller<'a> {
        Puller {
            first_byte: Some(self.first_byte.unwrap_or(PULL_FIRST_BYTE)),
            ..*self
        }
    }
}

/// The URL that serves the bytes registered under `transfer_id`.
pub fn pull_url(endpoints: &HubEndpoints, transfer_id: &str) -> Result<reqwest::Url, ErrorBody> {
    if transfer_id.is_empty() {
        return Err(invalid("missing transfer id"));
    }
    let id = percent_encoding::utf8_percent_encode(transfer_id, percent_encoding::NON_ALPHANUMERIC)
        .to_string();
    let route = routes::fill(routes::AGENT_PULL, &[("transfer_id", &id)]);
    reqwest::Url::parse(&format!("{}{route}", endpoints.base_string()))
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, format!("bad pull URL: {e}")))
}

pub(super) fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

fn check_upload_id(id: &str) -> Result<(), ErrorBody> {
    if valid_upload_id(id) {
        Ok(())
    } else {
        Err(invalid("invalid upload id"))
    }
}

/// `<folder of target>/.keepnet-partial-<upload id>`.
pub(super) fn partial_path(target: &Checked, upload_id: &str) -> PathBuf {
    target
        .native
        .with_file_name(format!("{}-{upload_id}", names::PARTIAL_PREFIX))
}

/// Opens the partial for reading and writing. A symlink at that name is
/// refused (someone with write access to the folder could point it
/// elsewhere).
pub(super) fn open_partial(path: &Path, create: bool) -> io::Result<File> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the partial file is a symlink",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        // Windows refuses to open a folder as a file with "access denied".
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && path.is_dir() => {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        other => other?,
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the partial file isn't a regular file",
        ));
    }
    Ok(file)
}

pub(super) fn partial_error(err: &io::Error, wire: &str) -> ErrorBody {
    if err.kind() == io::ErrorKind::InvalidInput {
        invalid(format!("{wire}: {err}"))
    } else {
        io_error(err, wire)
    }
}

/// `UploadOpen`. Also returns the topmost folder it had to create, if any
/// (the indexer needs to know).
pub async fn open(
    ctx: &Arc<WriteCtx>,
    upload_id: &str,
    wire: &str,
    size: u64,
    mode: ConflictMode,
    work: &Work,
) -> Result<(WriteResponse, Option<String>), ErrorBody> {
    check_upload_id(upload_id)?;
    work.check()?;
    let _lock = ctx.uploads.acquire(upload_id).await;
    let (ctx, upload_id, wire) = (ctx.clone(), upload_id.to_string(), wire.to_string());
    blocking(move || {
        let target = ctx.guard.check(&wire)?;
        // A name that already exists isn't ours to judge, except that
        // `keep_both` builds new names from it.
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
            // A name Windows can't hold doesn't exist; create_parents rejects it.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidFilename
                ) => {}
            Err(e) => return Err(io_error(&e, &target.wire)),
        }
        let created = create_parents(&target)?;
        let partial = partial_path(&target, &upload_id);
        // Journaled before it exists, so a crash can't leave one the sweep
        // doesn't know about. Opening again (a resume) only refreshes it.
        ctx.partials
            .record(&partial, &Owner::Upload(upload_id.clone()), Shape::File);
        let file = match open_partial(&partial, true) {
            Ok(f) => f,
            Err(e) => {
                if std::fs::symlink_metadata(&partial)
                    .is_err_and(|m| m.kind() == io::ErrorKind::NotFound)
                {
                    ctx.partials.forget(&partial);
                }
                return Err(partial_error(&e, &target.wire));
            }
        };
        let mut len = file
            .metadata()
            .map_err(|e| io_error(&e, &target.wire))?
            .len();
        if len > size {
            // Not the file this upload was started for: begin again.
            file.set_len(0).map_err(|e| io_error(&e, &target.wire))?;
            len = 0;
        }
        Ok((WriteResponse::UploadState { offset: len }, created))
    })
    .await
}

/// Creates the folders above `target` that don't exist yet (after checking
/// their names). Returns the topmost one, as a wire path.
pub(super) fn create_parents(target: &Checked) -> Result<Option<String>, ErrorBody> {
    let missing = guard::missing_parents(target);
    for wire in &missing {
        guard::validate_new_name(wire)?;
    }
    if let Some(parent) = target.native.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_error(&e, &target.wire))?;
    }
    Ok(missing.last().cloned())
}

/// `UploadStatus`.
pub async fn status(
    ctx: &Arc<WriteCtx>,
    upload_id: &str,
    wire: &str,
) -> Result<WriteResponse, ErrorBody> {
    check_upload_id(upload_id)?;
    let (ctx, upload_id, wire) = (ctx.clone(), upload_id.to_string(), wire.to_string());
    blocking(move || {
        let target = ctx.guard.check(&wire)?;
        let partial = partial_path(&target, &upload_id);
        let meta = std::fs::symlink_metadata(&partial).map_err(|e| io_error(&e, &target.wire))?;
        if !meta.is_file() {
            return Err(invalid(format!("{}: no usable partial file", target.wire)));
        }
        Ok(WriteResponse::UploadState { offset: meta.len() })
    })
    .await
}

/// `UploadChunk`: fetches `length` bytes and appends them at `offset`.
#[allow(clippy::too_many_arguments)]
pub async fn chunk(
    ctx: &Arc<WriteCtx>,
    pull: &Puller<'_>,
    upload_id: &str,
    wire: &str,
    transfer_id: &str,
    offset: u64,
    length: u64,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    check_upload_id(upload_id)?;
    work.check()?;
    let url = pull_url(pull.endpoints, transfer_id)?;
    let _lock = ctx.uploads.acquire(upload_id).await;
    let (ctx, id, w) = (ctx.clone(), upload_id.to_string(), wire.to_string());
    let (file, shown) = blocking(move || {
        let target = ctx.guard.check(&w)?;
        let partial = partial_path(&target, &id);
        let mut file =
            open_partial(&partial, false).map_err(|e| partial_error(&e, &target.wire))?;
        ctx.partials.touch(&partial);
        let len = file
            .metadata()
            .map_err(|e| io_error(&e, &target.wire))?
            .len();
        if len != offset {
            return Err(ErrorBody::new(
                ErrorCode::RangeNotSatisfiable,
                format!("expected offset {len}, got {offset}"),
            ));
        }
        io::Seek::seek(&mut file, io::SeekFrom::Start(offset))
            .map_err(|e| io_error(&e, &target.wire))?;
        Ok((file, target.wire))
    })
    .await?;
    if length == 0 {
        return Ok(WriteResponse::UploadState { offset });
    }
    work.set_total(length);
    let mut file = tokio::fs::File::from_std(file);
    let (received, failure) = pull_into(pull, &url, &mut file, length, work, &shown, None).await;
    if let Some(e) = failure {
        return Err(e);
    }
    if received < length {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("the bytes ended early: received {received} of {length}"),
        ));
    }
    Ok(WriteResponse::UploadState {
        offset: offset + received,
    })
}

/// Streams the bytes behind `url` into `file` (at its current position),
/// at most `length` of them, then flushes and fsyncs. What arrived stays in
/// the file whatever happens; the result says how much arrived and what, if
/// anything, went wrong.
pub(super) async fn pull_into(
    pull: &Puller<'_>,
    url: &reqwest::Url,
    file: &mut tokio::fs::File,
    length: u64,
    work: &Work,
    wire: &str,
    hasher: Option<&mut blake3::Hasher>,
) -> (u64, Option<ErrorBody>) {
    let mut received = 0u64;
    let mut failure = stream_into(pull, url, file, length, work, wire, hasher, &mut received)
        .await
        .err();
    let synced = async {
        file.flush().await?;
        file.sync_all().await
    }
    .await;
    if let Err(e) = synced
        && failure.is_none()
    {
        failure = Some(io_error(&e, wire));
    }
    (received, failure)
}

#[allow(clippy::too_many_arguments)]
async fn stream_into(
    pull: &Puller<'_>,
    url: &reqwest::Url,
    file: &mut tokio::fs::File,
    length: u64,
    work: &Work,
    wire: &str,
    mut hasher: Option<&mut blake3::Hasher>,
    received: &mut u64,
) -> Result<(), ErrorBody> {
    let io = |e: reqwest::Error| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("couldn't fetch the bytes from the hub: {e}"),
        )
    };
    let response = pull
        .http
        .get(url.clone())
        .bearer_auth(pull.credential)
        .send()
        .await
        .map_err(io)?;
    let status = response.status();
    if status.is_redirection() {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            crate::tls::redirect_error(status, &response).to_string(),
        ));
    }
    if !status.is_success() {
        let what = match status.as_u16() {
            410 => "the hub no longer has these bytes (HTTP 410)".to_string(),
            403 => "the hub refused the transfer (HTTP 403)".to_string(),
            other => format!("the hub answered the transfer with HTTP {other}"),
        };
        return Err(ErrorBody::new(ErrorCode::Io, what));
    }
    let mut body = response.bytes_stream();
    let mut first = true;
    while *received < length {
        let wait = if std::mem::take(&mut first) {
            pull.first_byte.unwrap_or(pull.idle)
        } else {
            pull.idle
        };
        let next = tokio::time::timeout(wait, body.next()).await.map_err(|_| {
            ErrorBody::new(
                ErrorCode::Timeout,
                "the hub stopped sending bytes for too long",
            )
        })?;
        let Some(bytes) = next else { break };
        let bytes = bytes.map_err(io)?;
        let take = usize::try_from(length - *received).map_or(bytes.len(), |n| n.min(bytes.len()));
        file.write_all(&bytes[..take])
            .await
            .map_err(|e| io_error(&e, wire))?;
        if let Some(h) = hasher.as_deref_mut() {
            h.update(&bytes[..take]);
        }
        *received += take as u64;
        work.add_bytes(take as u64);
    }
    Ok(())
}

/// `UploadFinish`.
pub async fn finish(
    ctx: &Arc<WriteCtx>,
    upload_id: &str,
    wire: &str,
    size: u64,
    mtime_ms: Option<i64>,
    mode: ConflictMode,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    check_upload_id(upload_id)?;
    work.check()?;
    let _lock = ctx.uploads.acquire(upload_id).await;
    let (ctx, upload_id, wire, work) = (
        ctx.clone(),
        upload_id.to_string(),
        wire.to_string(),
        work.clone(),
    );
    blocking(move || {
        let target = ctx.guard.check(&wire)?;
        if mode == ConflictMode::KeepBoth || std::fs::symlink_metadata(&target.native).is_err() {
            guard::validate_new_name(&target.wire)?;
        }
        let partial = partial_path(&target, &upload_id);
        let meta = std::fs::symlink_metadata(&partial).map_err(|e| io_error(&e, &target.wire))?;
        if !meta.is_file() {
            return Err(invalid(format!("{}: no usable partial file", target.wire)));
        }
        if meta.len() != size {
            return Err(invalid(format!(
                "the upload holds {} of {size} bytes",
                meta.len()
            )));
        }
        if let Some(ms) = mtime_ms {
            set_mtime(&partial, ms).map_err(|e| io_error(&e, &target.wire))?;
        }
        open_partial(&partial, false)
            .and_then(|f| f.sync_all())
            .map_err(|e| partial_error(&e, &target.wire))?;
        // A name can be taken between choosing it and renaming into it: ask
        // again (a few times) before giving up.
        for _ in 0..16 {
            match conflict::resolve(&ctx, &target, mode, false, &work)? {
                Target::Conflict(existing) => return Ok(WriteResponse::Conflict { existing }),
                Target::Skip(existing) => {
                    remove_quietly(&partial);
                    ctx.partials.forget(&partial);
                    return Ok(WriteResponse::Skipped { existing });
                }
                Target::Free { wire, native } => match rename_noreplace(&partial, &native) {
                    Ok(()) => {
                        ctx.partials.forget(&partial);
                        if let Some(parent) = native.parent() {
                            let _ = sync_dir(parent);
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

pub(super) fn remove_quietly(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// `UploadAbort`: the partial goes (fine if it's already gone).
pub async fn abort(
    ctx: &Arc<WriteCtx>,
    upload_id: &str,
    wire: &str,
) -> Result<WriteResponse, ErrorBody> {
    check_upload_id(upload_id)?;
    let _lock = ctx.uploads.acquire(upload_id).await;
    let (ctx, upload_id, wire) = (ctx.clone(), upload_id.to_string(), wire.to_string());
    blocking(move || {
        let target = ctx.guard.check(&wire)?;
        let partial = partial_path(&target, &upload_id);
        match std::fs::remove_file(&partial) {
            Ok(()) => {
                ctx.partials.forget(&partial);
                Ok(WriteResponse::Ack)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                ctx.partials.forget(&partial);
                Ok(WriteResponse::Ack)
            }
            Err(e) => Err(io_error(&e, &target.wire)),
        }
    })
    .await
}

/// Removes its file when dropped, unless disarmed: a cancelled or failed
/// write never leaves its partial behind.
struct PartialFile {
    path: PathBuf,
    armed: bool,
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if self.armed {
            remove_quietly(&self.path);
        }
    }
}

/// Holds the journal entry of a quick edit's partial across the awaits of
/// [`write_file`]. Forgetting the entry appends to the journal file (and may
/// rewrite it), which must not happen on an async worker: [`Self::release`]
/// does it on the blocking pool, and a drop (the request was cancelled)
/// hands it there too.
#[derive(Default)]
struct PartialSlot(Option<LocalPartial>);

impl PartialSlot {
    async fn release(&mut self) {
        if let Some(entry) = self.0.take() {
            let _ = blocking(move || {
                drop(entry);
                Ok(())
            })
            .await;
        }
    }
}

impl Drop for PartialSlot {
    fn drop(&mut self) {
        if let Some(entry) = self.0.take() {
            match tokio::runtime::Handle::try_current() {
                Ok(runtime) => {
                    runtime.spawn_blocking(move || drop(entry));
                }
                Err(_) => drop(entry),
            }
        }
    }
}

/// `WriteFile`: pulls `length` bytes into a partial next to the file, then
/// replaces the file with one atomic rename.
pub async fn write_file(
    ctx: &Arc<WriteCtx>,
    pull: &Puller<'_>,
    wire: &str,
    transfer_id: &str,
    length: u64,
    expect: Option<FileBaseline>,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    let mut slot = PartialSlot::default();
    let result = write_file_inner(
        ctx,
        pull,
        wire,
        transfer_id,
        length,
        expect,
        work,
        &mut slot,
    )
    .await;
    // The partial is renamed or removed by now (the inner function's own
    // guard ran); only then is its journal entry dropped.
    slot.release().await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn write_file_inner(
    ctx: &Arc<WriteCtx>,
    pull: &Puller<'_>,
    wire: &str,
    transfer_id: &str,
    length: u64,
    expect: Option<FileBaseline>,
    work: &Work,
    slot: &mut PartialSlot,
) -> Result<WriteResponse, ErrorBody> {
    work.check()?;
    let url = pull_url(pull.endpoints, transfer_id)?;
    let journal = ctx.partials.clone();
    let (ctx, w) = (ctx.clone(), wire.to_string());
    let (shown, edit) = blocking(move || {
        let shown = ctx.guard.check(&w)?;
        let edit = edit_target(&ctx.guard, &shown)?;
        // Saving a file that doesn't exist yet creates it.
        if std::fs::symlink_metadata(&edit.native).is_err() {
            guard::validate_new_name(&edit.wire)?;
        }
        Ok((shown, edit))
    })
    .await?;
    let parent = edit
        .native
        .parent()
        .ok_or_else(|| invalid("the root can't be written"))?
        .to_path_buf();
    let partial_path = parent.join(fsutil::partial_name());
    let (created, journaled) = {
        let (p, journal) = (partial_path.clone(), journal.clone());
        blocking(move || {
            // Journaled first; forgotten again once the partial is renamed
            // or removed (the guard outlives `partial` below).
            let journaled = journal.local(&p, Shape::File);
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
                .map_err(|e| io_error(&e, "the new file"))?;
            Ok((file, journaled))
        })
        .await?
    };
    slot.0 = Some(journaled);
    let mut partial = PartialFile {
        path: partial_path,
        armed: true,
    };
    work.set_total(length);
    let mut file = tokio::fs::File::from_std(created);
    file.seek(io::SeekFrom::Start(0))
        .await
        .map_err(|e| io_error(&e, &shown.wire))?;
    let (received, failure) =
        pull_into(pull, &url, &mut file, length, work, &shown.wire, None).await;
    drop(file);
    if let Some(e) = failure {
        return Err(e);
    }
    if received < length {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("the bytes ended early: received {received} of {length}"),
        ));
    }
    let partial_native = partial.path.clone();
    let replaced = blocking(move || {
        // Just before the swap: is it still the file the editor opened?
        let current = std::fs::metadata(&edit.native);
        if let Some(base) = expect {
            let same = current.as_ref().is_ok_and(|m| {
                m.is_file()
                    && m.len() == base.size
                    && base.mtime_ms.is_none_or(|ms| opfs::mtime_ms(m) == Some(ms))
            });
            if !same {
                return Err(ErrorBody::new(
                    ErrorCode::Stale,
                    format!("{} changed on disk since it was opened", shown.wire),
                ));
            }
        }
        if let Ok(old) = &current {
            if !old.is_file() {
                return Err(invalid(format!("{} isn't a regular file", shown.wire)));
            }
            // The swap replaces the file's inode, which would quietly split
            // it from its other names.
            if has_other_links(old) {
                return Err(ErrorBody::new(
                    ErrorCode::InvalidRequest,
                    format!(
                        "{} has other hard links; saving would separate them",
                        path::file_name(&shown.wire)
                    ),
                ));
            }
            // The edited file keeps its permissions.
            let _ = std::fs::set_permissions(&partial_native, old.permissions());
        }
        std::fs::rename(&partial_native, &edit.native).map_err(|e| io_error(&e, &shown.wire))?;
        let _ = sync_dir(&parent);
        entry_for(&shown.native, &shown.wire)
    })
    .await;
    // The rename moved the partial away; on failure it must go.
    partial.armed = replaced.is_err();
    Ok(WriteResponse::Done { entry: replaced? })
}

/// Whether the file has more than one name (hard links; Unix only).
fn has_other_links(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// Where a quick edit really writes. A symlink to a file is edited through
/// (the link stays; the target is checked like any other path); a missing
/// file is created; anything else that isn't a regular file is refused.
fn edit_target(guard: &super::guard::WriteGuard, shown: &Checked) -> Result<Checked, ErrorBody> {
    match std::fs::symlink_metadata(&shown.native) {
        // A name Windows can't hold doesn't exist; the name check refuses it.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidFilename
            ) =>
        {
            Ok(shown.clone())
        }
        Err(e) => Err(io_error(&e, &shown.wire)),
        Ok(m) if m.file_type().is_symlink() => {
            let real = std::fs::canonicalize(&shown.native).map_err(|e| {
                invalid(format!("{} is a link that leads nowhere ({e})", shown.wire))
            })?;
            let real_wire = real
                .to_str()
                .and_then(|s| crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, s))
                .ok_or_else(|| invalid(format!("{} can't be resolved", shown.wire)))?;
            let checked = guard.check(&real_wire)?;
            match std::fs::symlink_metadata(&checked.native) {
                Ok(t) if t.is_file() => Ok(checked),
                Ok(t) if t.is_dir() => Err(ErrorBody::new(
                    ErrorCode::IsADirectory,
                    format!("is a folder: {}", shown.wire),
                )),
                Ok(_) => Err(invalid(format!("{} isn't a regular file", shown.wire))),
                Err(e) => Err(io_error(&e, &shown.wire)),
            }
        }
        Ok(m) if m.is_dir() => Err(ErrorBody::new(
            ErrorCode::IsADirectory,
            format!("is a folder: {}", shown.wire),
        )),
        Ok(m) if m.is_file() => Ok(shown.clone()),
        Ok(_) => Err(invalid(format!("{} isn't a regular file", shown.wire))),
    }
}

#[cfg(test)]
pub(crate) mod tests;
