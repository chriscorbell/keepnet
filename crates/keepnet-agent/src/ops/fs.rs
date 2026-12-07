//! `ListDir` and `Stat`.

use super::gate::{Class, Gate, Scope};
use super::io_error;
use crate::paths::{self, Target};
use keepnet_proto::agent::DIR_CHUNK_ENTRIES;
use keepnet_proto::agent::index::IndexEntry;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileCategory, FileEntry, path};
use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;
use tokio::sync::mpsc;

/// Builds a [`FileEntry`] for `native` (named `name`, at wire path `wire`).
///
/// `meta` must come from `symlink_metadata` (it doesn't follow links). For a
/// symlink the entry's kind, size and mtime describe the target; a dangling
/// link is `Other`.
pub fn build_entry(name: &str, wire: &str, native: &Path, meta: &Metadata) -> FileEntry {
    let mut entry = FileEntry::new(name, wire, EntryKind::Other, 0);
    entry.hidden = is_hidden(name, meta);
    let mut described = meta.clone();
    if meta.file_type().is_symlink() {
        entry.is_symlink = true;
        entry.link_target = std::fs::read_link(native)
            .ok()
            .map(|t| t.to_string_lossy().into_owned());
        if crate::tcc::blocked_native(native).is_some() {
            // Leads into a place macOS would ask about: not looked at.
            entry.unreadable = true;
            entry.mtime_ms = mtime_ms(meta);
            return entry;
        }
        match std::fs::metadata(native) {
            Ok(target) => described = target,
            Err(e) => {
                // Dangling (or unreadable) link: kind stays `Other`.
                entry.unreadable = e.kind() == io::ErrorKind::PermissionDenied;
                entry.mtime_ms = mtime_ms(meta);
                return entry;
            }
        }
    }
    entry.kind = kind_of(&described);
    entry.category = FileCategory::from_name(name, entry.kind);
    entry.size = if entry.kind == EntryKind::File {
        described.len()
    } else {
        0
    };
    entry.mtime_ms = mtime_ms(&described);
    entry
}

/// The index's view of one entry. `meta` must come from `symlink_metadata` or
/// `DirEntry::metadata` (neither follows links). Like [`build_entry`], a
/// symlink describes its target (a dangling one is `Other`), but nothing here
/// lets the caller descend into it.
pub fn index_entry(name: &str, native: &Path, meta: &Metadata) -> IndexEntry {
    let hidden = is_hidden(name, meta);
    let (described, symlink) = if meta.file_type().is_symlink() {
        let target = if crate::tcc::blocked_native(native).is_some() {
            None
        } else {
            std::fs::metadata(native).ok()
        };
        match target {
            Some(target) => (target, true),
            None => {
                return IndexEntry {
                    name: name.to_string(),
                    kind: EntryKind::Other,
                    size: 0,
                    mtime_ms: mtime_ms(meta),
                    symlink: true,
                    hidden,
                };
            }
        }
    } else {
        (meta.clone(), false)
    };
    let kind = kind_of(&described);
    IndexEntry {
        name: name.to_string(),
        kind,
        size: if kind == EntryKind::File {
            described.len()
        } else {
            0
        },
        mtime_ms: mtime_ms(&described),
        symlink,
        hidden,
    }
}

pub(crate) fn kind_of(meta: &Metadata) -> EntryKind {
    if meta.is_dir() {
        EntryKind::Dir
    } else if meta.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

pub(crate) fn mtime_ms(meta: &Metadata) -> Option<i64> {
    let t = meta.modified().ok()?;
    Some(match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).ok()?,
        Err(e) => -i64::try_from(e.duration().as_millis()).ok()?,
    })
}

#[cfg(windows)]
pub(crate) fn is_hidden(_name: &str, meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
pub(crate) fn is_hidden(name: &str, _meta: &Metadata) -> bool {
    name.starts_with('.')
}

/// An entry the OS listed but whose metadata we couldn't read.
fn unreadable_entry(name: &str, wire: &str, file_type: Option<std::fs::FileType>) -> FileEntry {
    let kind = match file_type {
        Some(t) if t.is_dir() => EntryKind::Dir,
        Some(t) if t.is_file() => EntryKind::File,
        _ => EntryKind::Other,
    };
    let mut entry = FileEntry::new(name, wire, kind, 0);
    entry.hidden = !cfg!(windows) && name.starts_with('.');
    entry.unreadable = true;
    entry
}

/// Turns the result of an entry's `lstat` into a listing entry.
///
/// * Success: a normal entry.
/// * `NotFound`: the entry was deleted between readdir and lstat; it no longer
///   exists, so it is skipped (`None`).
/// * Any other error (permission denied, I/O error, ...): the entry is kept,
///   with the kind the directory read gave us, and flagged `unreadable`, so the
///   UI shows it as inaccessible rather than hiding that it exists.
fn entry_from_metadata(
    name: &str,
    wire: &str,
    native: &Path,
    meta: io::Result<Metadata>,
    file_type: Option<std::fs::FileType>,
) -> Option<FileEntry> {
    match meta {
        Ok(meta) => Some(build_entry(name, wire, native, &meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            tracing::debug!("{wire} vanished while listing; skipping");
            None
        }
        Err(e) => {
            tracing::debug!("cannot read metadata of {wire}: {e}");
            Some(unreadable_entry(name, wire, file_type))
        }
    }
}

/// `Stat`: one entry, following symlinks.
pub async fn stat(wire: String) -> Result<FileEntry, ErrorBody> {
    stat_in(Gate::system(), wire).await
}

async fn stat_in(gate: &Gate, wire: String) -> Result<FileEntry, ErrorBody> {
    // The protected-place check looks at links on disk, which can hang on a
    // dead network mount: it runs on the blocking pool with the rest, on a
    // slot of the mount the path is on (see [`super::gate`]).
    let scope = Scope::paths_on(gate, Class::Quick, &[&wire]);
    gate.run(&scope, "stat", move || {
        stat_blocking(&paths::resolve_checked(&wire)?)
    })
    .await?
}

fn stat_blocking(target: &Target) -> Result<FileEntry, ErrorBody> {
    match target {
        Target::VirtualRoot => Ok(FileEntry::new("", "/", EntryKind::Dir, 0)),
        Target::Path { wire, native } => {
            let meta = std::fs::symlink_metadata(native).map_err(|e| io_error(&e, wire))?;
            Ok(build_entry(path::file_name(wire), wire, native, &meta))
        }
    }
}

/// `ListDir`: sends the listing as chunks of at most [`DIR_CHUNK_ENTRIES`] on
/// `tx`. An empty folder yields one empty chunk. Dropping the receiver stops
/// the walk.
pub async fn list_dir(wire: String, tx: mpsc::Sender<Result<Vec<FileEntry>, ErrorBody>>) {
    list_dir_in(Gate::system(), wire, tx).await;
}

async fn list_dir_in(
    gate: &Gate,
    wire: String,
    tx: mpsc::Sender<Result<Vec<FileEntry>, ErrorBody>>,
) {
    let tx2 = tx.clone();
    // The protected-place check looks at links on disk, which can hang on a
    // dead network mount: it runs on the blocking pool with the listing, on a
    // quick slot of the mount the folder is on. A listing that streams a big
    // folder holds its slot all the while; that is browsing, and the slots
    // are meant for it (transfers have their own).
    let scope = Scope::paths_on(gate, Class::Quick, &[&wire]);
    let joined = match gate.spawn(&scope, move || match paths::resolve_checked(&wire) {
        Ok(target) => list_blocking(&target, &tx2),
        Err(e) => {
            let _ = tx2.blocking_send(Err(e));
        }
    }) {
        Ok(handle) => handle.await,
        Err(refused) => {
            let _ = tx.send(Err(refused)).await;
            return;
        }
    };
    if let Err(e) = joined {
        let _ = tx
            .send(Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("listing task failed: {e}"),
            )))
            .await;
    }
}

fn list_blocking(target: &Target, tx: &mpsc::Sender<Result<Vec<FileEntry>, ErrorBody>>) {
    let (wire, native) = match target {
        Target::VirtualRoot => {
            let _ = tx.blocking_send(Ok(paths::current_drive_entries()));
            return;
        }
        Target::Path { wire, native } => (wire.as_str(), native.as_path()),
    };
    let reader = match std::fs::metadata(native) {
        Ok(m) if !m.is_dir() => {
            let _ = tx.blocking_send(Err(ErrorBody::new(
                ErrorCode::NotADirectory,
                format!("not a folder: {wire}"),
            )));
            return;
        }
        Ok(_) => std::fs::read_dir(native),
        Err(e) => Err(e),
    };
    let reader = match reader {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.blocking_send(Err(io_error(&e, wire)));
            return;
        }
    };

    let mut chunk = Vec::with_capacity(DIR_CHUNK_ENTRIES.min(256));
    let mut skipped_names = 0usize;
    let mut sent_any = false;
    for item in reader {
        let item = match item {
            Ok(i) => i,
            Err(e) => {
                tracing::debug!("skipping an unreadable entry in {wire}: {e}");
                continue;
            }
        };
        let os_name = item.file_name();
        let Some(name) = os_name.to_str() else {
            // A lossy name can't round-trip back to the file.
            if skipped_names == 0 {
                tracing::debug!("skipping entries with non-UTF-8 names in {wire}");
            }
            skipped_names += 1;
            continue;
        };
        // Keepnet's own folders and partial files aren't the user's files.
        if keepnet_proto::names::is_internal_name(name) {
            continue;
        }
        let child_wire = path::join(wire, name);
        let Some(entry) = entry_from_metadata(
            name,
            &child_wire,
            &item.path(),
            item.metadata(),
            item.file_type().ok(),
        ) else {
            continue;
        };
        chunk.push(entry);
        if chunk.len() >= DIR_CHUNK_ENTRIES {
            let full = std::mem::replace(&mut chunk, Vec::with_capacity(256));
            if tx.blocking_send(Ok(full)).is_err() {
                return;
            }
            sent_any = true;
        }
    }
    if !chunk.is_empty() || !sent_any {
        let _ = tx.blocking_send(Ok(chunk));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::symlink;

    async fn list_all(wire: &str) -> Result<Vec<Vec<FileEntry>>, ErrorBody> {
        let (tx, mut rx) = mpsc::channel(4);
        let wire = wire.to_string();
        tokio::spawn(list_dir(wire, tx));
        let mut chunks = Vec::new();
        while let Some(c) = rx.recv().await {
            chunks.push(c?);
        }
        Ok(chunks)
    }

    #[tokio::test]
    async fn listings_leave_out_keepnet_internal_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::create_dir(root.join(".keepnet-trash")).unwrap();
        std::fs::write(root.join(".keepnet-partial-0123456789abcdef"), b"p").unwrap();
        std::fs::write(root.join(".Keepnet-Partial-x"), b"p").unwrap();
        // Only exact internal names are hidden.
        std::fs::write(root.join(".keepnet-trash2"), b"t").unwrap();
        let chunks = list_all(&crate::paths::wire(root)).await.unwrap();
        let mut names: Vec<_> = chunks.iter().flatten().map(|e| e.name.clone()).collect();
        names.sort();
        assert_eq!(names, [".keepnet-trash2", "a.txt"]);
    }

    #[tokio::test]
    async fn lists_files_dirs_links_and_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join(".hidden"), b"").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        crate::paths::symlink(root.join("a.txt"), root.join("link-to-file")).unwrap();
        crate::paths::symlink(root.join("sub"), root.join("link-to-dir")).unwrap();
        crate::paths::symlink(root.join("gone"), root.join("dangling")).unwrap();
        let wire = crate::paths::wire(root);

        let chunks = list_all(&wire).await.unwrap();
        assert_eq!(chunks.len(), 1);
        let by_name = |n: &str| chunks[0].iter().find(|e| e.name == n).unwrap().clone();

        let a = by_name("a.txt");
        assert_eq!(
            (a.kind, a.size, a.is_symlink, a.hidden),
            (EntryKind::File, 5, false, false)
        );
        assert_eq!(a.path, format!("{wire}/a.txt"));
        assert!(a.mtime_ms.unwrap() > 1_600_000_000_000);
        assert_eq!(a.category, FileCategory::Document);

        // A leading dot hides a name on Unix; Windows goes by the hidden
        // attribute, which a plain file doesn't have.
        assert_eq!(by_name(".hidden").hidden, cfg!(unix));
        let sub = by_name("sub");
        assert_eq!(
            (sub.kind, sub.category),
            (EntryKind::Dir, FileCategory::Folder)
        );

        let lf = by_name("link-to-file");
        assert_eq!(
            (lf.kind, lf.size, lf.is_symlink),
            (EntryKind::File, 5, true)
        );
        let target = lf.link_target.as_deref().unwrap();
        // Windows can read a link's target back in its `\\?\` form.
        #[cfg(windows)]
        let target = target.strip_prefix(r"\\?\").unwrap_or(target);
        assert_eq!(target, root.join("a.txt").to_str().unwrap());
        let ld = by_name("link-to-dir");
        assert_eq!((ld.kind, ld.is_symlink), (EntryKind::Dir, true));
        let dangling = by_name("dangling");
        assert_eq!(
            (dangling.kind, dangling.is_symlink),
            (EntryKind::Other, true)
        );
        assert!(!dangling.unreadable);
        assert_eq!(chunks[0].len(), 6);
    }

    #[tokio::test]
    async fn chunks_and_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let wire = crate::paths::wire(dir.path());
        let empty = list_all(&wire).await.unwrap();
        assert_eq!(empty.len(), 1);
        assert!(empty[0].is_empty());

        for i in 0..(DIR_CHUNK_ENTRIES * 2 + 5) {
            std::fs::write(dir.path().join(format!("f{i:05}")), b"").unwrap();
        }
        let chunks = list_all(&wire).await.unwrap();
        let sizes: Vec<_> = chunks.iter().map(Vec::len).collect();
        assert_eq!(sizes, [DIR_CHUNK_ENTRIES, DIR_CHUNK_ENTRIES, 5]);

        // An exact multiple doesn't produce a trailing empty chunk.
        let dir2 = tempfile::tempdir().unwrap();
        for i in 0..DIR_CHUNK_ENTRIES {
            std::fs::write(dir2.path().join(format!("f{i}")), b"").unwrap();
        }
        let chunks = list_all(&crate::paths::wire(dir2.path())).await.unwrap();
        assert_eq!(chunks.len(), 1);
    }

    #[test]
    fn vanished_entries_are_skipped_and_failed_ones_flagged() {
        let p = Path::new("/x/gone");
        let gone = entry_from_metadata(
            "gone",
            "/x/gone",
            p,
            Err(io::ErrorKind::NotFound.into()),
            None,
        );
        assert!(gone.is_none());
        let denied = entry_from_metadata(
            "locked",
            "/x/locked",
            p,
            Err(io::ErrorKind::PermissionDenied.into()),
            None,
        )
        .unwrap();
        assert!(denied.unreadable);
        assert_eq!(denied.kind, EntryKind::Other);
        let io_err =
            entry_from_metadata("bad", "/x/bad", p, Err(io::Error::other("EIO")), None).unwrap();
        assert!(io_err.unreadable);
    }

    // Unix-only: file names on Windows are never invalid UTF-8.
    #[cfg(unix)]
    #[tokio::test]
    async fn skips_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let bad = std::ffi::OsStr::from_bytes(b"bad-\xff-name");
        // Some filesystems refuse names that aren't valid UTF-8 (APFS on macOS
        // fails with EILSEQ), so there's nothing to skip there.
        if let Err(e) = std::fs::write(dir.path().join(bad), b"") {
            eprintln!("skipping: this filesystem refuses non-UTF-8 names ({e})");
            return;
        }
        std::fs::write(dir.path().join("ok"), b"").unwrap();
        let chunks = list_all(&crate::paths::wire(dir.path())).await.unwrap();
        let names: Vec<_> = chunks[0].iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["ok"]);
    }

    #[tokio::test]
    async fn list_errors() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        let e = list_all(&crate::paths::wire(&dir.path().join("missing")))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        let e = list_all(&crate::paths::wire(&file)).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotADirectory);
        let e = list_all("relative").await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest);
        let e = list_all("/a/../b").await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn stat_follows_links_and_reports_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.bin"), vec![0u8; 1234]).unwrap();
        symlink(root.join("a.bin"), root.join("l")).unwrap();
        let w = |n: &str| crate::paths::wire(&root.join(n));

        let e = stat(w("a.bin")).await.unwrap();
        assert_eq!(
            (e.name.as_str(), e.size, e.kind),
            ("a.bin", 1234, EntryKind::File)
        );
        let l = stat(w("l")).await.unwrap();
        assert_eq!(
            (l.size, l.kind, l.is_symlink),
            (1234, EntryKind::File, true)
        );
        let d = stat(crate::paths::wire(root)).await.unwrap();
        assert_eq!(d.kind, EntryKind::Dir);
        assert_eq!(stat(w("nope")).await.unwrap_err().code, ErrorCode::NotFound);
        let r = stat("/".into()).await.unwrap();
        assert_eq!((r.name.as_str(), r.path.as_str()), ("", "/"));
    }

    // Unix-only: needs a folder made unreadable with Unix permission modes.
    #[cfg(unix)]
    #[tokio::test]
    async fn permission_denied_is_reported() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("x"), b"").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root ignores permission bits; skip the assertion there.
        let readable = std::fs::read_dir(&locked).is_ok();
        let res = list_all(&crate::paths::wire(&locked)).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert_eq!(res.unwrap_err().code, ErrorCode::PermissionDenied);
        }
    }

    /// A gate keyed by a fixed mount table with Unix rules on every OS (the
    /// mounts are wire paths), so two folders of one Windows drive can stand
    /// in for two mounts.
    fn stuck_gate(mounts: &[&str]) -> std::sync::Arc<Gate> {
        use super::super::gate::{Limits, Mounts};
        std::sync::Arc::new(Gate::new(
            Mounts::fixed(crate::paths::Flavor::Unix, mounts),
            Limits {
                quick: 2,
                long: 1,
                optional: 1,
                global: 100,
            },
        ))
    }

    /// Two mounts (folders of one temp dir, standing in for volumes) with a
    /// file each; every quick slot of the first is held by a stuck thread.
    async fn one_mount_stuck() -> (
        tempfile::TempDir,
        std::sync::Arc<Gate>,
        super::super::gate::hang::Hang,
        [String; 2],
        Vec<tokio::task::JoinHandle<()>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut mounts = Vec::new();
        for name in ["mount-a", "mount-b"] {
            let m = dir.path().join(name);
            std::fs::create_dir(&m).unwrap();
            std::fs::write(m.join("f"), b"x").unwrap();
            mounts.push(crate::paths::wire(&m));
        }
        let gate = stuck_gate(&["/", &mounts[0], &mounts[1]]);
        let hang = super::super::gate::hang::Hang::new();
        let scope = Scope::paths_on(&gate, Class::Quick, &[&mounts[0]]);
        let stuck = (0..2)
            .map(|_| gate.spawn(&scope, hang.work()).unwrap())
            .collect();
        hang.started(2).await;
        let [a, b] = [mounts[0].clone(), mounts[1].clone()];
        (dir, gate, hang, [a, b], stuck)
    }

    #[tokio::test]
    async fn stat_on_a_mount_with_every_slot_stuck_fails_fast_and_other_mounts_answer() {
        let (_dir, gate, hang, [a, b], stuck) = one_mount_stuck().await;
        for _ in 0..3 {
            let err = stat_in(&gate, format!("{a}/f")).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::Timeout);
            assert!(err.message.contains(&a), "{}", err.message);
        }
        assert_eq!(stat_in(&gate, format!("{b}/f")).await.unwrap().size, 1);
        hang.release_all().await;
        for h in stuck {
            h.await.unwrap();
        }
        let answered = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while stat_in(&gate, format!("{a}/f")).await.is_err() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(answered.is_ok(), "the slots never came back");
    }

    #[tokio::test]
    async fn a_listing_on_a_mount_with_every_slot_stuck_ends_with_a_timeout_error() {
        let (_dir, gate, hang, [a, b], stuck) = one_mount_stuck().await;
        let list = |wire: String| {
            let gate = std::sync::Arc::clone(&gate);
            async move {
                let (tx, mut rx) = mpsc::channel(4);
                tokio::spawn(async move { list_dir_in(&gate, wire, tx).await });
                let mut chunks = Vec::new();
                while let Some(c) = rx.recv().await {
                    chunks.push(c);
                }
                chunks
            }
        };
        let refused = list(a.clone()).await;
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].as_ref().unwrap_err().code, ErrorCode::Timeout);
        let listed = list(b).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].as_ref().unwrap()[0].name, "f");
        hang.release_all().await;
        for h in stuck {
            h.await.unwrap();
        }
    }
}
