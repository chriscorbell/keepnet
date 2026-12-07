//! The `hash` capability (M5): BLAKE3 of a file, the hashed source read of a
//! copy between nodes, and the tree walk a copy starts with. See
//! `keepnet_proto::agent::hash` for the protocol.
//!
//! * [`HashRequest::File`] hashes on the blocking pool, with a cancel flag and
//!   progress like the write operations ([`Work`]).
//! * [`HashRequest::Read`] rehashes the part of the file the destination
//!   already has, tells the hub what it is about to send, then POSTs the rest
//!   to the transfer URL while hashing the bytes as they are read. The digest
//!   is only answered once the hub took every byte and the file proved
//!   unchanged.
//! * [`tree`] walks a folder (or a file) without ever following links.

use super::fs::mtime_ms;
use super::gate::file::GatedFile;
use super::gate::{Class, Gate, Scope};
use super::io_error;
use super::write::{CancelOnDrop, Work, blocking};
use crate::dispatch::{Ctx, Out, respond};
use crate::paths::{self, Target};
use futures_util::StreamExt;
use keepnet_proto::agent::AgentResponse;
use keepnet_proto::agent::hash::{HashRequest, HashResponse, TREE_CHUNK_ENTRIES, TreeEntry};
use keepnet_proto::agent::write::FileBaseline;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, names, path};
use std::ffi::OsString;
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// How often a running hash request tells the hub it is alive (the hub's
/// per-frame timeout is 30 s).
const PROGRESS_EVERY: Duration = Duration::from_secs(5);
/// While a tree walk is silent, an empty chunk goes out this often.
const TREE_KEEPALIVE: Duration = Duration::from_secs(15);
/// Largest read buffer for hashing from disk.
const READ_BUF: usize = 1 << 20;

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

/// Hashes the next `len` bytes of `file` (from its current position) into
/// `hasher`, counting them in `work` and stopping when it is cancelled. A
/// file that ends early fails with `short` (a source that shrank is `stale`,
/// a partial that lost bytes is `io`).
pub(crate) fn hash_prefix(
    file: &mut File,
    len: u64,
    hasher: &mut blake3::Hasher,
    work: &Work,
    wire: &str,
    short: ErrorCode,
) -> Result<(), ErrorBody> {
    let mut buf = vec![0u8; usize::try_from(len).unwrap_or(READ_BUF).clamp(1, READ_BUF)];
    let mut left = len;
    while left > 0 {
        work.check()?;
        let want = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        match file.read(&mut buf[..want]) {
            Ok(0) => {
                return Err(ErrorBody::new(
                    short,
                    format!("{wire} ended before its {len} bytes were read"),
                ));
            }
            Ok(n) => {
                hasher.update(&buf[..n]);
                left -= n as u64;
                work.add_bytes(n as u64);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(&e, wire)),
        }
    }
    Ok(())
}

fn hex(hasher: &blake3::Hasher) -> String {
    hasher.finalize().to_hex().to_string()
}

/// Serves one [`HashRequest`] to completion (progress frames, then the
/// result), like `ops::write::handle`.
pub async fn handle(ctx: &Ctx, out: &Out, id: u64, req: HashRequest) {
    handle_every(ctx, out, id, req, PROGRESS_EVERY).await;
}

async fn handle_every(ctx: &Ctx, out: &Out, id: u64, req: HashRequest, every: Duration) {
    let work = Work::new();
    // The hub's `Cancel` aborts this task; the blocking work notices.
    let _cancel = CancelOnDrop(work.clone());
    // Hashing and reading hold a thread for as long as the file takes: the
    // long slots of the file's mount (see [`super::gate`]).
    let (HashRequest::File { path, .. } | HashRequest::Read { path, .. }) = &req;
    let scope = Scope::paths(Class::Long, &[path]);
    let run = scope.run(async {
        match req {
            HashRequest::File {
                path,
                length,
                expect,
            } => file(&work, path, length, expect).await,
            HashRequest::Read {
                transfer_id,
                path,
                offset,
                expect,
            } => read(ctx, out, id, &work, &transfer_id, &path, offset, expect).await,
        }
    });
    tokio::pin!(run);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let result = loop {
        tokio::select! {
            r = &mut run => break r,
            _ = ticker.tick() => {
                let progress = HashResponse::Progress {
                    bytes_done: work.bytes_done(),
                    bytes_total: work.bytes_total(),
                };
                if !respond(out, id, true, Ok(AgentResponse::Hash(progress))).await {
                    return;
                }
            }
        }
    };
    respond(out, id, false, result.map(AgentResponse::Hash)).await;
}

/// The native path of a wire path naming a file or folder (not the virtual
/// root).
fn resolve(wire: &str) -> Result<(String, PathBuf), ErrorBody> {
    match paths::resolve_checked(wire)? {
        Target::VirtualRoot => Err(ErrorBody::new(ErrorCode::IsADirectory, "is a folder: /")),
        Target::Path { wire, native } => Ok((wire, native)),
    }
}

fn stale(wire: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Stale,
        format!("{wire} changed while it was being read"),
    )
}

/// What a file looked like when it was opened.
struct Snapshot {
    size: u64,
    mtime_ms: Option<i64>,
}

impl Snapshot {
    fn of(meta: &Metadata) -> Self {
        Snapshot {
            size: meta.len(),
            mtime_ms: mtime_ms(meta),
        }
    }

    fn matches(&self, meta: &Metadata) -> bool {
        meta.is_file() && meta.len() == self.size && mtime_ms(meta) == self.mtime_ms
    }

    fn matches_baseline(&self, base: &FileBaseline) -> bool {
        self.size == base.size && base.mtime_ms.is_none_or(|ms| self.mtime_ms == Some(ms))
    }
}

/// True while both the opened file and the path still look like `snap`.
fn unchanged(snap: &Snapshot, file: &File, native: &Path) -> bool {
    file.metadata().is_ok_and(|m| snap.matches(&m))
        && std::fs::metadata(native).is_ok_and(|m| snap.matches(&m))
}

/// `HashRequest::File`.
async fn file(
    work: &Work,
    path: String,
    length: Option<u64>,
    expect: Option<FileBaseline>,
) -> Result<HashResponse, ErrorBody> {
    let work = work.clone();
    blocking(move || file_blocking(&work, &path, length, expect)).await
}

fn file_blocking(
    work: &Work,
    path: &str,
    length: Option<u64>,
    expect: Option<FileBaseline>,
) -> Result<HashResponse, ErrorBody> {
    let (wire, native) = resolve(path)?;
    work.check()?;
    // Look before opening: opening a FIFO or device could block forever.
    let meta = std::fs::metadata(&native).map_err(|e| io_error(&e, &wire))?;
    check_regular(&meta, &wire)?;
    let mut file = File::open(&native).map_err(|e| io_error(&e, &wire))?;
    let opened = file.metadata().map_err(|e| io_error(&e, &wire))?;
    check_regular(&opened, &wire)?;
    let snap = Snapshot::of(&opened);
    if expect.as_ref().is_some_and(|b| !snap.matches_baseline(b)) {
        return Err(ErrorBody::new(
            ErrorCode::Stale,
            format!("{wire} changed on disk since it was looked at"),
        ));
    }
    let want = match length {
        Some(n) if n > snap.size => {
            return Err(ErrorBody::new(
                ErrorCode::RangeNotSatisfiable,
                format!("{wire} has {} bytes, not {n}", snap.size),
            ));
        }
        Some(n) => n,
        None => snap.size,
    };
    work.set_total(want);
    let mut hasher = blake3::Hasher::new();
    hash_prefix(&mut file, want, &mut hasher, work, &wire, ErrorCode::Stale)?;
    if expect.is_some() && !unchanged(&snap, &file, &native) {
        return Err(stale(&wire));
    }
    Ok(HashResponse::Digest {
        blake3: hex(&hasher),
        size: want,
        mtime_ms: snap.mtime_ms,
    })
}

fn check_regular(meta: &Metadata, wire: &str) -> Result<(), ErrorBody> {
    if meta.is_dir() {
        return Err(ErrorBody::new(
            ErrorCode::IsADirectory,
            format!("is a folder: {wire}"),
        ));
    }
    if !meta.is_file() {
        return Err(invalid(format!("not a regular file: {wire}")));
    }
    Ok(())
}

/// A file opened for the hashed read.
struct Source {
    file: File,
    native: PathBuf,
    wire: String,
    snap: Snapshot,
    mode: Option<u32>,
}

#[cfg(unix)]
fn mode_of(meta: &Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_of(_meta: &Metadata) -> Option<u32> {
    None
}

fn open_source(path: &str, expect: Option<FileBaseline>) -> Result<Source, ErrorBody> {
    let (wire, native) = resolve(path)?;
    // Links are never copied between nodes, not even a link at the path
    // itself (which `File` would follow).
    let link = std::fs::symlink_metadata(&native).map_err(|e| io_error(&e, &wire))?;
    if link.file_type().is_symlink() {
        return Err(invalid(format!(
            "\u{201c}{}\u{201d} is a link; links aren't copied between nodes.",
            path::file_name(&wire)
        )));
    }
    check_regular(&link, &wire)?;
    let file = open_nofollow(&native).map_err(|e| io_error(&e, &wire))?;
    let opened = file.metadata().map_err(|e| io_error(&e, &wire))?;
    check_regular(&opened, &wire)?;
    let snap = Snapshot::of(&opened);
    if expect.as_ref().is_some_and(|b| !snap.matches_baseline(b)) {
        return Err(ErrorBody::new(
            ErrorCode::Stale,
            format!("{wire} changed on disk since it was looked at"),
        ));
    }
    Ok(Source {
        file,
        native,
        wire,
        mode: mode_of(&opened),
        snap,
    })
}

fn open_nofollow(native: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(native)
    }
    #[cfg(not(unix))]
    {
        File::open(native)
    }
}

/// `HashRequest::Read`: see the module docs.
#[allow(clippy::too_many_arguments)]
async fn read(
    ctx: &Ctx,
    out: &Out,
    id: u64,
    work: &Work,
    transfer_id: &str,
    path: &str,
    offset: u64,
    expect: Option<FileBaseline>,
) -> Result<HashResponse, ErrorBody> {
    if transfer_id.is_empty() {
        return Err(invalid("missing transfer id"));
    }
    work.check()?;
    // Opening and rehashing what the destination already has.
    let (source, hasher) = {
        let (work, path) = (work.clone(), path.to_string());
        blocking(move || {
            let mut source = open_source(&path, expect)?;
            if offset > source.snap.size {
                return Err(ErrorBody::new(
                    ErrorCode::RangeNotSatisfiable,
                    format!(
                        "offset {offset} is past the end of {} ({} bytes)",
                        source.wire, source.snap.size
                    ),
                ));
            }
            work.set_total(source.snap.size);
            let mut hasher = blake3::Hasher::new();
            hash_prefix(
                &mut source.file,
                offset,
                &mut hasher,
                &work,
                &source.wire,
                ErrorCode::Stale,
            )?;
            source
                .file
                .seek(SeekFrom::Start(offset))
                .map_err(|e| io_error(&e, &source.wire))?;
            Ok((source, hasher))
        })
        .await?
    };
    let length = source.snap.size - offset;
    let started = HashResponse::Started {
        size: source.snap.size,
        length,
        mtime_ms: source.snap.mtime_ms,
        mode: source.mode,
    };
    if !respond(out, id, true, Ok(AgentResponse::Hash(started))).await {
        return Err(ErrorBody::new(
            ErrorCode::Cancelled,
            "the connection to the hub closed",
        ));
    }
    let hasher = Arc::new(Mutex::new(hasher));
    if length > 0 {
        let sent = Arc::new(AtomicU64::new(0));
        let file = source
            .file
            .try_clone()
            .map_err(|e| io_error(&e, &source.wire))?;
        let body = hashing_body(file, &source.wire, length, &hasher, &sent, work);
        let url = ctx.endpoints.transfer_url(transfer_id);
        let response = ctx
            .http
            .post(url)
            .bearer_auth(&ctx.credential)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, length)
            .body(body)
            .send()
            .await;
        // A file that shrank or changed breaks the body; say so, not "io".
        let moved = || !unchanged(&source.snap, &source.file, &source.native);
        let response = match response {
            Ok(r) => r,
            Err(e) if moved() => {
                tracing::debug!("sending {} failed after it changed: {e}", source.wire);
                return Err(stale(&source.wire));
            }
            Err(e) => {
                return Err(ErrorBody::new(
                    ErrorCode::Io,
                    format!("couldn't send the bytes to the hub: {e}"),
                ));
            }
        };
        let status = response.status();
        if status.is_redirection() {
            return Err(ErrorBody::new(
                ErrorCode::Io,
                crate::tls::redirect_error(status, &response).to_string(),
            ));
        }
        match status.as_u16() {
            200..=299 => {}
            410 => {
                return Err(ErrorBody::new(
                    ErrorCode::Cancelled,
                    "the hub no longer wants these bytes (HTTP 410)",
                ));
            }
            other => {
                return Err(ErrorBody::new(
                    ErrorCode::Io,
                    format!("the hub answered the transfer with HTTP {other}"),
                ));
            }
        }
        if sent.load(Ordering::Relaxed) != length {
            return Err(if moved() {
                stale(&source.wire)
            } else {
                ErrorBody::new(
                    ErrorCode::Io,
                    format!("{} ended before its last byte was sent", source.wire),
                )
            });
        }
    }
    // The last check: a file that changed while it was read never verifies.
    if !unchanged(&source.snap, &source.file, &source.native) {
        return Err(stale(&source.wire));
    }
    let digest = hex(&hasher.lock().unwrap_or_else(PoisonError::into_inner));
    Ok(HashResponse::Digest {
        blake3: digest,
        size: source.snap.size,
        mtime_ms: source.snap.mtime_ms,
    })
}

/// The POST body: `length` bytes of `file` from its position, each chunk
/// hashed as it is read.
fn hashing_body(
    file: File,
    wire: &str,
    length: u64,
    hasher: &Arc<Mutex<blake3::Hasher>>,
    sent: &Arc<AtomicU64>,
    work: &Work,
) -> reqwest::Body {
    let (hasher, sent, work) = (hasher.clone(), sent.clone(), work.clone());
    // Every read goes through the gate, on the long slots of the file's mount.
    let stream = GatedFile::on_system(wire, file)
        .into_stream(length)
        .map(move |chunk| {
            if let Ok(bytes) = &chunk {
                hasher
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .update(bytes);
                sent.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                work.add_bytes(bytes.len() as u64);
            }
            chunk
        });
    reqwest::Body::wrap_stream(stream)
}

// --- Tree ------------------------------------------------------------------

/// What the walking thread sends the forwarder.
enum Walk {
    Chunk(Vec<TreeEntry>),
    End,
}

/// Serves one `Tree` walk: `Tree` chunks with `more: true`, the last one
/// with `more: false`.
pub async fn tree(_ctx: &Ctx, out: &Out, id: u64, path: String) {
    tree_every(out, id, path, TREE_KEEPALIVE).await;
}

async fn tree_every(out: &Out, id: u64, path: String, keepalive: Duration) {
    let (tx, rx) = mpsc::channel(2);
    // Detached: the walk stops by itself when the forwarder is dropped. It
    // holds a long slot of the folder's mount until it returns.
    let scope = Scope::paths(Class::Long, &[&path]);
    let refused = tx.clone();
    match Gate::system().spawn(&scope, move || {
        let end = match walk_tree(&path, &mut |chunk| {
            tx.blocking_send(Ok(Walk::Chunk(chunk))).is_ok()
        }) {
            Ok(true) => Ok(Walk::End),
            Ok(false) => return,
            Err(e) => Err(e),
        };
        let _ = tx.blocking_send(end);
    }) {
        Ok(walk) => drop(walk),
        Err(e) => {
            let _ = refused.try_send(Err(e));
        }
    }
    drop(refused);
    forward_tree(out, id, rx, keepalive).await;
}

/// Sends the chunks arriving on `rx` as `Tree` responses, the last one with
/// `more: false`. While the walk is silent for `keepalive`, an empty chunk
/// goes out so the hub's per-frame timeout doesn't fire.
async fn forward_tree(
    out: &Out,
    id: u64,
    mut rx: mpsc::Receiver<Result<Walk, ErrorBody>>,
    keepalive: Duration,
) {
    let chunk = |entries| Ok(AgentResponse::Tree { entries });
    // Hold one chunk back so the final one can carry `more: false`.
    let mut pending: Option<Vec<TreeEntry>> = None;
    loop {
        match tokio::time::timeout(keepalive, rx.recv()).await {
            Ok(Some(Ok(Walk::Chunk(c)))) => {
                if let Some(prev) = pending.replace(c)
                    && !respond(out, id, true, chunk(prev)).await
                {
                    return;
                }
            }
            Ok(Some(Ok(Walk::End))) => break,
            Ok(Some(Err(e))) => {
                respond(out, id, false, Err(e)).await;
                return;
            }
            Ok(None) => {
                let e = ErrorBody::new(ErrorCode::Internal, "the tree walk stopped unexpectedly");
                respond(out, id, false, Err(e)).await;
                return;
            }
            Err(_) => {
                let c = pending.take().unwrap_or_default();
                if !respond(out, id, true, chunk(c)).await {
                    return;
                }
            }
        }
    }
    respond(out, id, false, chunk(pending.unwrap_or_default())).await;
}

fn tree_entry(rel: &str, meta: &Metadata) -> TreeEntry {
    let is_symlink = meta.file_type().is_symlink();
    let kind = if is_symlink {
        EntryKind::Other
    } else if meta.is_dir() {
        EntryKind::Dir
    } else if meta.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    };
    TreeEntry {
        rel: rel.to_string(),
        kind,
        size: if kind == EntryKind::File {
            meta.len()
        } else {
            0
        },
        mtime_ms: mtime_ms(meta),
        mode: mode_of(meta),
        is_symlink,
        error: None,
    }
}

/// The children of a folder, sorted by name (so a walk is repeatable).
fn list_children(native: &Path) -> io::Result<Vec<(OsString, Option<std::fs::FileType>)>> {
    let mut names = Vec::new();
    for item in std::fs::read_dir(native)? {
        let item = item?;
        names.push((item.file_name(), item.file_type().ok()));
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(names)
}

struct Level {
    native: PathBuf,
    rel: String,
    children: std::vec::IntoIter<(OsString, Option<std::fs::FileType>)>,
}

/// Walks `root` pre-order, never following links (not even `root` itself),
/// handing chunks of at most [`TREE_CHUNK_ENTRIES`] entries to `emit`
/// (which returns false to stop). Keepnet's internal names are skipped.
/// `Ok(false)` means `emit` stopped the walk.
fn walk_tree(root: &str, emit: &mut dyn FnMut(Vec<TreeEntry>) -> bool) -> Result<bool, ErrorBody> {
    let (wire, native) = resolve(root)?;
    if names::is_internal_name(path::file_name(&wire)) {
        return Err(invalid(format!(
            "\"{}\" is reserved for Keepnet",
            path::file_name(&wire)
        )));
    }
    let meta = std::fs::symlink_metadata(&native).map_err(|e| io_error(&e, &wire))?;
    let mut buffer: Vec<TreeEntry> = Vec::new();
    let mut stack: Vec<Level> = Vec::new();
    // How an entry is named in an error message.
    let shown = |rel: &str| {
        if rel.is_empty() {
            wire.clone()
        } else {
            format!("{wire}/{rel}")
        }
    };
    let mut push = |entry: TreeEntry, buffer: &mut Vec<TreeEntry>| -> bool {
        buffer.push(entry);
        buffer.len() < TREE_CHUNK_ENTRIES || emit(std::mem::take(buffer))
    };
    // Reports a folder (and queues its children), or the reason it can't be
    // listed.
    let enter =
        |native: PathBuf, rel: String, mut entry: TreeEntry, stack: &mut Vec<Level>| -> TreeEntry {
            if entry.kind == EntryKind::Dir {
                // A folder macOS would ask about is reported, not opened.
                if let Err(e) = crate::tcc::check_native(&native) {
                    entry.error = Some(e);
                    return entry;
                }
                match list_children(&native) {
                    Ok(children) => stack.push(Level {
                        native,
                        rel,
                        children: children.into_iter(),
                    }),
                    Err(e) => entry.error = Some(io_error(&e, &shown(&entry.rel))),
                }
            }
            entry
        };
    let root_entry = enter(
        native.clone(),
        String::new(),
        tree_entry("", &meta),
        &mut stack,
    );
    if !push(root_entry, &mut buffer) {
        return Ok(false);
    }
    while let Some(level) = stack.last_mut() {
        let Some((name, file_type)) = level.children.next() else {
            stack.pop();
            continue;
        };
        let Some(text) = name.to_str() else {
            // A name that isn't text can't travel as a wire path: report it
            // as something that is never copied.
            let rel = join_rel(&level.rel, &name.to_string_lossy());
            let entry = TreeEntry {
                rel,
                kind: EntryKind::Other,
                size: 0,
                mtime_ms: None,
                mode: None,
                is_symlink: false,
                error: None,
            };
            if !push(entry, &mut buffer) {
                return Ok(false);
            }
            continue;
        };
        let rel = join_rel(&level.rel, text);
        if names::is_internal_name(text) {
            // Keepnet's own folders and stages can't be copied (the agent
            // refuses those names). Report them as something that is never
            // copied, so the hub counts them as left out and a move keeps
            // its source instead of trashing what was never copied.
            let entry = TreeEntry {
                rel,
                kind: EntryKind::Other,
                size: 0,
                mtime_ms: None,
                mode: None,
                is_symlink: false,
                error: None,
            };
            if !push(entry, &mut buffer) {
                return Ok(false);
            }
            continue;
        }
        let child = level.native.join(&name);
        let entry = match std::fs::symlink_metadata(&child) {
            Ok(meta) => enter(child, rel.clone(), tree_entry(&rel, &meta), &mut stack),
            // Gone since the listing.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => TreeEntry {
                rel: rel.clone(),
                kind: match file_type {
                    Some(t) if t.is_dir() => EntryKind::Dir,
                    Some(t) if t.is_file() => EntryKind::File,
                    _ => EntryKind::Other,
                },
                size: 0,
                mtime_ms: None,
                mode: None,
                is_symlink: file_type.is_some_and(|t| t.is_symlink()),
                error: Some(io_error(&e, &shown(&rel))),
            },
        };
        if !push(entry, &mut buffer) {
            return Ok(false);
        }
    }
    Ok(buffer.is_empty() || emit(buffer))
}

fn join_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

#[cfg(test)]
mod tests;
