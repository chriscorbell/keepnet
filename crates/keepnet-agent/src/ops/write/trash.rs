//! Trash, list, restore and purge (owner: A2).
//!
//! The trash lives on the node, next to the data, so renaming an item into
//! it is instant and survives losing the hub's database:
//!
//! ```text
//! <volume root | home | trash root>/.keepnet-trash/<entry id>/
//!     keepnet-trash.json      TrashMeta (written and fsynced first)
//!     <original name>         the item itself
//! ```
//!
//! The entry id is `<deleted_at_ms>-<8 lowercase hex>`. An entry folder whose
//! item is missing (a crash between the two steps) is garbage: it never
//! shows up in the list, and purge, empty and the automatic purge clean it.

use super::copy::{ioe, move_by_copy};
use super::guard::{self, Checked};
use super::{Work, WriteCtx, conflict, fsutil};
use crate::ops::io_error;
use crate::paths::{self, Flavor};
use keepnet_proto::agent::write::{TRASH_META_FILE, TrashMeta};
use keepnet_proto::api::{ConflictMode, TrashItem};
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileCategory, FileEntry, names, path};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Where trash folders may go, besides each volume's root.
#[derive(Debug, Clone, Default)]
pub struct TrashConfig {
    /// `trash_roots` from the agent config (native paths): a
    /// `.keepnet-trash` folder inside the first one on the item's
    /// filesystem is preferred over the volume root and the home folder.
    pub roots: Vec<PathBuf>,
    /// The agent user's home folder.
    pub home: Option<PathBuf>,
    /// Only `roots`: never a volume root or the home folder (tests, dev).
    pub roots_only: bool,
}

/// Largest `keepnet-trash.json` read (they are a few hundred bytes).
const MAX_META_BYTES: u64 = 64 * 1024;

/// Moves the item at `path` to the trash on its filesystem (blocking).
pub fn trash(ctx: &WriteCtx, path: &str, work: &Work) -> Result<TrashItem, ErrorBody> {
    let target = ctx.guard.check(path)?;
    trash_checked(ctx, &target, work)
}

/// [`trash`] for a path that already passed the guard.
pub fn trash_checked(
    ctx: &WriteCtx,
    target: &Checked,
    work: &Work,
) -> Result<TrashItem, ErrorBody> {
    work.check()?;
    let native = &target.native;
    let entry = fsutil::entry_for(native, &target.wire)?;
    let os_name = native
        .file_name()
        .ok_or_else(|| invalid("the root can't be moved to the trash"))?
        .to_os_string();
    let trash_dir = locate(ctx, native, &target.wire)?;
    let trash_wire = wire_of(&trash_dir)?;

    // The entry folder, with a fresh id.
    let (deleted_at_ms, entry_dir) = {
        let mut made = None;
        for _ in 0..8 {
            let now = now_ms();
            let id = format!("{now}-{:08x}", rand::random::<u32>());
            let dir = trash_dir.join(&id);
            match fs::create_dir(&dir) {
                Ok(()) => {
                    made = Some((now, dir));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ioe(&e, &dir)),
            }
        }
        made.ok_or_else(|| ErrorBody::new(ErrorCode::Io, "couldn't pick a name in the trash"))?
    };

    let meta = TrashMeta {
        version: 1,
        original_path: target.wire.clone(),
        name: entry.name.clone(),
        deleted_at_ms,
        kind: entry.kind,
        size: entry.size,
    };
    let finish = || -> Result<(), ErrorBody> {
        write_meta(&entry_dir, &meta)?;
        match fsutil::rename_noreplace(native, &entry_dir.join(&os_name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => Err(cannot_trash(&target.wire)),
            Err(e) => Err(io_error(&e, &target.wire)),
        }
    };
    if let Err(e) = finish() {
        let _ = fsutil::remove_tree(&entry_dir, &Work::new());
        return Err(e);
    }
    let _ = fsutil::sync_dir(&entry_dir);
    let _ = fsutil::sync_dir(&trash_dir);
    if let Some(parent) = native.parent() {
        let _ = fsutil::sync_dir(parent);
    }

    Ok(TrashItem {
        id: wire_of(&entry_dir)?,
        name: meta.name.clone(),
        original_path: meta.original_path,
        deleted_at_ms,
        kind: meta.kind,
        category: FileCategory::from_name(&meta.name, meta.kind),
        size: meta.size,
        trash_dir: trash_wire,
    })
}

/// Every trashed item (newest first) and the trash folders that couldn't be read.
pub fn list(ctx: &WriteCtx, work: &Work) -> Result<(Vec<TrashItem>, Vec<String>), ErrorBody> {
    let mut items = Vec::new();
    let mut unreadable = Vec::new();
    for dir in trash_dirs(ctx) {
        work.check()?;
        match scan(&dir) {
            Ok(entries) => {
                for e in entries {
                    if let Some(item) = e.into_item(&dir) {
                        items.push(item);
                    }
                }
            }
            Err(err) => {
                let shown = wire_of(&dir).unwrap_or_else(|_| dir.display().to_string());
                unreadable.push(format!("{shown}: {err}"));
            }
        }
    }
    items.sort_by(|a, b| {
        b.deleted_at_ms
            .cmp(&a.deleted_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok((items, unreadable))
}

/// Puts a trashed item back; returns the restored entry.
pub fn restore(ctx: &WriteCtx, id: &str, work: &Work) -> Result<FileEntry, ErrorBody> {
    let entry_dir = entry_folder(ctx, id)?;
    let meta = read_meta(&entry_dir)
        .ok_or_else(|| ErrorBody::new(ErrorCode::NotFound, format!("not in the trash: {id}")))?;
    if !valid_item_name(&meta.name) {
        return Err(invalid("the trash entry names an unusable item"));
    }
    let item = entry_dir.join(&meta.name);
    if fs::symlink_metadata(&item).is_err() {
        return Err(ErrorBody::new(
            ErrorCode::NotFound,
            format!("the trashed item is gone: {id}"),
        ));
    }

    let original = ctx.guard.check(&meta.original_path)?;
    let parent = original
        .native
        .parent()
        .ok_or_else(|| invalid("the original path has no folder"))?;
    // Missing parent folders come back too (their names are checked: they
    // come from a record on disk). The restored item keeps its own name.
    for missing in guard::missing_parents(&original) {
        guard::validate_new_name(&missing)?;
    }
    fs::create_dir_all(parent).map_err(|e| ioe(&e, parent))?;

    let is_dir = meta.kind == EntryKind::Dir;
    let (mut wire, mut native) =
        match conflict::resolve(ctx, &original, ConflictMode::KeepBoth, is_dir, work)? {
            conflict::Target::Free { wire, native } => (wire, native),
            _ => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    "no free name to restore to",
                ));
            }
        };

    let mut n = 0u32;
    loop {
        work.check()?;
        let placed = match fsutil::rename_noreplace(&item, &native) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                move_by_copy(ctx, &item, &native, work)?
            }
            Err(e) => return Err(ioe(&e, &item)),
        };
        if placed {
            break;
        }
        // Taken since we looked: next numbered name.
        n += 1;
        if n > 10_000 {
            return Err(ErrorBody::new(
                ErrorCode::Conflict,
                "no free name to restore to",
            ));
        }
        let checked = numbered_target(ctx, &original.wire, &meta.name, n, is_dir)?;
        native = checked.native;
        wire = checked.wire;
    }
    let _ = fsutil::sync_dir(parent);
    // The item is back; drop the entry folder even if cancelled meanwhile.
    let _ = fsutil::remove_tree(&entry_dir, &Work::new());
    if let Some(trash_dir) = entry_dir.parent() {
        let _ = fsutil::sync_dir(trash_dir);
    }
    fsutil::entry_for(&native, &wire)
}

/// The `n`th "keep both" name next to `original_wire`. Like any other path
/// it goes through the guard.
fn numbered_target(
    ctx: &WriteCtx,
    original_wire: &str,
    name: &str,
    n: u32,
    is_dir: bool,
) -> Result<Checked, ErrorBody> {
    let numbered = names::numbered_name(name, n, is_dir);
    ctx.guard.check(&path::join(
        path::parent(original_wire).unwrap_or("/"),
        &numbered,
    ))
}

/// Deletes one trashed item permanently.
pub fn purge(ctx: &WriteCtx, id: &str, work: &Work) -> Result<(), ErrorBody> {
    let entry_dir = entry_folder(ctx, id)?;
    fsutil::remove_tree(&entry_dir, work).map_err(|e| ioe(&e, &entry_dir))?;
    if let Some(trash_dir) = entry_dir.parent() {
        let _ = fsutil::sync_dir(trash_dir);
    }
    Ok(())
}

/// Deletes every item trashed before `older_than_ms`; returns how many.
/// Garbage entries (no readable record or no item) older than that go too
/// but aren't counted.
pub fn purge_expired(ctx: &WriteCtx, older_than_ms: i64, work: &Work) -> Result<u64, ErrorBody> {
    purge_where(ctx, work, |e| {
        e.deleted_at_ms().is_some_and(|t| t < older_than_ms)
    })
}

/// Deletes everything in every trash folder; returns how many items.
pub fn empty(ctx: &WriteCtx, work: &Work) -> Result<u64, ErrorBody> {
    purge_where(ctx, work, |_| true)
}

/// An entry folder without its item is debris from a crash, or an item being
/// trashed right now (the folder is made first). Debris younger than this is
/// left alone, so an empty can't delete an item that is just being moved in.
const GARBAGE_GRACE_MS: i64 = 60_000;

/// Deletes the entries `pick` chooses, in every trash folder that isn't
/// read-only by the agent's config. Returns how many items went. When some
/// entries couldn't be deleted, the failures are logged and the count of
/// those that were is returned; when none could be, the first failure is the
/// error (so a purge never reports success for nothing).
fn purge_where(
    ctx: &WriteCtx,
    work: &Work,
    pick: impl Fn(&Scanned) -> bool,
) -> Result<u64, ErrorBody> {
    let now = now_ms();
    let mut count = 0u64;
    let mut failures = 0u64;
    let mut first_err = None;
    for dir in trash_dirs(ctx) {
        // A trash folder inside a read-only path stays as it is.
        if ctx.guard.is_read_only_native(&dir) {
            continue;
        }
        let Ok(entries) = scan(&dir) else { continue };
        for e in entries {
            work.check()?;
            if !pick(&e) {
                continue;
            }
            if !e.is_item() && now.saturating_sub(e.deleted_at_ms().unwrap_or(0)) < GARBAGE_GRACE_MS
            {
                continue;
            }
            match fsutil::remove_tree(&e.dir, work) {
                Ok(()) => {
                    if e.is_item() {
                        count += 1;
                    }
                }
                Err(err) => {
                    work.check()?;
                    failures += 1;
                    tracing::warn!("couldn't purge {}: {err}", e.dir.display());
                    first_err.get_or_insert_with(|| ioe(&err, &e.dir));
                }
            }
        }
        let _ = fsutil::sync_dir(&dir);
    }
    match first_err {
        Some(err) if count == 0 => Err(err),
        Some(_) => {
            tracing::warn!("purged {count} items; {failures} entries couldn't be deleted");
            Ok(count)
        }
        None => Ok(count),
    }
}

// ---------------------------------------------------------------------------
// Entries on disk
// ---------------------------------------------------------------------------

/// One entry folder found in a trash folder.
struct Scanned {
    dir: PathBuf,
    /// Timestamp from the folder name, when it has the usual form.
    id_ms: Option<i64>,
    meta: Option<TrashMeta>,
    item_present: bool,
}

impl Scanned {
    fn is_item(&self) -> bool {
        self.meta.is_some() && self.item_present
    }

    fn deleted_at_ms(&self) -> Option<i64> {
        self.meta.as_ref().map(|m| m.deleted_at_ms).or(self.id_ms)
    }

    fn into_item(self, trash_dir: &Path) -> Option<TrashItem> {
        if !self.is_item() {
            return None;
        }
        let meta = self.meta?;
        Some(TrashItem {
            id: wire_of(&self.dir).ok()?,
            category: FileCategory::from_name(&meta.name, meta.kind),
            name: meta.name,
            original_path: meta.original_path,
            deleted_at_ms: meta.deleted_at_ms,
            kind: meta.kind,
            size: meta.size,
            trash_dir: wire_of(trash_dir).ok()?,
        })
    }
}

/// The entry folders of one trash folder. Never follows symlinks; anything
/// that isn't an entry folder is left alone.
fn scan(trash_dir: &Path) -> io::Result<Vec<Scanned>> {
    let mut out = Vec::new();
    for ent in fs::read_dir(trash_dir)? {
        let Ok(ent) = ent else { continue };
        let name = ent.file_name().to_string_lossy().into_owned();
        let Some(id_ms) = parse_entry_id(&name) else {
            continue;
        };
        let dir = ent.path();
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        let meta = read_meta(&dir);
        let item_present = meta.as_ref().is_some_and(|m| {
            valid_item_name(&m.name) && fs::symlink_metadata(dir.join(&m.name)).is_ok()
        });
        out.push(Scanned {
            dir,
            id_ms: Some(id_ms),
            meta,
            item_present,
        });
    }
    Ok(out)
}

/// `<digits>-<8 lowercase hex>` -> the timestamp.
fn parse_entry_id(name: &str) -> Option<i64> {
    let (ms, hex) = name.split_once('-')?;
    if hex.len() != 8
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    if ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    ms.parse().ok()
}

fn read_meta(entry_dir: &Path) -> Option<TrashMeta> {
    use std::io::Read;
    let file = fs::File::open(entry_dir.join(TRASH_META_FILE)).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_META_BYTES).read_to_end(&mut buf).ok()?;
    let meta: TrashMeta = serde_json::from_slice(&buf).ok()?;
    (meta.version == 1).then_some(meta)
}

fn write_meta(entry_dir: &Path, meta: &TrashMeta) -> Result<(), ErrorBody> {
    let file = entry_dir.join(TRASH_META_FILE);
    let json = serde_json::to_vec_pretty(meta)
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .map_err(|e| ioe(&e, &file))?;
    f.write_all(&json)
        .and_then(|()| f.sync_all())
        .map_err(|e| ioe(&e, &file))
}

/// A name from a record on disk that is safe to join to the entry folder.
fn valid_item_name(name: &str) -> bool {
    path::is_valid_name(name) && !name.contains('\\') && name != TRASH_META_FILE
}

/// Resolves a trash entry id (wire path of the entry folder) to the real
/// folder after checking its shape: it must be a real folder named like an
/// entry id, directly inside a `.keepnet-trash` folder at a place the agent
/// uses for trash.
fn entry_folder(ctx: &WriteCtx, id: &str) -> Result<PathBuf, ErrorBody> {
    let checked = ctx.guard.check_internal(id)?;
    let dir = checked.native;
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let trash_dir = dir.parent().filter(|p| {
        p.file_name().is_some_and(|n| {
            n.to_string_lossy()
                .eq_ignore_ascii_case(names::TRASH_DIR_NAME)
        })
    });
    let Some(trash_dir) = trash_dir.filter(|_| parse_entry_id(&name).is_some()) else {
        return Err(invalid("not a trash entry"));
    };
    let place = trash_dir
        .parent()
        .ok_or_else(|| invalid("not a trash entry"))?;
    if !is_trash_place(ctx, place) {
        return Err(invalid("not a trash entry"));
    }
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => Ok(dir),
        Ok(_) => Err(invalid("not a trash entry")),
        Err(e) => Err(io_error(&e, id)),
    }
}

// ---------------------------------------------------------------------------
// Where trash lives
// ---------------------------------------------------------------------------

/// True when `.keepnet-trash` inside `place` is somewhere this agent keeps
/// trash: a configured root, or (unless `roots_only`) the home folder or a
/// volume root.
fn is_trash_place(ctx: &WriteCtx, place: &Path) -> bool {
    // A configured root in a place macOS would ask about is compared as
    // written: resolving it would open that place.
    let same = |a: &Path, b: &Path| {
        a == b
            || (crate::tcc::blocked_native(a).is_none()
                && crate::tcc::blocked_native(b).is_none()
                && matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y))
    };
    if ctx.trash.roots.iter().any(|r| same(r, place)) {
        return true;
    }
    if ctx.trash.roots_only {
        return false;
    }
    if ctx.trash.home.as_deref().is_some_and(|h| same(h, place)) {
        return true;
    }
    is_volume_root(place)
}

#[cfg(unix)]
fn is_volume_root(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(dir) = fs::canonicalize(dir) else {
        return false;
    };
    let Some(parent) = dir.parent() else {
        return true;
    };
    match (fs::metadata(&dir), fs::metadata(parent)) {
        (Ok(a), Ok(b)) => a.dev() != b.dev(),
        _ => false,
    }
}

#[cfg(windows)]
fn is_volume_root(dir: &Path) -> bool {
    windows_volume_root(dir).is_some_and(|root| {
        let norm = |p: &Path| {
            p.to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_ascii_lowercase()
        };
        norm(&root) == norm(dir)
    })
}

/// Every existing trash folder this agent keeps, without duplicates.
fn trash_dirs(ctx: &WriteCtx) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = ctx.trash.roots.clone();
    if !ctx.trash.roots_only {
        places.extend(mount_points());
        places.extend(ctx.trash.home.clone());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for place in places {
        // A place macOS would ask about isn't looked into.
        if crate::tcc::blocked_native(&place).is_some() {
            continue;
        }
        let dir = place.join(names::TRASH_DIR_NAME);
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        if seen.insert(fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone())) {
            out.push(dir);
        }
    }
    out
}

/// Native mount points of the mounted volumes (wire paths mapped back).
fn mount_points() -> Vec<PathBuf> {
    crate::ops::volumes::collect_blocking()
        .into_iter()
        .filter_map(|v| match paths::resolve(Flavor::CURRENT, &v.mount_point) {
            Ok(paths::Target::Path { native, .. }) => Some(native),
            _ => None,
        })
        .collect()
}

/// Finds (creating it when needed) the trash folder for the item at
/// `native`: the first usable candidate on the item's filesystem.
fn locate(ctx: &WriteCtx, native: &Path, wire: &str) -> Result<PathBuf, ErrorBody> {
    let parent = native
        .parent()
        .ok_or_else(|| invalid("the root can't be moved to the trash"))?;
    let Some(item_dev) = dev_of(parent) else {
        return Err(cannot_trash(wire));
    };
    // A mount point can't be renamed away.
    if dev_of_link(native).is_some_and(|d| d != item_dev) {
        return Err(cannot_trash(wire));
    }
    let volume_root = if ctx.trash.roots_only {
        None
    } else {
        volume_root_of(parent)
    };
    // A place macOS would ask about isn't a candidate (not even to look at).
    let places = candidate_places(&ctx.trash, native, item_dev, volume_root.as_deref(), |p| {
        if crate::tcc::blocked_native(p).is_some() {
            None
        } else {
            dev_of(p)
        }
    });
    for place in places {
        if crate::tcc::blocked_native(&place).is_some() {
            continue;
        }
        if let Some(dir) = ensure_trash_dir(ctx, &place) {
            return Ok(dir);
        }
    }
    Err(cannot_trash(wire))
}

/// The folders whose `.keepnet-trash` may hold the item, in order of
/// preference: configured roots that are on the item's filesystem, then
/// (unless `roots_only`) the volume root, then the home folder when it is on
/// the same filesystem. A place at or inside the item itself is skipped (an
/// item can't be moved into itself). Pure: `dev_of` supplies the filesystem
/// ids so tests need no real volumes.
pub(crate) fn candidate_places(
    cfg: &TrashConfig,
    item: &Path,
    item_dev: u64,
    volume_root: Option<&Path>,
    dev_of: impl Fn(&Path) -> Option<u64>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut offer = |p: &Path, check_dev: bool| {
        if p.starts_with(item) || out.iter().any(|o| o == p) {
            return;
        }
        if check_dev && dev_of(p) != Some(item_dev) {
            return;
        }
        out.push(p.to_path_buf());
    };
    for root in &cfg.roots {
        offer(root, true);
    }
    if !cfg.roots_only {
        if let Some(v) = volume_root {
            offer(v, false);
        }
        if let Some(h) = &cfg.home {
            offer(h, true);
        }
    }
    out
}

/// `<place>/.keepnet-trash` when it exists and is writable, or can be made
/// (owner-only), and isn't read-only by the agent's config.
fn ensure_trash_dir(ctx: &WriteCtx, place: &Path) -> Option<PathBuf> {
    let place_meta = fs::metadata(place).ok()?;
    if !place_meta.is_dir() {
        return None;
    }
    let dir = place.join(names::TRASH_DIR_NAME);
    if ctx.guard.is_read_only_native(&dir) {
        return None;
    }
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => writable(&dir).then_some(dir),
        Ok(_) => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => make_trash_dir(&dir).ok().map(|()| dir),
        Err(_) => None,
    }
}

#[cfg(unix)]
fn make_trash_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn make_trash_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir(dir)?;
    hide(dir);
    Ok(())
}

#[cfg(windows)]
fn hide(dir: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and lives across the call.
    unsafe {
        SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN);
    }
}

#[cfg(all(not(unix), not(windows)))]
fn hide(_dir: &Path) {}

#[cfg(unix)]
fn writable(dir: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string.
    unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn writable(dir: &Path) -> bool {
    fs::metadata(dir).is_ok_and(|m| !m.permissions().readonly())
}

/// Filesystem id of the folder or file at `p` (follows links).
#[cfg(unix)]
pub(crate) fn dev_of(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).ok().map(|m| m.dev())
}

/// Like [`dev_of`] without following a final link.
#[cfg(unix)]
fn dev_of_link(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(p).ok().map(|m| m.dev())
}

/// The topmost folder above `start` that is still on `start`'s filesystem.
#[cfg(unix)]
fn volume_root_of(start: &Path) -> Option<PathBuf> {
    let start = fs::canonicalize(start).ok()?;
    let dev = dev_of(&start)?;
    let mut root = start.clone();
    for ancestor in start.ancestors().skip(1) {
        if dev_of(ancestor) == Some(dev) {
            root = ancestor.to_path_buf();
        } else {
            break;
        }
    }
    Some(root)
}

/// Windows: a stable id for the volume (a hash of its root path).
#[cfg(windows)]
pub(crate) fn dev_of(p: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let root = windows_volume_root(p)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.to_string_lossy().to_ascii_lowercase().hash(&mut h);
    Some(h.finish())
}

#[cfg(windows)]
fn dev_of_link(p: &Path) -> Option<u64> {
    dev_of(p)
}

#[cfg(windows)]
fn volume_root_of(start: &Path) -> Option<PathBuf> {
    windows_volume_root(start)
}

/// `GetVolumePathNameW`: the mount point or drive root holding `p`.
#[cfg(windows)]
fn windows_volume_root(p: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated; `buf` has the length passed.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

#[cfg(all(not(unix), not(windows)))]
pub(crate) fn dev_of(_p: &Path) -> Option<u64> {
    None
}

#[cfg(all(not(unix), not(windows)))]
fn dev_of_link(_p: &Path) -> Option<u64> {
    None
}

#[cfg(all(not(unix), not(windows)))]
fn volume_root_of(_start: &Path) -> Option<PathBuf> {
    None
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn invalid(msg: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, msg)
}

fn cannot_trash(wire: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::CannotTrash,
        format!("{wire} has no trash on its drive; deleting it would be permanent"),
    )
}

fn wire_of(native: &Path) -> Result<String, ErrorBody> {
    paths::native_to_wire(Flavor::CURRENT, &native.to_string_lossy()).ok_or_else(|| {
        ErrorBody::new(
            ErrorCode::Internal,
            format!("no wire path for {}", native.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::write::guard::WriteGuard;
    use crate::ops::write::upload::UploadLocks;
    use std::collections::HashMap;

    /// A scratch area: `data/` holds the items and the trash root is the
    /// area itself, so everything is on one filesystem and nothing outside
    /// the temp dir is touched.
    struct Area {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        data: PathBuf,
    }

    fn area() -> Area {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        Area {
            _tmp: tmp,
            root,
            data,
        }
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
        wire_of(p).unwrap()
    }

    /// The native path of a wire path such as an item id.
    fn native(wire: &str) -> PathBuf {
        match paths::resolve_current(wire).unwrap() {
            paths::Target::Path { native, .. } => native,
            other => panic!("not a path: {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_trash_root_in_a_protected_place_is_compared_as_written() {
        let a = area();
        let home = a.root.join("home");
        fs::create_dir_all(home.join("Documents")).unwrap();
        // A configured trash root that is a link, inside Documents.
        let link = home.join("Documents/root");
        std::os::unix::fs::symlink(&a.data, &link).unwrap();
        let mut ctx = ctx_for(&a, &[]);
        ctx.trash.roots = vec![link];
        let policy = crate::tcc::force_policy_for_tests(&home, false);
        // Resolving the root would open Documents: not the same place.
        assert!(!is_trash_place(&ctx, &a.data));
        policy.set_granted(true);
        assert!(is_trash_place(&ctx, &a.data));
    }

    fn work() -> Work {
        Work::new()
    }

    #[test]
    fn trash_list_restore() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let f = a.data.join("report.pdf");
        fs::write(&f, b"hello").unwrap();

        let item = trash(&ctx, &w(&f), &work()).unwrap();
        assert!(!f.exists());
        assert_eq!(item.name, "report.pdf");
        assert_eq!(item.original_path, w(&f));
        assert_eq!(item.kind, EntryKind::File);
        assert_eq!(item.size, 5);
        assert_eq!(item.category, FileCategory::Document);
        assert_eq!(item.trash_dir, w(&a.root.join(".keepnet-trash")));
        assert!(item.id.starts_with(&format!("{}/", item.trash_dir)));
        let id_name = path::file_name(&item.id);
        assert!(parse_entry_id(id_name).is_some(), "{id_name}");
        assert!(id_name.starts_with(&item.deleted_at_ms.to_string()));

        let (items, unreadable) = list(&ctx, &work()).unwrap();
        assert!(unreadable.is_empty());
        assert_eq!(items, vec![item.clone()]);

        let restored = restore(&ctx, &item.id, &work()).unwrap();
        assert_eq!(restored.path, w(&f));
        assert_eq!(fs::read(&f).unwrap(), b"hello");
        assert!(list(&ctx, &work()).unwrap().0.is_empty());
        // The entry folder is gone, the trash folder stays.
        assert_eq!(
            fs::read_dir(a.root.join(".keepnet-trash")).unwrap().count(),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn trash_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let d = a.data.join("album");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("x.jpg"), b"1").unwrap();
        let item = trash(&ctx, &w(&d), &work()).unwrap();
        assert_eq!(item.kind, EntryKind::Dir);
        assert_eq!(item.size, 0);
        assert_eq!(item.category, FileCategory::Folder);
        let mode = fs::metadata(a.root.join(".keepnet-trash"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        restore(&ctx, &item.id, &work()).unwrap();
        assert_eq!(fs::read(d.join("x.jpg")).unwrap(), b"1");
    }

    #[test]
    fn restore_when_the_original_is_taken() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let f = a.data.join("a.txt");
        fs::write(&f, b"old").unwrap();
        let item = trash(&ctx, &w(&f), &work()).unwrap();
        fs::write(&f, b"new").unwrap();

        let restored = restore(&ctx, &item.id, &work()).unwrap();
        assert_eq!(restored.name, "a (1).txt");
        assert_eq!(fs::read(&f).unwrap(), b"new");
        assert_eq!(fs::read(a.data.join("a (1).txt")).unwrap(), b"old");
    }

    #[test]
    fn restore_recreates_missing_folders() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let sub = a.data.join("x").join("y");
        fs::create_dir_all(&sub).unwrap();
        let f = sub.join("deep.txt");
        fs::write(&f, b"d").unwrap();
        let item = trash(&ctx, &w(&f), &work()).unwrap();
        fs::remove_dir_all(a.data.join("x")).unwrap();

        restore(&ctx, &item.id, &work()).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"d");
    }

    #[test]
    fn purge_removes_the_entry() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let f = a.data.join("gone.bin");
        fs::write(&f, b"x").unwrap();
        let item = trash(&ctx, &w(&f), &work()).unwrap();
        purge(&ctx, &item.id, &work()).unwrap();
        assert!(list(&ctx, &work()).unwrap().0.is_empty());
        assert_eq!(
            fs::read_dir(a.root.join(".keepnet-trash")).unwrap().count(),
            0
        );
        // Restoring it now fails.
        assert_eq!(
            restore(&ctx, &item.id, &work()).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn purge_expired_uses_the_cutoff() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let one = a.data.join("one");
        let two = a.data.join("two");
        fs::write(&one, b"1").unwrap();
        fs::write(&two, b"2").unwrap();
        let first = trash(&ctx, &w(&one), &work()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = trash(&ctx, &w(&two), &work()).unwrap();
        assert!(first.deleted_at_ms < second.deleted_at_ms);

        // Nothing is older than the first item.
        assert_eq!(
            purge_expired(&ctx, first.deleted_at_ms, &work()).unwrap(),
            0
        );
        // Only the first is older than the second.
        assert_eq!(
            purge_expired(&ctx, second.deleted_at_ms, &work()).unwrap(),
            1
        );
        let (items, _) = list(&ctx, &work()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, second.id);
    }

    #[test]
    fn list_is_newest_first_and_empty_counts_items() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let mut ids = Vec::new();
        for n in 0..3 {
            let f = a.data.join(format!("f{n}"));
            fs::write(&f, b"x").unwrap();
            ids.push(trash(&ctx, &w(&f), &work()).unwrap().id);
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        // Garbage: an entry folder without its item, and a stray file.
        let garbage = a.root.join(".keepnet-trash").join("1-deadbeef");
        fs::create_dir(&garbage).unwrap();
        fs::write(a.root.join(".keepnet-trash").join("notes.txt"), b"mine").unwrap();

        let (items, _) = list(&ctx, &work()).unwrap();
        let listed: Vec<_> = items.iter().map(|i| i.id.clone()).collect();
        ids.reverse();
        assert_eq!(listed, ids);

        assert_eq!(empty(&ctx, &work()).unwrap(), 3);
        assert!(list(&ctx, &work()).unwrap().0.is_empty());
        assert!(!garbage.exists());
        // Files that aren't entry folders are left alone.
        assert!(a.root.join(".keepnet-trash").join("notes.txt").exists());
    }

    #[test]
    fn cannot_trash_without_a_candidate() {
        let a = area();
        let mut ctx = ctx_for(&a, &[]);
        ctx.trash.roots.clear();
        let f = a.data.join("f");
        fs::write(&f, b"x").unwrap();
        let err = trash(&ctx, &w(&f), &work()).unwrap_err();
        assert_eq!(err.code, ErrorCode::CannotTrash);
        assert!(err.message.contains("permanent"), "{}", err.message);
        assert!(f.exists());
        assert!(!a.root.join(".keepnet-trash").exists());
    }

    #[test]
    fn read_only_sources_are_refused() {
        let a = area();
        let ro = a.data.join("ro");
        fs::create_dir(&ro).unwrap();
        let f = ro.join("keep.txt");
        fs::write(&f, b"x").unwrap();
        let ctx = ctx_for(&a, &[w(&ro)]);
        let err = trash(&ctx, &w(&f), &work()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ReadOnlyPath);
        assert!(f.exists());
    }

    #[test]
    fn a_read_only_trash_folder_is_skipped() {
        let a = area();
        // The trash root is read-only by config: nothing may go there.
        let ctx = ctx_for(&a, &[w(&a.root.join(".keepnet-trash"))]);
        let f = a.data.join("f");
        fs::write(&f, b"x").unwrap();
        assert_eq!(
            trash(&ctx, &w(&f), &work()).unwrap_err().code,
            ErrorCode::CannotTrash
        );
    }

    #[test]
    fn the_trash_survives_a_new_context() {
        let a = area();
        let f = a.data.join("keep.txt");
        fs::write(&f, b"abc").unwrap();
        let item = trash(&ctx_for(&a, &[]), &w(&f), &work()).unwrap();
        // A fresh context (an agent restart) finds it from disk alone.
        let fresh = ctx_for(&a, &[]);
        let (items, _) = list(&fresh, &work()).unwrap();
        assert_eq!(items, vec![item.clone()]);
        restore(&fresh, &item.id, &work()).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"abc");
    }

    #[test]
    fn ids_must_be_real_entries_in_a_known_trash() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let f = a.data.join("f");
        fs::write(&f, b"x").unwrap();
        let item = trash(&ctx, &w(&f), &work()).unwrap();

        // A look-alike trash at a place the agent doesn't use.
        let other = a
            .data
            .join("elsewhere")
            .join(".keepnet-trash")
            .join("1-aaaaaaaa");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("v"), b"v").unwrap();

        for bad in [
            "/etc/passwd".to_string(),
            w(&a.data),
            w(&a.root.join(".keepnet-trash")),
            format!("{}/not-an-entry", item.trash_dir),
            format!("{}/../x", item.trash_dir),
            w(&other),
            w(&f),
        ] {
            for r in [
                purge(&ctx, &bad, &work()).map(|_| ()),
                restore(&ctx, &bad, &work()).map(|_| ()),
            ] {
                assert!(r.is_err(), "accepted {bad}");
            }
        }
        assert!(other.join("v").exists());
        assert_eq!(list(&ctx, &work()).unwrap().0.len(), 1);
    }

    #[test]
    fn entry_ids() {
        assert_eq!(
            parse_entry_id("1700000000000-0123abcd"),
            Some(1_700_000_000_000)
        );
        for bad in [
            "",
            "-0123abcd",
            "17-0123ABCD",
            "17-0123abc",
            "x-0123abcd",
            "17-0123abcg",
            "17",
        ] {
            assert_eq!(parse_entry_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn candidates_prefer_roots_then_volume_then_home() {
        let devs: HashMap<&str, u64> = HashMap::from([
            ("/mnt/a/trash", 1),
            ("/mnt/b/trash", 2),
            ("/home/u", 1),
            ("/mnt/a", 1),
        ]);
        let dev = |p: &Path| devs.get(p.to_str().unwrap()).copied();
        let cfg = TrashConfig {
            roots: vec!["/mnt/b/trash".into(), "/mnt/a/trash".into()],
            home: Some("/home/u".into()),
            roots_only: false,
        };
        let places = |cfg: &TrashConfig, item: &str, item_dev, vol: Option<&str>| {
            candidate_places(cfg, Path::new(item), item_dev, vol.map(Path::new), dev)
        };
        // Same filesystem as /mnt/a: its root first, then the volume root,
        // then home (same filesystem). The root on another one is skipped.
        assert_eq!(
            places(&cfg, "/mnt/a/x/file", 1, Some("/mnt/a")),
            vec![
                PathBuf::from("/mnt/a/trash"),
                PathBuf::from("/mnt/a"),
                PathBuf::from("/home/u")
            ]
        );
        // The cross-filesystem fallback: an item on filesystem 3 matches no
        // root and not home, only its own volume root.
        assert_eq!(
            places(&cfg, "/mnt/c/file", 3, Some("/mnt/c")),
            vec![PathBuf::from("/mnt/c")]
        );
        // roots_only never offers a volume root or home.
        let only = TrashConfig {
            roots_only: true,
            ..cfg.clone()
        };
        assert_eq!(
            places(&only, "/mnt/c/file", 3, Some("/mnt/c")),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            places(&only, "/mnt/b/file", 2, Some("/mnt/b")),
            vec![PathBuf::from("/mnt/b/trash")]
        );
        // Nothing may be trashed into itself.
        assert_eq!(
            places(&cfg, "/mnt/a", 1, Some("/mnt/a")),
            vec![PathBuf::from("/home/u")]
        );
        assert_eq!(
            places(&cfg, "/mnt/a/trash", 1, Some("/mnt/a")),
            vec![PathBuf::from("/mnt/a"), PathBuf::from("/home/u")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_trashed_as_links() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let target = a.data.join("target.txt");
        fs::write(&target, b"t").unwrap();
        let link = a.data.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        trash(&ctx, &w(&link), &work()).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"t");
    }

    /// A context whose only trash root is `root` and which treats `ro` as
    /// read-only.
    fn ctx_with(root: &Path, ro: &[&Path]) -> WriteCtx {
        let ro: Vec<String> = ro.iter().map(|p| w(p)).collect();
        WriteCtx {
            guard: WriteGuard::new(&ro).unwrap(),
            trash: TrashConfig {
                roots: vec![root.to_path_buf()],
                home: None,
                roots_only: true,
            },
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Default::default(),
        }
    }

    #[test]
    fn empty_and_purge_expired_leave_trash_folders_inside_read_only_paths_alone() {
        let a = area();
        let ro = a.root.join("ro");
        fs::create_dir(&ro).unwrap();
        // The item goes to the trash while nothing is read-only...
        let open = ctx_with(&ro, &[]);
        let f = ro.join("keep.txt");
        fs::write(&f, b"x").unwrap();
        let item = trash(&open, &w(&f), &work()).unwrap();
        assert!(ro.join(".keepnet-trash").is_dir());
        // ...and then the folder becomes read-only.
        let locked = ctx_with(&ro, &[&ro]);
        assert_eq!(empty(&locked, &work()).unwrap(), 0);
        assert_eq!(purge_expired(&locked, i64::MAX, &work()).unwrap(), 0);
        assert!(native(&item.id).join("keep.txt").exists());
        // Without the config it would have gone.
        assert_eq!(empty(&open, &work()).unwrap(), 1);
    }

    #[test]
    fn young_garbage_survives_an_empty_but_old_garbage_goes() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let f = a.data.join("f");
        fs::write(&f, b"x").unwrap();
        trash(&ctx, &w(&f), &work()).unwrap();
        let dir = a.root.join(".keepnet-trash");
        // An entry folder an in-flight trash just made: no item yet.
        let young = dir.join(format!("{}-0badf00d", now_ms()));
        fs::create_dir(&young).unwrap();
        let old = dir.join(format!("{}-0ddba11a", now_ms() - 2 * GARBAGE_GRACE_MS));
        fs::create_dir(&old).unwrap();

        assert_eq!(purge_expired(&ctx, i64::MAX, &work()).unwrap(), 1);
        assert!(young.exists(), "young garbage must be left alone");
        assert!(!old.exists());
        assert_eq!(empty(&ctx, &work()).unwrap(), 0);
        assert!(young.exists());
    }

    #[cfg(unix)]
    #[test]
    fn purge_reports_what_it_couldnt_delete() {
        use std::os::unix::fs::PermissionsExt;
        // Permissions don't stop root.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let mut items = Vec::new();
        for n in 0..2 {
            let f = a.data.join(format!("f{n}"));
            fs::write(&f, b"x").unwrap();
            items.push(trash(&ctx, &w(&f), &work()).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        let stuck = native(&items[0].id);
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
        // One goes, one stays: the count is what was deleted.
        assert_eq!(empty(&ctx, &work()).unwrap(), 1);
        assert!(stuck.exists());
        // Nothing could be deleted: that is an error, not "0 purged".
        let err = empty(&ctx, &work()).unwrap_err();
        assert!(
            matches!(err.code, ErrorCode::PermissionDenied | ErrorCode::Io),
            "{err:?}"
        );
        assert!(stuck.exists());
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(empty(&ctx, &work()).unwrap(), 1);
    }

    #[test]
    fn numbered_restore_names_go_through_the_guard() {
        let a = area();
        let taken = a.data.join("a (1).txt");
        let ctx = ctx_for(&a, &[w(&taken)]);
        let original = w(&a.data.join("a.txt"));
        let e = numbered_target(&ctx, &original, "a.txt", 1, false).unwrap_err();
        assert_eq!(e.code, ErrorCode::ReadOnlyPath);
        let ok = numbered_target(&ctx, &original, "a.txt", 2, false).unwrap();
        assert_eq!(ok.native, a.data.join("a (2).txt"));
    }

    #[test]
    fn restore_checks_the_names_of_the_folders_it_creates() {
        let a = area();
        let ctx = ctx_for(&a, &[]);
        let f = a.data.join("x.txt");
        fs::write(&f, b"x").unwrap();
        let item = trash(&ctx, &w(&f), &work()).unwrap();
        let meta_path = native(&item.id).join(TRASH_META_FILE);
        let mut meta: TrashMeta = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        meta.original_path = w(&a.data.join("bad\u{1}dir/x.txt"));
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        let err = restore(&ctx, &item.id, &work()).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert_eq!(fs::read_dir(&a.data).unwrap().count(), 0);
        // The item is still in the trash.
        assert_eq!(list(&ctx, &work()).unwrap().0.len(), 1);
        // A normal missing folder comes back.
        meta.original_path = w(&a.data.join("new/deeper/x.txt"));
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        restore(&ctx, &item.id, &work()).unwrap();
        assert_eq!(fs::read(a.data.join("new/deeper/x.txt")).unwrap(), b"x");
    }
}
