//! Copy and move within the node (owner: A2).
//!
//! A copy never writes the final name directly: the item (a file or a whole
//! tree) is built under `.keepnet-partial-<random>` in the destination
//! folder and renamed into place without overwriting, so a crash or a
//! cancel leaves nothing half-written under a real name.
//!
//! Files are cloned when the filesystem can (Linux `FICLONE`, macOS
//! `clonefile`, Windows `CopyFileExW` through `std::fs::copy`, which uses
//! block cloning on ReFS / Dev Drive) and copied in chunks otherwise.
//! Cancellation is checked between chunks and entries. Windows copies a file
//! in one call, so a cancel waits for the file in progress.
//!
//! Symlinks inside a tree (and a symlink given as the source) are recreated
//! as symlinks on Unix and never followed. On Windows creating a link needs
//! privileges and following one could loop, so a tree containing a link is
//! refused with `unsupported` and a link source is too. Sockets, FIFOs and
//! devices inside a tree are skipped by a plain copy (the source stays, so
//! nothing is lost); as the source they are refused. A *move* by copying
//! (across drives) deletes the source afterwards, so it first walks the tree
//! and refuses with `unsupported`, changing nothing, if the copy would leave
//! anything behind (special files, Keepnet's own folders). Every copied file
//! and folder is fsynced before the final rename and before the source goes.
//!
//! What a copy carries: contents, permission bits and modification times,
//! and (on Unix) symlinks. Extended attributes, ACLs and ownership are not
//! carried across drives (a rename within a drive keeps everything).
//!
//! `replace` copies the item to its partial name first and trashes the
//! existing destination only right before the final rename, so a failed or
//! cancelled copy never costs the user the old item.

use super::fsutil;
use super::guard::Checked;
use super::partials::Shape;
use super::{Work, WriteCtx, conflict, trash};
use crate::ops::{fs as opfs, io_error};
use crate::paths::{self, Flavor};
use keepnet_proto::agent::write::{TransferOp, WriteResponse};
use keepnet_proto::api::ConflictMode;
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry, names, path};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Bytes moved between cancellation checks.
const CHUNK: u64 = 8 * 1024 * 1024;
/// Highest number tried for "keep both" names after losing a race.
const MAX_NUMBERED: u32 = 10_000;

/// Clones `src` to a new file `dst`: an instant copy-on-write copy where the
/// filesystem supports it. On `Err` nothing may exist at `dst`.
pub(crate) type CloneFn = fn(&Path, &Path) -> io::Result<()>;

/// Copies or moves `source` into `dest_dir` (blocking). Answers
/// `Done { entry }`, `Conflict { existing }` or `Skipped { existing }`.
pub fn transfer(
    ctx: &WriteCtx,
    op: TransferOp,
    source: &str,
    dest_dir: &str,
    mode: ConflictMode,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    transfer_with(ctx, op, source, dest_dir, mode, work, clone_file)
}

/// [`transfer`] with the clone attempt injected (tests force "cloning
/// fails").
pub(crate) fn transfer_with(
    ctx: &WriteCtx,
    op: TransferOp,
    source: &str,
    dest_dir: &str,
    mode: ConflictMode,
    work: &Work,
    clone: CloneFn,
) -> Result<WriteResponse, ErrorBody> {
    work.check()?;
    let src_wire = normalize(source)?;
    let dest_dir_wire = normalize(dest_dir)?;
    if src_wire == "/" || path::is_drive_segment(path::file_name(&src_wire)) {
        return Err(invalid(
            "a whole drive or the root can't be copied or moved",
        ));
    }

    // Source.
    let src = match op {
        TransferOp::Move => ctx.guard.check(&src_wire)?,
        TransferOp::Copy => {
            if path::segments(&src_wire).any(names::is_internal_name) {
                return Err(invalid("Keepnet's own files can't be copied"));
            }
            match paths::resolve_checked(&src_wire)? {
                paths::Target::VirtualRoot => {
                    return Err(invalid("the drive list can't be copied"));
                }
                paths::Target::Path { wire, native } => Checked { wire, native },
            }
        }
    };
    let name = path::file_name(&src.wire).to_string();
    let src_meta = fs::symlink_metadata(&src.native).map_err(|e| io_error(&e, &src.wire))?;
    let src_is_dir = src_meta.file_type().is_dir();
    let src_real = resolved(&src.native);

    // Destination folder and name.
    let dest_wire = path::join(&dest_dir_wire, &name);
    let dest = ctx.guard.check(&dest_wire)?;
    let dest_parent = dest
        .native
        .parent()
        .ok_or_else(|| invalid("the destination has no folder"))?
        .to_path_buf();
    let parent_meta = fs::metadata(&dest_parent).map_err(|e| io_error(&e, &dest_dir_wire))?;
    if !parent_meta.is_dir() {
        return Err(ErrorBody::new(
            ErrorCode::NotADirectory,
            format!("not a folder: {dest_dir_wire}"),
        ));
    }
    let dest_parent_real = resolved(&dest_parent);

    // A folder can't go into itself.
    if src_is_dir && inside(&dest_parent_real, &src_real, &src.native) {
        return Err(invalid("a folder can't be copied or moved into itself"));
    }
    // Moving onto its own place changes nothing.
    let same_place = src_real.parent().is_some_and(|p| p == dest_parent_real)
        || src
            .native
            .parent()
            .is_some_and(|p| fsutil::same_entry(p, &dest_parent));
    if op == TransferOp::Move && same_place {
        return Ok(WriteResponse::Done {
            entry: fsutil::entry_for(&src.native, &src.wire)?,
        });
    }
    // Replacing the item with itself, or with a folder that holds it, would
    // trash the source before it is read.
    let replacing = mode == ConflictMode::Replace && fs::symlink_metadata(&dest.native).is_ok();
    if replacing {
        if same_place && fsutil::same_entry(&src.native, &dest.native) {
            return Err(invalid("can't replace an item with itself"));
        }
        if inside(&src_real, &resolved(&dest.native), &dest.native) {
            return Err(invalid("can't replace a folder with an item inside it"));
        }
    }

    // `replace` leaves the existing item alone for now: it goes to the trash
    // right before the new one is renamed into its place (see `Job`).
    let target = if replacing {
        (dest.wire.clone(), dest.native.clone())
    } else {
        match conflict::resolve(ctx, &dest, mode, src_is_dir, work)? {
            conflict::Target::Free { wire, native } => (wire, native),
            conflict::Target::Conflict(existing) => {
                return Ok(WriteResponse::Conflict { existing });
            }
            conflict::Target::Skip(existing) => return Ok(WriteResponse::Skipped { existing }),
        }
    };

    let job = Job {
        ctx,
        src: &src,
        src_meta: &src_meta,
        name: &name,
        dest_parent: &dest_parent,
        dest_dir_wire: &dest_dir_wire,
        mode,
        is_dir: src_is_dir,
        replacing: replacing.then_some(&dest),
        work,
        clone,
    };
    let placed = match op {
        TransferOp::Move => move_item(&job, target)?,
        TransferOp::Copy => copy_item(&job, target, false)?,
    };
    match placed {
        Placed::Done { wire, native } => Ok(WriteResponse::Done {
            entry: fsutil::entry_for(&native, &wire)?,
        }),
        Placed::Conflict(existing) => Ok(if mode == ConflictMode::Skip {
            WriteResponse::Skipped { existing }
        } else {
            WriteResponse::Conflict { existing }
        }),
    }
}

enum Placed {
    Done { wire: String, native: PathBuf },
    Conflict(FileEntry),
}

/// Everything one transfer needs, so the steps don't take a dozen arguments.
#[derive(Clone, Copy)]
struct Job<'a> {
    ctx: &'a WriteCtx,
    src: &'a Checked,
    src_meta: &'a Metadata,
    name: &'a str,
    dest_parent: &'a Path,
    dest_dir_wire: &'a str,
    mode: ConflictMode,
    is_dir: bool,
    /// With `replace`: the existing destination, trashed only when the new
    /// item is ready to be renamed into its place.
    replacing: Option<&'a Checked>,
    work: &'a Work,
    clone: CloneFn,
}

impl Job<'_> {
    /// Puts the item `replace` is replacing into the trash (a no-op for any
    /// other mode). Not cancellable: once it starts it finishes. Fails with
    /// `cannot_trash` when there is no trash for it; the caller then keeps
    /// the old item and drops the new one.
    fn trash_replaced(&self) -> Result<(), ErrorBody> {
        let Some(dest) = self.replacing else {
            return Ok(());
        };
        match trash::trash_checked(self.ctx, dest, &Work::new()) {
            Ok(_) => Ok(()),
            // Gone since we looked: nothing to replace.
            Err(e) if e.code == ErrorCode::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn move_item(job: &Job, target: (String, PathBuf)) -> Result<Placed, ErrorBody> {
    let src = job.src;
    let (wire, native) = target;
    // With `replace` across filesystems the rename can't work: skip straight
    // to copying, which trashes the old item only once the new one is built.
    let crosses = job.replacing.is_some() && different_filesystems(&src.native, job.dest_parent);
    if !crosses {
        job.work.check()?;
        let attempt = if job.replacing.is_some() {
            move_replacing(job, &wire, &native)?
        } else {
            match fsutil::rename_noreplace(&src.native, &native) {
                Ok(()) => {
                    sync_parent(&native);
                    sync_parent(&src.native);
                    Some(Placed::Done {
                        wire: wire.clone(),
                        native: native.clone(),
                    })
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    Some(race(job, &native, |to| {
                        fsutil::rename_noreplace(&src.native, to)
                            .inspect(|_| sync_parent(&src.native))
                    })?)
                }
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => None,
                Err(e) => return Err(io_error(&e, &src.wire)),
            }
        };
        if let Some(placed) = attempt {
            return Ok(placed);
        }
    }

    // Another filesystem: copy (durably), then remove the source. Nothing has
    // been trashed yet; the copy trashes a replaced destination only once the
    // new item is complete.
    let placed = copy_item(job, (wire, native), true)?;
    if matches!(placed, Placed::Done { .. }) {
        // The copy is in place and synced; finish the move even if the
        // request was cancelled meanwhile, so the item isn't left in both
        // places.
        fsutil::remove_tree(&src.native, &Work::new()).map_err(|e| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("copied {} but couldn't remove the original: {e}", src.wire),
            )
        })?;
        sync_parent(&src.native);
    }
    Ok(placed)
}

/// A move with `replace` on one filesystem. The source is first renamed to a
/// partial name next to the destination, so every step that can fail (the
/// rename across folders, a filesystem that turns out to be another one)
/// happens before anything is trashed. Then the old item goes to the trash
/// and the staged item takes its name. If either of those fails the source
/// is put back. `None`: the filesystems differ after all (copy instead), or
/// the staged item can't be journaled.
///
/// While staged, the item is the user's only copy and is hidden. It is
/// journaled as held (fsynced before the rename) so that, if the process dies
/// in between, the next start gives it back (see
/// `PartialJournal::recover_held`). The entry is forgotten only once the item
/// is in its place or back at the source; if putting it back fails the entry
/// stays, and so does the recovery.
fn move_replacing(job: &Job, wire: &str, native: &Path) -> Result<Option<Placed>, ErrorBody> {
    let src = job.src;
    let journal = &job.ctx.partials;
    let staged = job.dest_parent.join(fsutil::partial_name());
    // The shape the item has right now, not when the request was parsed: it
    // may have been swapped since (recovery gives it back whatever it is, but
    // the journal should say what was staged).
    let shape = fs::symlink_metadata(&src.native)
        .map_or_else(|_| Shape::of(job.src_meta), |m| Shape::of(&m));
    if !journal.record_held(&staged, &src.native, native, shape) {
        // A configured journal that can't be written: don't hide the user's
        // item where a crash would lose track of it. The copy path never
        // does.
        tracing::warn!(
            "the partial journal can't be written; moving {} by copying so it is never hidden",
            src.wire
        );
        return Ok(None);
    }
    match fsutil::rename_noreplace(&src.native, &staged) {
        Ok(()) => {}
        Err(e) => {
            // Nothing moved.
            journal.forget(&staged);
            return match e.kind() {
                io::ErrorKind::CrossesDevices => Ok(None),
                _ => Err(io_error(&e, &src.wire)),
            };
        }
    }
    let put_back = || match fsutil::rename_noreplace(&staged, &src.native) {
        Ok(()) => {
            sync_parent(&src.native);
            journal.forget(&staged);
        }
        Err(e) => tracing::warn!(
            "couldn't put {} back after a failed move (it is at {}, and will be recovered when the agent restarts): {e}",
            src.wire,
            staged.display()
        ),
    };
    if let Err(e) = job.trash_replaced() {
        put_back();
        return Err(e);
    }
    let placed = match fsutil::rename_noreplace(&staged, native) {
        Ok(()) => Placed::Done {
            wire: wire.to_string(),
            native: native.to_path_buf(),
        },
        // Taken again since the old item was trashed: the mode decides.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            match race(job, native, |to| fsutil::rename_noreplace(&staged, to)) {
                Ok(placed @ Placed::Done { .. }) => placed,
                other => {
                    put_back();
                    return other.map(Some);
                }
            }
        }
        Err(e) => {
            put_back();
            return Err(io_error(&e, wire));
        }
    };
    if let Placed::Done { native, .. } = &placed {
        sync_parent(native);
    }
    sync_parent(&src.native);
    // Durably in place: the entry can go.
    journal.forget(&staged);
    Ok(Some(placed))
}

/// Whether the item at `item` and the folder `dest` are on different
/// filesystems (when that can be told).
#[cfg(unix)]
fn different_filesystems(item: &Path, dest: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(item), fs::metadata(dest)) {
        (Ok(a), Ok(b)) => a.dev() != b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn different_filesystems(item: &Path, dest: &Path) -> bool {
    let parent = item.parent().unwrap_or(item);
    matches!((trash::dev_of(parent), trash::dev_of(dest)), (Some(x), Some(y)) if x != y)
}

/// Copies the item to a partial name and renames it into place. `durable`
/// (a move: the source is deleted afterwards) fsyncs everything first and
/// refuses trees the copy would leave pieces of behind.
fn copy_item(job: &Job, target: (String, PathBuf), durable: bool) -> Result<Placed, ErrorBody> {
    let (src, work) = (job.src, job.work);
    let (wire, native) = target;
    let partial = job.dest_parent.join(fsutil::partial_name());
    // Journaled before it exists; forgotten when this function ends, by which
    // time the partial was renamed into place or removed. A crash leaves the
    // entry for the next start's sweep.
    let _journaled = job.ctx.partials.local(&partial, Shape::of(job.src_meta));
    let result = (|| {
        let scan = scan_tree(&src.native, job.src_meta, work)?;
        if durable && scan.skipped {
            return Err(unmovable(&src.wire));
        }
        work.set_total(scan.bytes);
        copy_entry(
            &src.native,
            &partial,
            job.src_meta,
            true,
            durable,
            work,
            job.clone,
        )?;
        work.check()?;
        // The old item goes to the trash only now that its replacement is
        // complete; if that fails, the partial is dropped (by the caller)
        // and the old item stays.
        job.trash_replaced()?;
        match fsutil::rename_noreplace(&partial, &native) {
            Ok(()) => {
                sync_parent(&native);
                Ok(Placed::Done {
                    wire: wire.clone(),
                    native: native.clone(),
                })
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => race(job, &native, |to| {
                fsutil::rename_noreplace(&partial, to).inspect(|_| sync_parent(to))
            }),
            Err(e) => Err(io_error(&e, &wire)),
        }
    })();
    match &result {
        Ok(Placed::Done { .. }) => {}
        _ => {
            // Cleanup must run even when the request was cancelled.
            let _ = fsutil::remove_tree(&partial, &Work::new());
        }
    }
    result
}

fn unmovable(wire: &str) -> ErrorBody {
    // A refusal about this item, not a missing feature (`unsupported` reads as "update the agent").
    ErrorBody::new(
        ErrorCode::InvalidRequest,
        format!(
            "{wire} contains special files or Keepnet's own folders, which can't be moved to another drive"
        ),
    )
}

/// The destination name was taken between checking and renaming. `ask` and
/// `replace` report a conflict, `skip` skips, `keep_both` takes the next free
/// numbered name (`attempt` tries one). Every numbered name goes through the
/// guard like any other path.
fn race(
    job: &Job,
    taken: &Path,
    attempt: impl Fn(&Path) -> io::Result<()>,
) -> Result<Placed, ErrorBody> {
    if job.mode != ConflictMode::KeepBoth {
        return Ok(Placed::Conflict(fsutil::entry_for(
            taken,
            &path::join(job.dest_dir_wire, job.name),
        )?));
    }
    for n in 1..=MAX_NUMBERED {
        let numbered = names::numbered_name(job.name, n, job.is_dir);
        let checked = job
            .ctx
            .guard
            .check(&path::join(job.dest_dir_wire, &numbered))?;
        match attempt(&checked.native) {
            Ok(()) => {
                return Ok(Placed::Done {
                    wire: checked.wire,
                    native: checked.native,
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_error(&e, &checked.wire)),
        }
    }
    Err(ErrorBody::new(
        ErrorCode::Conflict,
        format!("no free name for {} in {}", job.name, job.dest_dir_wire),
    ))
}

// ---------------------------------------------------------------------------
// Copying
// ---------------------------------------------------------------------------

/// What a walk of a tree found.
struct Scan {
    /// Sum of the file sizes (the file's own size for a file). Symlinks
    /// count as nothing.
    bytes: u64,
    /// Something a copy leaves behind: a special file (FIFO, socket,
    /// device) or one of Keepnet's own names, anywhere in the tree.
    skipped: bool,
}

/// Walks `root` once for its size and for anything a copy would skip.
fn scan_tree(root: &Path, meta: &Metadata, work: &Work) -> Result<Scan, ErrorBody> {
    let mut scan = Scan {
        bytes: 0,
        skipped: false,
    };
    if meta.file_type().is_file() {
        scan.bytes = meta.len();
        return Ok(scan);
    }
    if !meta.file_type().is_dir() {
        return Ok(scan);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        work.check()?;
        crate::tcc::check_native(&dir)?;
        let rd = fs::read_dir(&dir).map_err(|e| ioe(&e, &dir))?;
        for ent in rd {
            let ent = ent.map_err(|e| ioe(&e, &dir))?;
            if names::is_internal_name(&ent.file_name().to_string_lossy()) {
                scan.skipped = true;
                continue;
            }
            let Ok(m) = ent.metadata() else { continue };
            let ft = m.file_type();
            if ft.is_dir() {
                stack.push(ent.path());
            } else if ft.is_file() {
                scan.bytes += m.len();
            } else if !ft.is_symlink() {
                scan.skipped = true;
            }
        }
    }
    Ok(scan)
}

/// Copies `src` (described by `meta`, from `symlink_metadata`) to the new
/// path `dst`. `top` marks the item the user asked for: special files are
/// refused there and skipped inside trees. `durable` fsyncs every file and
/// folder written (the caller is about to delete the source).
fn copy_entry(
    src: &Path,
    dst: &Path,
    meta: &Metadata,
    top: bool,
    durable: bool,
    work: &Work,
    clone: CloneFn,
) -> Result<(), ErrorBody> {
    work.check()?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return copy_symlink(src, dst);
    }
    if ft.is_dir() {
        crate::tcc::check_native(src)?;
        fs::create_dir(dst).map_err(|e| ioe(&e, dst))?;
        let rd = fs::read_dir(src).map_err(|e| ioe(&e, src))?;
        for ent in rd {
            let ent = ent.map_err(|e| ioe(&e, src))?;
            let fname = ent.file_name();
            if names::is_internal_name(&fname.to_string_lossy()) {
                continue;
            }
            let m = ent.metadata().map_err(|e| ioe(&e, &ent.path()))?;
            copy_entry(
                &ent.path(),
                &dst.join(&fname),
                &m,
                false,
                durable,
                work,
                clone,
            )?;
        }
        if durable {
            fsutil::sync_dir(dst).map_err(|e| ioe(&e, dst))?;
        }
        // Permissions and times last: a read-only folder must be filled
        // first, and filling a folder changes its mtime.
        let _ = fs::set_permissions(dst, meta.permissions());
        if let Some(ms) = opfs::mtime_ms(meta) {
            let _ = fsutil::set_mtime(dst, ms);
        }
        return Ok(());
    }
    if ft.is_file() {
        copy_file(src, dst, meta, work, clone)?;
        if let Some(ms) = opfs::mtime_ms(meta) {
            let _ = fsutil::set_mtime(dst, ms);
        }
        // Flushed before the permissions go on: a read-only file can't be
        // opened for flushing everywhere.
        if durable {
            sync_file(dst).map_err(|e| ioe(&e, dst))?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
        return Ok(());
    }
    if top {
        return Err(ErrorBody::new(
            ErrorCode::Unsupported,
            format!(
                "can't copy {}: it isn't a regular file, folder or link",
                src.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> Result<(), ErrorBody> {
    let target = fs::read_link(src).map_err(|e| ioe(&e, src))?;
    std::os::unix::fs::symlink(target, dst).map_err(|e| ioe(&e, dst))
}

#[cfg(not(unix))]
fn copy_symlink(src: &Path, _dst: &Path) -> Result<(), ErrorBody> {
    Err(ErrorBody::new(
        ErrorCode::Unsupported,
        format!("can't copy the link {} on Windows", src.display()),
    ))
}

/// Flushes a finished file to disk.
fn sync_file(p: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        // fsync works on a descriptor opened for reading.
        File::open(p)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        match OpenOptions::new().write(true).open(p) {
            Ok(f) => f.sync_all(),
            // A read-only attribute copied along: it can't be opened for
            // flushing, and the data was written by the copy call itself.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// One file: try the clone, then the chunked copy.
fn copy_file(
    src: &Path,
    dst: &Path,
    meta: &Metadata,
    work: &Work,
    clone: CloneFn,
) -> Result<(), ErrorBody> {
    if clone(src, dst).is_ok() {
        work.add_bytes(meta.len());
        return Ok(());
    }
    // A failed clone leaves nothing behind; be sure anyway.
    let _ = fs::remove_file(dst);
    copy_chunked(src, dst, work)
}

fn copy_chunked(src: &Path, dst: &Path, work: &Work) -> Result<(), ErrorBody> {
    let input = File::open(src).map_err(|e| ioe(&e, src))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| ioe(&e, dst))?;
    loop {
        work.check()?;
        // `Take<&File>` into a `File` uses the kernel's in-place copy
        // (`copy_file_range`) where there is one.
        let n = io::copy(&mut (&input).take(CHUNK), &mut output).map_err(|e| ioe(&e, dst))?;
        if n == 0 {
            break;
        }
        work.add_bytes(n);
    }
    output.flush().map_err(|e| ioe(&e, dst))?;
    Ok(())
}

/// Clones with the platform's copy-on-write call.
#[cfg(target_os = "linux")]
pub(crate) fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let input = File::open(src)?;
    let output = OpenOptions::new().write(true).create_new(true).open(dst)?;
    // SAFETY: both descriptors are open for the duration of the call.
    let rc = unsafe { libc::ioctl(output.as_raw_fd(), libc::FICLONE, input.as_raw_fd()) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        drop(output);
        let _ = fs::remove_file(dst);
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    /// `CLONE_NOFOLLOW` from `<sys/clonefile.h>`.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let s = CString::new(src.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let d = CString::new(dst.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `CopyFileExW` (through `std::fs::copy`) clones blocks on ReFS and Dev
/// Drive and copies normally elsewhere, so there is nothing to fall back
/// from.
#[cfg(windows)]
pub(crate) fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst).map(|_| ())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn clone_file(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Moves `from` to `to` by copying (for restore from the trash when the
/// original place is on another filesystem): copy durably to a partial name
/// next to `to`, rename into place, remove `from`. Refuses (`unsupported`,
/// nothing changed) a tree the copy would leave pieces of behind.
/// `Ok(false)` means `to` is taken.
pub(super) fn move_by_copy(
    ctx: &WriteCtx,
    from: &Path,
    to: &Path,
    work: &Work,
) -> Result<bool, ErrorBody> {
    let meta = fs::symlink_metadata(from).map_err(|e| ioe(&e, from))?;
    let parent = to
        .parent()
        .ok_or_else(|| invalid("the destination has no folder"))?;
    let partial = parent.join(fsutil::partial_name());
    let _journaled = ctx.partials.local(&partial, Shape::of(&meta));
    let result = (|| {
        let scan = scan_tree(from, &meta, work)?;
        if scan.skipped {
            let shown = paths::native_to_wire(Flavor::CURRENT, &from.to_string_lossy())
                .unwrap_or_else(|| from.display().to_string());
            return Err(unmovable(&shown));
        }
        work.set_total(scan.bytes);
        copy_entry(from, &partial, &meta, true, true, work, clone_file)?;
        work.check()?;
        match fsutil::rename_noreplace(&partial, to) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(ioe(&e, to)),
        }
    })();
    if !matches!(result, Ok(true)) {
        let _ = fsutil::remove_tree(&partial, &Work::new());
        return result;
    }
    sync_parent(to);
    fsutil::remove_tree(from, &Work::new()).map_err(|e| ioe(&e, from))?;
    Ok(true)
}

fn normalize(wire: &str) -> Result<String, ErrorBody> {
    path::normalize(wire).map_err(|e| invalid(&format!("invalid path: {e}")))
}

fn invalid(msg: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, msg)
}

/// Error for a native path, shown as a wire path when it maps to one.
pub(super) fn ioe(e: &io::Error, p: &Path) -> ErrorBody {
    let what = paths::native_to_wire(Flavor::CURRENT, &p.to_string_lossy())
        .unwrap_or_else(|| p.display().to_string());
    io_error(e, &what)
}

/// `p` with symlinks in its folders resolved (the last name is kept as is).
fn resolved(p: &Path) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => fs::canonicalize(parent)
            .map(|d| d.join(name))
            .unwrap_or_else(|_| p.to_path_buf()),
        _ => fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()),
    }
}

/// True when `inner` is `outer` or below it, by resolved path or because an
/// ancestor of `inner` is the same filesystem entry as `outer_native`
/// (case-insensitive filesystems, bind mounts).
fn inside(inner: &Path, outer: &Path, outer_native: &Path) -> bool {
    inner.starts_with(outer)
        || inner
            .ancestors()
            .any(|a| a.as_os_str() != "" && fsutil::same_entry(a, outer_native))
}

fn sync_parent(p: &Path) {
    if let Some(parent) = p.parent() {
        let _ = fsutil::sync_dir(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::write::guard::WriteGuard;
    use crate::ops::write::partials::{GRACE, PartialJournal};
    use crate::ops::write::trash::{self, TrashConfig};
    use crate::ops::write::upload::UploadLocks;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, SystemTime};

    struct Area {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    fn area() -> Area {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir(root.join("a")).unwrap();
        fs::create_dir(root.join("b")).unwrap();
        Area { _tmp: tmp, root }
    }

    fn ctx_for(a: &Area, read_only: &[String]) -> WriteCtx {
        WriteCtx {
            guard: WriteGuard::new(read_only).unwrap(),
            trash: TrashConfig {
                roots: vec![a.root.clone()],
                home: None,
                roots_only: true,
            },
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Default::default(),
        }
    }

    fn w(p: &Path) -> String {
        paths::native_to_wire(Flavor::CURRENT, &p.to_string_lossy()).unwrap()
    }

    fn go(
        ctx: &WriteCtx,
        op: TransferOp,
        src: &Path,
        dir: &Path,
        mode: ConflictMode,
    ) -> Result<WriteResponse, ErrorBody> {
        transfer(ctx, op, &w(src), &w(dir), mode, &Work::new())
    }

    fn done(r: Result<WriteResponse, ErrorBody>) -> FileEntry {
        match r.unwrap() {
            WriteResponse::Done { entry } => entry,
            other => panic!("expected done, got {other:?}"),
        }
    }

    fn set_mtime(p: &Path, secs: u64) {
        let f = fs::OpenOptions::new()
            .write(true)
            .open(p)
            .or_else(|_| File::open(p))
            .unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    /// Like `set_mtime`, for a folder (Windows opens those differently).
    fn set_folder_mtime(p: &Path, secs: u64) {
        crate::ops::write::fsutil::set_mtime(p, i64::try_from(secs * 1000).unwrap()).unwrap();
    }

    fn mtime_secs(p: &Path) -> u64 {
        fs::symlink_metadata(p)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn no_partials(dir: &Path) {
        for e in fs::read_dir(dir).unwrap() {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(".keepnet-partial"), "left behind: {name}");
        }
    }

    fn failing_clone(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[test]
    fn copies_a_file_and_keeps_its_time() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/photo.jpg");
        fs::write(&src, vec![7u8; 100_000]).unwrap();
        set_mtime(&src, 1_600_000_000);

        let work = Work::new();
        let r = transfer(
            &ctx,
            TransferOp::Copy,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &work,
        );
        let entry = done(r);
        let dst = a.root.join("b/photo.jpg");
        assert_eq!(entry.path, w(&dst));
        assert_eq!(entry.size, 100_000);
        assert_eq!(fs::read(&dst).unwrap(), vec![7u8; 100_000]);
        assert_eq!(mtime_secs(&dst), 1_600_000_000);
        assert!(src.exists());
        assert_eq!(work.bytes_done(), 100_000);
        assert_eq!(work.bytes_total(), Some(100_000));
        no_partials(&a.root.join("b"));
    }

    #[test]
    fn copies_a_tree_with_links_times_and_modes() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/proj");
        fs::create_dir_all(src.join("sub/deep")).unwrap();
        fs::write(src.join("top.txt"), b"top").unwrap();
        fs::write(src.join("sub/deep/x.sh"), b"#!/bin/sh\n").unwrap();
        // Links and permission modes: Unix only (Windows refuses a tree with
        // a link, and has no mode bits).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(src.join("sub/deep/x.sh"), fs::Permissions::from_mode(0o755))
                .unwrap();
            std::os::unix::fs::symlink("top.txt", src.join("link")).unwrap();
            std::os::unix::fs::symlink("/nowhere/at/all", src.join("dangling")).unwrap();
        }
        // Keepnet's own folders never travel.
        fs::create_dir(src.join(".keepnet-trash")).unwrap();
        fs::write(src.join(".keepnet-partial-abc"), b"p").unwrap();
        set_mtime(&src.join("top.txt"), 1_500_000_000);
        // Folders need the write helper's backup semantics on Windows.
        set_folder_mtime(&src.join("sub/deep"), 1_400_000_000);
        set_folder_mtime(&src.join("sub"), 1_400_000_100);
        // A read-only folder is filled before it is locked.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(src.join("sub/deep"), fs::Permissions::from_mode(0o555)).unwrap();
        }

        let work = Work::new();
        let r = transfer(
            &ctx,
            TransferOp::Copy,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &work,
        );
        let entry = done(r);
        let dst = a.root.join("b/proj");
        assert_eq!(entry.kind, keepnet_proto::EntryKind::Dir);
        assert_eq!(fs::read(dst.join("top.txt")).unwrap(), b"top");
        assert_eq!(fs::read(dst.join("sub/deep/x.sh")).unwrap(), b"#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dst.join("sub/deep/x.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
            // Links stay links and are never followed.
            assert_eq!(
                fs::read_link(dst.join("link")).unwrap(),
                PathBuf::from("top.txt")
            );
            assert!(
                fs::symlink_metadata(dst.join("link"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(
                fs::read_link(dst.join("dangling")).unwrap(),
                PathBuf::from("/nowhere/at/all")
            );
        }
        assert!(!dst.join(".keepnet-trash").exists());
        assert!(!dst.join(".keepnet-partial-abc").exists());
        // Times, files and folders (folders after their contents).
        assert_eq!(mtime_secs(&dst.join("top.txt")), 1_500_000_000);
        assert_eq!(mtime_secs(&dst.join("sub/deep")), 1_400_000_000);
        assert_eq!(mtime_secs(&dst.join("sub")), 1_400_000_100);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dst.join("sub/deep"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o555
            );
        }
        assert_eq!(work.bytes_total(), Some(3 + 10));
        assert_eq!(work.bytes_done(), 3 + 10);
        no_partials(&a.root.join("b"));

        // Let the temp dir clean up.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(src.join("sub/deep"), fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(dst.join("sub/deep"), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_source_is_copied_as_a_link() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        fs::write(a.root.join("a/real"), b"r").unwrap();
        let link = a.root.join("a/l");
        std::os::unix::fs::symlink("real", &link).unwrap();
        let entry = done(go(
            &ctx,
            TransferOp::Copy,
            &link,
            &a.root.join("b"),
            ConflictMode::Ask,
        ));
        assert!(entry.is_symlink);
        assert_eq!(
            fs::read_link(a.root.join("b/l")).unwrap(),
            PathBuf::from("real")
        );
    }

    #[test]
    fn a_failing_clone_falls_back_to_a_plain_copy() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/big.bin");
        fs::write(&src, vec![1u8; 3 * 1024 * 1024 + 17]).unwrap();
        let work = Work::new();
        let r = transfer_with(
            &ctx,
            TransferOp::Copy,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &work,
            failing_clone,
        );
        done(r);
        assert_eq!(
            fs::read(a.root.join("b/big.bin")).unwrap(),
            vec![1u8; 3 * 1024 * 1024 + 17]
        );
        assert_eq!(work.bytes_done(), 3 * 1024 * 1024 + 17);
    }

    static CLONE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn counting_clone(src: &Path, dst: &Path) -> io::Result<()> {
        CLONE_CALLS.fetch_add(1, Ordering::SeqCst);
        fs::copy(src, dst).map(|_| ())
    }

    #[test]
    fn the_clone_is_tried_first() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/f");
        fs::write(&src, b"clone me").unwrap();
        done(transfer_with(
            &ctx,
            TransferOp::Copy,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &Work::new(),
            counting_clone,
        ));
        assert_eq!(CLONE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(fs::read(a.root.join("b/f")).unwrap(), b"clone me");
    }

    #[test]
    fn the_real_clone_works_on_any_filesystem() {
        // Whether this filesystem can reflink or not, the result is the same.
        let a = area();
        let src = a.root.join("a/f");
        fs::write(&src, b"same").unwrap();
        let dst = a.root.join("b/f");
        match clone_file(&src, &dst) {
            Ok(()) => assert_eq!(fs::read(&dst).unwrap(), b"same"),
            Err(_) => assert!(!dst.exists(), "a failed clone must leave nothing"),
        }
    }

    #[test]
    fn conflict_modes_on_copy() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/doc.txt");
        let existing = a.root.join("b/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&existing, b"old").unwrap();
        let dir = a.root.join("b");

        match go(&ctx, TransferOp::Copy, &src, &dir, ConflictMode::Ask).unwrap() {
            WriteResponse::Conflict { existing } => {
                assert_eq!(existing.path, w(&a.root.join("b/doc.txt")))
            }
            other => panic!("{other:?}"),
        }
        match go(&ctx, TransferOp::Copy, &src, &dir, ConflictMode::Skip).unwrap() {
            WriteResponse::Skipped { existing } => assert_eq!(existing.size, 3),
            other => panic!("{other:?}"),
        }
        assert_eq!(fs::read(&existing).unwrap(), b"old");

        let both = done(go(
            &ctx,
            TransferOp::Copy,
            &src,
            &dir,
            ConflictMode::KeepBoth,
        ));
        assert_eq!(both.name, "doc (1).txt");
        assert_eq!(fs::read(dir.join("doc (1).txt")).unwrap(), b"new");
        let both = done(go(
            &ctx,
            TransferOp::Copy,
            &src,
            &dir,
            ConflictMode::KeepBoth,
        ));
        assert_eq!(both.name, "doc (2).txt");

        let replaced = done(go(
            &ctx,
            TransferOp::Copy,
            &src,
            &dir,
            ConflictMode::Replace,
        ));
        assert_eq!(replaced.name, "doc.txt");
        assert_eq!(fs::read(&existing).unwrap(), b"new");
        // The old file went to the trash, not into the void.
        let (items, _) = trash::list(&ctx, &Work::new()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].original_path, w(&existing));
        no_partials(&dir);
    }

    #[test]
    fn replace_without_a_trash_is_refused_and_changes_nothing() {
        let a = area();
        let mut ctx = ctx_for(&a, &[]);
        ctx.trash.roots.clear();
        let src = a.root.join("a/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(a.root.join("b/doc.txt"), b"old").unwrap();
        let err = go(
            &ctx,
            TransferOp::Copy,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::CannotTrash);
        assert_eq!(fs::read(a.root.join("b/doc.txt")).unwrap(), b"old");
        no_partials(&a.root.join("b"));
    }

    #[test]
    fn copy_into_the_same_folder() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/note.md");
        fs::write(&src, b"n").unwrap();
        let dir = a.root.join("a");
        assert!(matches!(
            go(&ctx, TransferOp::Copy, &src, &dir, ConflictMode::Ask).unwrap(),
            WriteResponse::Conflict { .. }
        ));
        assert!(matches!(
            go(&ctx, TransferOp::Copy, &src, &dir, ConflictMode::Skip).unwrap(),
            WriteResponse::Skipped { .. }
        ));
        let dup = done(go(
            &ctx,
            TransferOp::Copy,
            &src,
            &dir,
            ConflictMode::KeepBoth,
        ));
        assert_eq!(dup.name, "note (1).md");
        let err = go(&ctx, TransferOp::Copy, &src, &dir, ConflictMode::Replace).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert!(err.message.contains("itself"), "{}", err.message);
        assert_eq!(fs::read(&src).unwrap(), b"n");
        // Nothing went to the trash.
        assert!(trash::list(&ctx, &Work::new()).unwrap().0.is_empty());
    }

    #[test]
    fn moves_within_a_filesystem_by_renaming() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/m.txt");
        fs::write(&src, b"m").unwrap();
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&src).unwrap().ino()
        };
        let work = Work::new();
        let r = transfer(
            &ctx,
            TransferOp::Move,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &work,
        );
        let entry = done(r);
        assert_eq!(entry.path, w(&a.root.join("b/m.txt")));
        assert!(!src.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(a.root.join("b/m.txt")).unwrap().ino(), ino);
        }
        // A rename copies no bytes.
        assert_eq!(work.bytes_done(), 0);
    }

    #[test]
    fn move_conflicts_leave_the_source_alone() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/m.txt");
        fs::write(&src, b"m").unwrap();
        fs::write(a.root.join("b/m.txt"), b"other").unwrap();
        let dir = a.root.join("b");
        assert!(matches!(
            go(&ctx, TransferOp::Move, &src, &dir, ConflictMode::Ask).unwrap(),
            WriteResponse::Conflict { .. }
        ));
        assert!(matches!(
            go(&ctx, TransferOp::Move, &src, &dir, ConflictMode::Skip).unwrap(),
            WriteResponse::Skipped { .. }
        ));
        assert!(src.exists());
        let kept = done(go(
            &ctx,
            TransferOp::Move,
            &src,
            &dir,
            ConflictMode::KeepBoth,
        ));
        assert_eq!(kept.name, "m (1).txt");
        assert!(!src.exists());
        assert_eq!(fs::read(a.root.join("b/m.txt")).unwrap(), b"other");
    }

    #[test]
    fn moving_onto_its_own_place_is_a_no_op() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/stay.txt");
        fs::write(&src, b"s").unwrap();
        for mode in [
            ConflictMode::Ask,
            ConflictMode::Replace,
            ConflictMode::KeepBoth,
        ] {
            let entry = done(go(&ctx, TransferOp::Move, &src, &a.root.join("a"), mode));
            assert_eq!(entry.path, w(&src));
            assert_eq!(fs::read(&src).unwrap(), b"s");
        }
        assert_eq!(fs::read_dir(a.root.join("a")).unwrap().count(), 1);
    }

    #[test]
    fn a_folder_can_not_go_into_itself() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/tree");
        fs::create_dir_all(src.join("inner/deeper")).unwrap();
        fs::write(src.join("f"), b"f").unwrap();
        for op in [TransferOp::Move, TransferOp::Copy] {
            for dest in [src.clone(), src.join("inner"), src.join("inner/deeper")] {
                let err = go(&ctx, op, &src, &dest, ConflictMode::KeepBoth).unwrap_err();
                assert_eq!(err.code, ErrorCode::InvalidRequest, "{op:?} into {dest:?}");
            }
        }
        assert!(src.join("f").exists());
        assert!(!src.join("inner/tree").exists());
        assert!(!src.join("tree").exists());
        // A sibling whose name merely starts the same is fine.
        let sib = a.root.join("a/tree2");
        fs::create_dir(&sib).unwrap();
        done(go(&ctx, TransferOp::Copy, &src, &sib, ConflictMode::Ask));
    }

    #[test]
    fn read_only_destinations_and_move_sources_are_refused() {
        let a = area();
        let ro_dir = a.root.join("b");
        let ro_src = a.root.join("a/ro.txt");
        fs::write(&ro_src, b"r").unwrap();
        let ctx = ctx_for(&a, &[w(&ro_dir), w(&ro_src)]);
        // Copy into a read-only folder.
        let free = a.root.join("a/free.txt");
        fs::write(&free, b"f").unwrap();
        assert_eq!(
            go(&ctx, TransferOp::Copy, &free, &ro_dir, ConflictMode::Ask)
                .unwrap_err()
                .code,
            ErrorCode::ReadOnlyPath
        );
        // Moving a read-only source away is refused, copying it is fine.
        assert_eq!(
            go(
                &ctx,
                TransferOp::Move,
                &ro_src,
                &a.root.join("a/sub_missing"),
                ConflictMode::Ask
            )
            .unwrap_err()
            .code,
            ErrorCode::ReadOnlyPath
        );
        fs::create_dir(a.root.join("a/ok")).unwrap();
        assert_eq!(
            go(
                &ctx,
                TransferOp::Move,
                &ro_src,
                &a.root.join("a/ok"),
                ConflictMode::Ask
            )
            .unwrap_err()
            .code,
            ErrorCode::ReadOnlyPath
        );
        done(go(
            &ctx,
            TransferOp::Copy,
            &ro_src,
            &a.root.join("a/ok"),
            ConflictMode::Ask,
        ));
        assert!(ro_src.exists());
    }

    #[test]
    fn internal_and_missing_sources_are_refused() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        fs::create_dir(a.root.join(".keepnet-trash")).unwrap();
        for src in [a.root.join(".keepnet-trash"), a.root.join("a/missing")] {
            assert!(
                go(
                    &ctx,
                    TransferOp::Copy,
                    &src,
                    &a.root.join("b"),
                    ConflictMode::Ask
                )
                .is_err()
            );
        }
        let err = transfer(
            &ctx,
            TransferOp::Copy,
            "/",
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &Work::new(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        let err = go(
            &ctx,
            TransferOp::Copy,
            &a.root.join("a"),
            &a.root.join("missing"),
            ConflictMode::Ask,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    static CANCELLER: Mutex<Option<Work>> = Mutex::new(None);
    static CANCEL_AFTER: OnceLock<usize> = OnceLock::new();
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    fn cancelling_clone(src: &Path, dst: &Path) -> io::Result<()> {
        let n = SEEN.fetch_add(1, Ordering::SeqCst) + 1;
        if n == *CANCEL_AFTER.get_or_init(|| 3)
            && let Some(w) = CANCELLER.lock().unwrap().as_ref()
        {
            w.cancel();
        }
        fs::copy(src, dst).map(|_| ())
    }

    #[test]
    fn cancelling_leaves_no_partial() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/many");
        fs::create_dir_all(src.join("d")).unwrap();
        for n in 0..8 {
            fs::write(src.join("d").join(format!("f{n}")), vec![n as u8; 1000]).unwrap();
        }
        let work = Work::new();
        *CANCELLER.lock().unwrap() = Some(work.clone());
        let err = transfer_with(
            &ctx,
            TransferOp::Copy,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &work,
            cancelling_clone,
        )
        .unwrap_err();
        *CANCELLER.lock().unwrap() = None;
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert_eq!(fs::read_dir(a.root.join("b")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(src.join("d")).unwrap().count(), 8);

        // Cancelled before it starts: nothing happens at all.
        let work = Work::new();
        work.cancel();
        let err = transfer(
            &ctx,
            TransferOp::Move,
            &w(&src),
            &w(&a.root.join("b")),
            ConflictMode::Ask,
            &work,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(src.exists());
    }

    /// A different filesystem than the temp dir's, if this machine has one
    /// we can write to (`/dev/shm` usually is).
    #[cfg(unix)]
    fn other_fs_dir(like: &Path) -> Option<tempfile::TempDir> {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir_in("/dev/shm").ok()?;
        (fs::metadata(dir.path()).ok()?.dev() != fs::metadata(like).ok()?.dev()).then_some(dir)
    }

    #[cfg(unix)]
    #[test]
    fn moves_across_filesystems_by_copying() {
        let a = area();
        let Some(other) = other_fs_dir(&a.root) else {
            eprintln!("skipped: no second filesystem to write to");
            return;
        };
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/tree");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/f"), b"across").unwrap();
        set_mtime(&src.join("sub/f"), 1_300_000_000);
        let dest = fs::canonicalize(other.path()).unwrap();

        let work = Work::new();
        let entry = done(transfer(
            &ctx,
            TransferOp::Move,
            &w(&src),
            &w(&dest),
            ConflictMode::Ask,
            &work,
        ));
        assert_eq!(entry.path, w(&dest.join("tree")));
        assert!(!src.exists(), "the source is removed after the copy");
        assert_eq!(fs::read(dest.join("tree/sub/f")).unwrap(), b"across");
        assert_eq!(mtime_secs(&dest.join("tree/sub/f")), 1_300_000_000);
        assert_eq!(work.bytes_done(), 6);
        no_partials(&dest);

        // A conflict across filesystems leaves the source in place.
        let again = a.root.join("a/tree");
        fs::create_dir(&again).unwrap();
        assert!(matches!(
            transfer(
                &ctx,
                TransferOp::Move,
                &w(&again),
                &w(&dest),
                ConflictMode::Ask,
                &Work::new()
            )
            .unwrap(),
            WriteResponse::Conflict { .. }
        ));
        assert!(again.exists());
        let kept = done(transfer(
            &ctx,
            TransferOp::Move,
            &w(&again),
            &w(&dest),
            ConflictMode::KeepBoth,
            &Work::new(),
        ));
        assert_eq!(kept.name, "tree (1)");
        assert!(!again.exists());
    }

    #[cfg(unix)]
    fn mkfifo(p: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[cfg(unix)]
    fn is_root() -> bool {
        // SAFETY: no arguments, no side effects.
        unsafe { libc::geteuid() == 0 }
    }

    /// A context whose trash may sit in any of `roots`.
    #[cfg(unix)]
    fn ctx_roots(roots: Vec<PathBuf>) -> WriteCtx {
        WriteCtx {
            guard: WriteGuard::new(&[]).unwrap(),
            trash: TrashConfig {
                roots,
                home: None,
                roots_only: true,
            },
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Default::default(),
        }
    }

    // Windows has no mode bits that make a file unreadable to its owner.
    #[cfg(unix)]
    #[test]
    fn replace_keeps_the_old_item_when_the_copy_fails() {
        if is_root() {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/tree");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("ok.txt"), b"ok").unwrap();
        fs::write(src.join("locked.txt"), b"secret").unwrap();
        fs::set_permissions(src.join("locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let existing = a.root.join("b/tree");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("old.txt"), b"old").unwrap();

        let r = go(
            &ctx,
            TransferOp::Copy,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        );
        fs::set_permissions(src.join("locked.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(r.is_err());
        // The old folder is exactly where it was, nothing was trashed.
        assert_eq!(fs::read(existing.join("old.txt")).unwrap(), b"old");
        assert!(trash::list(&ctx, &Work::new()).unwrap().0.is_empty());
        assert!(!a.root.join(".keepnet-trash").exists());
        no_partials(&a.root.join("b"));
    }

    #[test]
    fn a_move_with_replace_trashes_the_old_item_and_brings_the_new_one() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/doc.txt");
        let existing = a.root.join("b/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&existing, b"old").unwrap();
        let e = done(go(
            &ctx,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        ));
        assert_eq!(e.name, "doc.txt");
        assert!(!src.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"new");
        let (items, _) = trash::list(&ctx, &Work::new()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].original_path, w(&existing));
        // A move that can't trash keeps both items.
        fs::write(&src, b"newer").unwrap();
        let mut no_trash = ctx_for(&a, &[]);
        no_trash.trash.roots.clear();
        let err = go(
            &no_trash,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::CannotTrash);
        assert_eq!(fs::read(&src).unwrap(), b"newer");
        assert_eq!(fs::read(&existing).unwrap(), b"new");
        no_partials(&a.root.join("b"));
    }

    #[cfg(unix)]
    #[test]
    fn a_move_with_replace_that_cannot_take_the_source_trashes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/doc.txt");
        let existing = a.root.join("b/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&existing, b"old").unwrap();
        // The source's folder can't be changed, so the source can't be moved out of it.
        let folder = a.root.join("a");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::File::create(folder.join("probe")).is_ok() {
            // Running as root: permissions don't stop anything.
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let result = go(
            &ctx,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        );
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result.unwrap_err().code, ErrorCode::PermissionDenied);
        assert_eq!(fs::read(&src).unwrap(), b"new");
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        assert!(trash::list(&ctx, &Work::new()).unwrap().0.is_empty());
        no_partials(&a.root.join("b"));
    }

    /// A context whose journal is saved in a file, so what a crash would
    /// leave behind can be read back.
    fn ctx_journaled(a: &Area, no_trash: bool) -> (WriteCtx, PathBuf) {
        let file = a.root.join("state/partials.journal");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut ctx = ctx_for(a, &[]);
        if no_trash {
            ctx.trash.roots.clear();
        }
        ctx.partials = Arc::new(PartialJournal::open(&file, GRACE));
        (ctx, file)
    }

    /// The journal's lines: (op, kind) pairs.
    fn journal_ops(file: &Path) -> Vec<(String, String)> {
        fs::read_to_string(file)
            .unwrap()
            .lines()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                let get = |k: &str| v[k].as_str().unwrap_or("").to_string();
                (get("op"), get("kind"))
            })
            .collect()
    }

    #[test]
    fn a_move_with_replace_journals_the_staged_item_and_forgets_it() {
        let a = area();
        let (ctx, file) = ctx_journaled(&a, false);
        let src = a.root.join("a/doc.txt");
        let existing = a.root.join("b/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&existing, b"old").unwrap();
        done(go(
            &ctx,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        ));
        assert_eq!(fs::read(&existing).unwrap(), b"new");
        assert!(ctx.partials.is_empty());
        // Written down before the rename, taken out again afterwards.
        assert_eq!(
            journal_ops(&file),
            vec![("add".into(), "held".into()), ("del".into(), "".into())]
        );
        assert!(PartialJournal::open(&file, GRACE).is_empty());

        // A folder.
        let tree = a.root.join("a/tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("f"), b"1").unwrap();
        fs::create_dir(a.root.join("b/tree")).unwrap();
        done(go(
            &ctx,
            TransferOp::Move,
            &tree,
            &a.root.join("b"),
            ConflictMode::Replace,
        ));
        assert!(ctx.partials.is_empty());
        no_partials(&a.root.join("b"));
    }

    #[test]
    fn a_failed_move_with_replace_leaves_no_journal_entry() {
        let a = area();
        // The old item can't be trashed: the source is put back.
        let (ctx, file) = ctx_journaled(&a, true);
        let src = a.root.join("a/doc.txt");
        let existing = a.root.join("b/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&existing, b"old").unwrap();
        let err = go(
            &ctx,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::CannotTrash);
        assert_eq!(fs::read(&src).unwrap(), b"new");
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        assert!(ctx.partials.is_empty());
        assert_eq!(
            journal_ops(&file),
            vec![("add".into(), "held".into()), ("del".into(), "".into())]
        );
        no_partials(&a.root.join("b"));
    }

    /// The source can't be renamed at all: it never moved, and the journal
    /// entry made for it is taken back. (Windows has no folder mode that
    /// forbids renaming what is inside.)
    #[cfg(unix)]
    #[test]
    fn a_move_with_replace_whose_source_cannot_be_renamed_leaves_no_journal_entry() {
        use std::os::unix::fs::PermissionsExt;
        let a = area();
        let src = a.root.join("a/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(a.root.join("b/doc.txt"), b"old").unwrap();
        let (ctx, file) = ctx_journaled(&a, false);
        let folder = a.root.join("a");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::File::create(folder.join("probe")).is_ok() {
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let result = go(
            &ctx,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        );
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result.unwrap_err().code, ErrorCode::PermissionDenied);
        assert_eq!(fs::read(&src).unwrap(), b"new");
        assert!(ctx.partials.is_empty());
        assert!(PartialJournal::open(&file, GRACE).is_empty());
    }

    #[test]
    fn a_move_with_replace_copies_when_the_journal_cannot_be_written() {
        #[cfg(unix)]
        if is_root() {
            return;
        }
        let a = area();
        let (ctx, file) = ctx_journaled(&a, false);
        // Nothing can be appended to the journal from now on.
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms).unwrap();
        ctx.partials.break_writer_for_tests();
        let src = a.root.join("a/doc.txt");
        let existing = a.root.join("b/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&existing, b"old").unwrap();
        done(go(
            &ctx,
            TransferOp::Move,
            &src,
            &a.root.join("b"),
            ConflictMode::Replace,
        ));
        // The same result by the copy path, which never hides the source.
        assert!(!src.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"new");
        assert_eq!(trash::list(&ctx, &Work::new()).unwrap().0.len(), 1);
        no_partials(&a.root.join("b"));
    }

    #[cfg(unix)]
    #[test]
    fn a_move_across_filesystems_with_replace_trashes_only_after_the_copy() {
        let a = area();
        let Some(other) = other_fs_dir(&a.root) else {
            eprintln!("skipped: no second filesystem to write to");
            return;
        };
        let dest = fs::canonicalize(other.path()).unwrap();
        let ctx = ctx_roots(vec![a.root.clone(), dest.clone()]);
        let src = a.root.join("a/doc.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(dest.join("doc.txt"), b"old").unwrap();
        let e = done(go(
            &ctx,
            TransferOp::Move,
            &src,
            &dest,
            ConflictMode::Replace,
        ));
        assert_eq!(e.path, w(&dest.join("doc.txt")));
        assert!(!src.exists());
        assert_eq!(fs::read(dest.join("doc.txt")).unwrap(), b"new");
        let (items, _) = trash::list(&ctx, &Work::new()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].original_path, w(&dest.join("doc.txt")));
        no_partials(&dest);
    }

    #[cfg(unix)]
    #[test]
    fn a_move_across_filesystems_refuses_trees_the_copy_would_leave_pieces_of() {
        let a = area();
        let Some(other) = other_fs_dir(&a.root) else {
            eprintln!("skipped: no second filesystem to write to");
            return;
        };
        let dest = fs::canonicalize(other.path()).unwrap();
        let ctx = ctx_for(&a, &[]);

        // A FIFO in the tree.
        let with_fifo = a.root.join("a/with-fifo");
        fs::create_dir(&with_fifo).unwrap();
        fs::write(with_fifo.join("f.txt"), b"data").unwrap();
        mkfifo(&with_fifo.join("pipe"));
        let err = go(&ctx, TransferOp::Move, &with_fifo, &dest, ConflictMode::Ask).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert!(
            err.message
                .contains("special files or Keepnet's own folders"),
            "{}",
            err.message
        );
        assert!(err.message.contains(&w(&with_fifo)), "{}", err.message);
        // The source is untouched and nothing reached the other drive.
        assert_eq!(fs::read(with_fifo.join("f.txt")).unwrap(), b"data");
        assert!(with_fifo.join("pipe").exists());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);

        // Keepnet's own folders count too.
        let with_trash = a.root.join("a/with-trash");
        fs::create_dir_all(with_trash.join("deep/.keepnet-trash")).unwrap();
        let err = go(
            &ctx,
            TransferOp::Move,
            &with_trash,
            &dest,
            ConflictMode::Ask,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert!(with_trash.join("deep/.keepnet-trash").is_dir());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);

        // A plain copy still skips them and leaves the source whole.
        let copied = done(go(
            &ctx,
            TransferOp::Copy,
            &with_fifo,
            &dest,
            ConflictMode::Ask,
        ));
        assert_eq!(copied.name, "with-fifo");
        assert_eq!(fs::read(dest.join("with-fifo/f.txt")).unwrap(), b"data");
        assert!(!dest.join("with-fifo/pipe").exists());
        assert!(with_fifo.join("pipe").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_durable_move_keeps_permissions_and_times_of_read_only_files() {
        use std::os::unix::fs::PermissionsExt;
        let a = area();
        let Some(other) = other_fs_dir(&a.root) else {
            eprintln!("skipped: no second filesystem to write to");
            return;
        };
        let dest = fs::canonicalize(other.path()).unwrap();
        let ctx = ctx_for(&a, &[]);
        let src = a.root.join("a/ro-tree");
        fs::create_dir_all(src.join("locked")).unwrap();
        fs::write(src.join("locked/f.txt"), b"fixed").unwrap();
        set_mtime(&src.join("locked/f.txt"), 1_200_000_000);
        fs::set_permissions(src.join("locked/f.txt"), fs::Permissions::from_mode(0o444)).unwrap();
        done(go(&ctx, TransferOp::Move, &src, &dest, ConflictMode::Ask));
        let moved = dest.join("ro-tree");
        let f = moved.join("locked/f.txt");
        assert_eq!(fs::read(&f).unwrap(), b"fixed");
        assert_eq!(mtime_secs(&f), 1_200_000_000);
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert!(!src.exists());
    }

    #[test]
    fn numbered_names_after_a_lost_race_go_through_the_guard() {
        let a = area();
        let b = a.root.join("b");
        let blocked = b.join("doc (1).txt");
        let ctx = ctx_for(&a, &[w(&blocked)]);
        let src = a.root.join("a/doc.txt");
        fs::write(&src, b"x").unwrap();
        let checked = Checked {
            wire: w(&src),
            native: src.clone(),
        };
        let meta = fs::symlink_metadata(&src).unwrap();
        let (b_wire, work) = (w(&b), Work::new());
        let job = Job {
            ctx: &ctx,
            src: &checked,
            src_meta: &meta,
            name: "doc.txt",
            dest_parent: &b,
            dest_dir_wire: &b_wire,
            mode: ConflictMode::KeepBoth,
            is_dir: false,
            replacing: None,
            work: &work,
            clone: clone_file,
        };
        // "doc (1).txt" is read-only: the race gives up instead of using it.
        let err = race(&job, &b.join("doc.txt"), |_| {
            panic!("a guarded name was tried")
        })
        .map(|_| ())
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ReadOnlyPath);
        // Free names are tried in order, taken ones skipped.
        let ctx = ctx_for(&a, &[]);
        let job = Job { ctx: &ctx, ..job };
        let tried = std::cell::RefCell::new(Vec::new());
        let placed = race(&job, &b.join("doc.txt"), |to| {
            tried.borrow_mut().push(to.to_path_buf());
            if tried.borrow().len() == 1 {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            } else {
                Ok(())
            }
        })
        .unwrap();
        match placed {
            Placed::Done { native, .. } => assert_eq!(native, b.join("doc (2).txt")),
            Placed::Conflict(_) => panic!("expected a name"),
        }
    }
}
