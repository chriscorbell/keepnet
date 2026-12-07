//! `Details`: a `Stat` plus what the Details pane shows (creation time, owner,
//! permissions, a folder's item count).

use super::gate::{Class, Gate, Scope};
use super::io_error;
use crate::paths::{self, Target};
use keepnet_proto::fs::EntryDetails;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileCategory, FileEntry, path};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::sync::Semaphore;

/// How long counting a folder's entries may take. A huge or slow folder (or a
/// network mount that stalls) is left without a count rather than slowing the
/// pane down.
pub const COUNT_BUDGET: Duration = Duration::from_secs(2);

/// How long looking up the owner's and group's names may take. Past that the
/// numeric ids are shown.
pub const NAME_BUDGET: Duration = Duration::from_secs(1);

/// How long reading an image's size from its header may take. Past that the
/// size is left out (a slow network mount).
pub const IMAGE_BUDGET: Duration = Duration::from_secs(1);

/// How many entries are read between looks at the clock.
const COUNT_CHECK_EVERY: u64 = 256;

/// How many threads of the blocking pool the name lookups may hold at once.
///
/// A name service that doesn't answer can't be interrupted: the request times
/// out and is answered, but the lookup's thread stays stuck until the OS gives
/// up, and every re-selection of the same file would add another. The lookup
/// has a fixed number of slots, and a slot is only given back when its thread
/// actually returns. When none is free, the names are skipped (the numeric ids
/// stay) instead of queueing. Names don't belong to a path, so these slots are
/// global.
///
/// The folder count and the image size do read the disk, so their slots are
/// per mount, in the shared [`Gate`] (the optional class: a handful of slots
/// per mount, skipped when none is free): stuck reads on one dead mount leave
/// the counts and image sizes of every other mount alone. So does the stat
/// that every answer needs, which has its own (quick) slots there.
const NAME_SLOTS: usize = 4;

/// The slots of the name lookups (see [`NAME_SLOTS`]).
#[derive(Clone)]
struct Gates {
    names: Arc<Semaphore>,
}

impl Gates {
    fn new(names: usize) -> Gates {
        Gates {
            names: Arc::new(Semaphore::new(names)),
        }
    }
}

/// Runs `work` on the blocking pool if `gate` has a free slot. The slot moves
/// into the closure, so it is released when the thread ends, not when the
/// caller stops waiting for it. `None` when every slot is taken.
fn spawn_gated<T: Send + 'static>(
    gate: &Arc<Semaphore>,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<tokio::task::JoinHandle<T>> {
    let slot = Arc::clone(gate).try_acquire_owned().ok()?;
    Some(tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work()
    }))
}

type CountFn = dyn Fn(&Path, Duration, &AtomicBool) -> Option<u64> + Send + Sync;
type NamesFn = dyn Fn(u32, u32) -> (Option<String>, Option<String>) + Send + Sync;
type ImageFn = dyn Fn(&Path) -> Option<(u32, u32)> + Send + Sync;

/// Everything Details does that can block on the OS, apart from the stat.
/// Swapped for stand-ins that hang in the tests.
#[derive(Clone)]
struct Probe {
    count: Arc<CountFn>,
    names: Arc<NamesFn>,
    image: Arc<ImageFn>,
}

impl Probe {
    fn system() -> Probe {
        Probe {
            count: Arc::new(count_blocking),
            names: Arc::new(names_blocking),
            image: Arc::new(super::image::dimensions),
        }
    }
}

/// What a Details request uses: slots, budgets and the OS lookups.
#[derive(Clone)]
struct Env {
    /// The slots of the stat, the count and the image read, per mount.
    gate: Arc<Gate>,
    gates: Gates,
    probe: Probe,
    count_budget: Duration,
    name_budget: Duration,
    image_budget: Duration,
}

static SYSTEM: LazyLock<Env> = LazyLock::new(|| Env {
    gate: Gate::system_shared(),
    gates: Gates::new(NAME_SLOTS),
    probe: Probe::system(),
    count_budget: COUNT_BUDGET,
    name_budget: NAME_BUDGET,
    image_budget: IMAGE_BUDGET,
});

/// `Details`: the entry exactly as `Stat` reports it, and its details.
pub async fn details(wire: String) -> Result<(FileEntry, EntryDetails), ErrorBody> {
    details_in(&SYSTEM, wire).await
}

async fn details_in(env: &Env, wire: String) -> Result<(FileEntry, EntryDetails), ErrorBody> {
    // The protected-place check looks at links on disk, which can hang on a
    // dead network mount: it runs on the blocking pool with the metadata, on a
    // slot of the mount the path is on. With every slot of that mount stuck
    // the request fails at once.
    let scope = Scope::paths_on(&env.gate, Class::Quick, &[&wire]);
    let optional = Scope::paths_on(&env.gate, Class::Optional, &[&wire]);
    let stat = env.gate.spawn(&scope, move || {
        metadata_blocking(&paths::resolve_checked(&wire)?)
    })?;
    let Gathered {
        entry,
        mut details,
        ids,
        count,
        image,
    } = stat
        .await
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, format!("details task failed: {e}")))??;
    // Looking up names (users, groups) can hang too, on a directory service
    // that doesn't answer; the numeric ids stay in their place then.
    if let Some((uid, gid)) = ids {
        let (owner, group) = lookup_names(env, uid, gid).await;
        details.owner = owner.or(details.owner);
        details.group = group.or(details.group);
    }
    if let Some(native) = count {
        details.item_count = count_entries(env, &optional, native).await;
    }
    if let Some(native) = image
        && let Some((width, height)) = image_size(env, &optional, native).await
    {
        details.width = Some(width);
        details.height = Some(height);
    }
    Ok((entry, details))
}

/// What the stat gathered: the entry, the details that come from its
/// metadata, the (uid, gid) whose names are still to be looked up, and the
/// native path of a folder whose entries should be counted, or of an image
/// whose size should be read.
struct Gathered {
    entry: FileEntry,
    details: EntryDetails,
    ids: Option<(u32, u32)>,
    count: Option<PathBuf>,
    image: Option<PathBuf>,
}

fn metadata_blocking(target: &Target) -> Result<Gathered, ErrorBody> {
    let (wire, native) = match target {
        Target::VirtualRoot => {
            return Ok(Gathered {
                entry: FileEntry::new("", "/", EntryKind::Dir, 0),
                details: EntryDetails::default(),
                ids: None,
                count: None,
                image: None,
            });
        }
        Target::Path { wire, native } => (wire.as_str(), native.as_path()),
    };
    let meta = std::fs::symlink_metadata(native).map_err(|e| io_error(&e, wire))?;
    let entry = super::fs::build_entry(path::file_name(wire), wire, native, &meta);
    // Like the entry, the details describe a link's target, unless the target
    // is out of bounds (macOS privacy) or can't be read.
    let described = if meta.file_type().is_symlink() && !entry.unreadable {
        std::fs::metadata(native).unwrap_or(meta)
    } else {
        meta
    };
    let (details, ids) = details_of(&described);
    let count = (entry.kind == EntryKind::Dir
        && !entry.unreadable
        && crate::tcc::blocked_native(native).is_none())
    .then(|| native.to_path_buf());
    // Only images named like one are opened, and never inside a protected
    // place (macOS would ask about it).
    let image = (entry.kind == EntryKind::File
        && !entry.unreadable
        && entry.category == FileCategory::Image
        && super::image::has_size_in_header(&entry.name)
        && crate::tcc::blocked_native(native).is_none())
    .then(|| native.to_path_buf());
    Ok(Gathered {
        entry,
        details,
        ids,
        count,
        image,
    })
}

/// The fields the OS reports for `meta` (everything but the item count), and
/// the ids whose names to look up. The owner and group start out as the
/// numeric ids.
fn details_of(meta: &Metadata) -> (EntryDetails, Option<(u32, u32)>) {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut details = EntryDetails {
        created_ms: meta.created().ok().and_then(|t| {
            Some(match t.duration_since(UNIX_EPOCH) {
                Ok(d) => i64::try_from(d.as_millis()).ok()?,
                Err(e) => -i64::try_from(e.duration().as_millis()).ok()?,
            })
        }),
        read_only: Some(meta.permissions().readonly()),
        ..EntryDetails::default()
    };
    #[cfg(unix)]
    let ids = {
        use std::os::unix::fs::MetadataExt;
        details.mode = Some(meta.mode() & 0o7777);
        let (uid, gid) = (meta.uid(), meta.gid());
        details.owner = Some(uid.to_string());
        details.group = Some(gid.to_string());
        Some((uid, gid))
    };
    #[cfg(not(unix))]
    let ids = None;
    (details, ids)
}

/// The names of `uid` and `gid`, each `None` when the system has no entry,
/// when the lookup doesn't finish within the name budget, or when every slot
/// for name lookups is held by one that is still stuck.
async fn lookup_names(env: &Env, uid: u32, gid: u32) -> (Option<String>, Option<String>) {
    let names = Arc::clone(&env.probe.names);
    let Some(work) = spawn_gated(&env.gates.names, move || names(uid, gid)) else {
        return (None, None);
    };
    match tokio::time::timeout(env.name_budget, work).await {
        Ok(Ok(names)) => names,
        _ => (None, None),
    }
}

fn names_blocking(uid: u32, gid: u32) -> (Option<String>, Option<String>) {
    #[cfg(unix)]
    {
        (crate::sysuser::uid_name(uid), crate::sysuser::gid_name(gid))
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid);
        (None, None)
    }
}

/// How many entries `native` holds directly (hidden ones included, Keepnet's
/// own names and names a listing would skip left out, so the count matches
/// the listing). `None` when it can't be read, doesn't finish within the
/// budget, or every slot of its mount for optional work is held by a read that
/// is still stuck.
async fn count_entries(env: &Env, scope: &Scope, native: PathBuf) -> Option<u64> {
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    let (count, budget) = (Arc::clone(&env.probe.count), env.count_budget);
    let work = env
        .gate
        .spawn(scope, move || count(&native, budget, &stop))
        .ok()?;
    match tokio::time::timeout(budget + Duration::from_millis(250), work).await {
        Ok(Ok(count)) => count,
        // A stalled read can't be interrupted; tell the loop to stop if it
        // ever wakes up, and move on without a count. Its slot stays taken
        // until it does.
        _ => {
            cancel.store(true, Ordering::Relaxed);
            None
        }
    }
}

/// The width and height of the image at `native`, read from its header.
/// `None` when the format isn't recognized, the header doesn't hold a size,
/// the read doesn't finish within the image budget, or every slot of its mount
/// for optional work is held by a read that is still stuck.
async fn image_size(env: &Env, scope: &Scope, native: PathBuf) -> Option<(u32, u32)> {
    let probe = Arc::clone(&env.probe.image);
    let work = env.gate.spawn(scope, move || probe(&native)).ok()?;
    match tokio::time::timeout(env.image_budget, work).await {
        Ok(Ok(size)) => size,
        _ => None,
    }
}

fn count_blocking(native: &Path, budget: Duration, cancel: &AtomicBool) -> Option<u64> {
    let deadline = Instant::now() + budget;
    let reader = std::fs::read_dir(native).ok()?;
    let mut count = 0u64;
    let mut seen = 0u64;
    for item in reader {
        seen += 1;
        if seen.is_multiple_of(COUNT_CHECK_EVERY)
            && (cancel.load(Ordering::Relaxed) || Instant::now() >= deadline)
        {
            return None;
        }
        let Ok(item) = item else { continue };
        let name = item.file_name();
        match name.to_str() {
            Some(name) if !keepnet_proto::names::is_internal_name(name) => count += 1,
            _ => {}
        }
    }
    Some(count)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn env_with(count_budget: Duration) -> Env {
        Env {
            gate: Gate::system_shared(),
            gates: Gates::new(NAME_SLOTS),
            probe: Probe::system(),
            count_budget,
            name_budget: NAME_BUDGET,
            image_budget: IMAGE_BUDGET,
        }
    }

    async fn details_within(
        wire: String,
        budget: Duration,
    ) -> Result<(FileEntry, EntryDetails), ErrorBody> {
        details_in(&env_with(budget), wire).await
    }

    fn w(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    fn set_mode(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[tokio::test]
    async fn a_file_reports_its_entry_and_details() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("report.txt");
        std::fs::write(&f, b"hello").unwrap();
        set_mode(&f, 0o640);
        let (entry, d) = details(w(&f)).await.unwrap();
        assert_eq!(entry, super::super::fs::stat(w(&f)).await.unwrap());
        assert_eq!(entry.size, 5);
        assert_eq!(d.mode, Some(0o640));
        assert_eq!(d.read_only, Some(false));
        assert_eq!(d.item_count, None);
        assert!(d.owner.as_deref().is_some_and(|o| !o.is_empty()));
        assert!(d.group.as_deref().is_some_and(|g| !g.is_empty()));
        // Birth time exists on most filesystems; when it does it is recent.
        if let Some(created) = d.created_ms {
            assert!(created > 1_600_000_000_000, "{created}");
        }
    }

    #[tokio::test]
    async fn a_folder_counts_its_entries_hidden_ones_included() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("docs");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::write(root.join(".hidden"), b"h").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/inner"), b"i").unwrap();
        symlink("missing", root.join("dangling")).unwrap();
        let (entry, d) = details(w(&root)).await.unwrap();
        assert_eq!(entry.kind, EntryKind::Dir);
        // The nested file isn't counted; a dangling link is an entry.
        assert_eq!(d.item_count, Some(4));
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(details(w(&empty)).await.unwrap().1.item_count, Some(0));
    }

    #[tokio::test]
    async fn a_link_describes_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("x"), b"x").unwrap();
        set_mode(&target, 0o750);
        let link = dir.path().join("link");
        symlink(&target, &link).unwrap();
        let (entry, d) = details(w(&link)).await.unwrap();
        assert!(entry.is_symlink);
        assert_eq!(d.mode, Some(0o750));
        assert_eq!(d.item_count, Some(1));
    }

    #[tokio::test]
    async fn permissions_become_mode_and_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("locked");
        std::fs::write(&f, b"x").unwrap();
        set_mode(&f, 0o444);
        let d = details(w(&f)).await.unwrap().1;
        assert_eq!((d.mode, d.read_only), (Some(0o444), Some(true)));
        // Writable by the group only still isn't read-only.
        set_mode(&f, 0o464);
        let d = details(w(&f)).await.unwrap().1;
        assert_eq!((d.mode, d.read_only), (Some(0o464), Some(false)));
        // Special bits are kept.
        set_mode(&f, 0o4755);
        let d = details(w(&f)).await.unwrap().1;
        assert_eq!(d.mode, Some(0o4755));
    }

    #[tokio::test]
    async fn errors_match_stat() {
        let dir = tempfile::tempdir().unwrap();
        let missing = w(&dir.path().join("nope"));
        assert_eq!(
            details(missing).await.unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            details("relative/path".into()).await.unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    #[tokio::test]
    async fn an_unreadable_folder_has_details_but_no_count() {
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("x"), b"").unwrap();
        set_mode(&locked, 0o000);
        let readable = std::fs::read_dir(&locked).is_ok();
        let res = details(w(&locked)).await;
        set_mode(&locked, 0o755);
        let (_, d) = res.unwrap();
        assert_eq!(d.mode, Some(0o000));
        if !readable {
            assert_eq!(d.item_count, None);
        }
    }

    #[tokio::test]
    async fn a_count_that_runs_out_of_time_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..(COUNT_CHECK_EVERY * 2) {
            std::fs::write(dir.path().join(format!("f{i}")), b"").unwrap();
        }
        let (_, d) = details_within(w(dir.path()), Duration::ZERO).await.unwrap();
        assert_eq!(d.item_count, None);
        let (_, d) = details_within(w(dir.path()), Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(d.item_count, Some(COUNT_CHECK_EVERY * 2));
    }

    #[tokio::test]
    async fn keepnet_internal_names_are_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"").unwrap();
        let internal = keepnet_proto::names::TRASH_DIR_NAME;
        std::fs::create_dir(dir.path().join(internal)).unwrap();
        assert_eq!(details(w(dir.path())).await.unwrap().1.item_count, Some(1));
    }

    #[tokio::test]
    async fn a_protected_place_fails_like_stat_and_is_never_counted() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let docs = home.join("Documents");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("secret.txt"), b"x").unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(&docs, outside.join("to-docs")).unwrap();
        let guard = crate::tcc::force_policy_for_tests(&home, false);
        for blocked in [
            w(&docs),
            w(&docs.join("secret.txt")),
            w(&outside.join("to-docs")),
        ] {
            let err = details(blocked.clone()).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::PermissionDenied, "{blocked}");
            let stat = super::super::fs::stat(blocked).await.unwrap_err();
            assert_eq!(err.code, stat.code);
        }
        // The folder holding the link is fine, and counts the link as one.
        let (_, d) = details(w(&outside)).await.unwrap();
        assert_eq!(d.item_count, Some(1));
        // The link itself is an entry that is flagged, and has no count.
        guard.set_granted(true);
        let (_, d) = details(w(&docs)).await.unwrap();
        assert_eq!(d.item_count, Some(1));
    }

    /// A lookup that never returns until `release` is sent to it, counting how
    /// many threads started it and how many are still inside.
    struct Hang {
        started: Arc<std::sync::atomic::AtomicUsize>,
        inside: Arc<std::sync::atomic::AtomicUsize>,
        release: tokio::sync::watch::Sender<bool>,
    }

    impl Hang {
        fn new() -> Hang {
            Hang {
                started: Arc::default(),
                inside: Arc::default(),
                release: tokio::sync::watch::channel(false).0,
            }
        }

        /// Blocks the calling (blocking-pool) thread until released.
        fn block(&self) -> impl Fn() + Send + Sync + 'static {
            let (started, inside) = (Arc::clone(&self.started), Arc::clone(&self.inside));
            let release = self.release.clone();
            move || {
                started.fetch_add(1, Ordering::SeqCst);
                inside.fetch_add(1, Ordering::SeqCst);
                let mut rx = release.subscribe();
                while !*rx.borrow_and_update() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                inside.fetch_sub(1, Ordering::SeqCst);
            }
        }

        fn started(&self) -> usize {
            self.started.load(Ordering::SeqCst)
        }

        async fn until_gone(&self) {
            self.release.send(true).unwrap();
            while self.inside.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    /// A gate where everything is on one mount with `optional` slots for
    /// counts and image sizes, so a test can fill them.
    fn gate_with_optional(optional: usize) -> Arc<Gate> {
        use super::super::gate::{Limits, Mounts};
        Arc::new(Gate::new(
            Mounts::fixed(crate::paths::Flavor::Unix, &["/"]),
            Limits {
                quick: 16,
                long: 32,
                optional,
                global: 100,
            },
        ))
    }

    fn free_optional(env: &Env) -> usize {
        env.gate
            .free(&super::super::gate::MountKey::named("/"), Class::Optional)
    }

    fn hung_counts(hang: &Hang, slots: usize) -> Env {
        let block = hang.block();
        Env {
            gate: gate_with_optional(slots),
            gates: Gates::new(NAME_SLOTS),
            probe: Probe {
                count: Arc::new(move |_: &Path, _, _: &AtomicBool| {
                    block();
                    Some(7)
                }),
                names: Arc::new(names_blocking),
                image: Arc::new(crate::ops::image::dimensions),
            },
            count_budget: Duration::from_millis(20),
            name_budget: NAME_BUDGET,
            image_budget: IMAGE_BUDGET,
        }
    }

    async fn folder() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"").unwrap();
        let wire = w(dir.path());
        (dir, wire)
    }

    #[tokio::test]
    async fn a_hung_count_holds_one_slot_and_never_more_than_the_slots() {
        let (_dir, wire) = folder().await;
        let hang = Hang::new();
        let env = hung_counts(&hang, 2);
        // Every call still answers: the entry and its details, no count.
        for _ in 0..6 {
            let (entry, d) = details_in(&env, wire.clone()).await.unwrap();
            assert_eq!(entry.kind, EntryKind::Dir);
            assert_eq!(d.item_count, None);
            assert!(d.mode.is_some());
        }
        // Only two counts ever got a thread; the other four were skipped.
        assert_eq!(hang.started(), 2);
        assert_eq!(free_optional(&env), 0);
        // The slots come back when the stuck threads end, and counting works.
        hang.until_gone().await;
        while free_optional(&env) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // (The count function waits for the release again: a new call starts
        // exactly one more thread, and answers right away since it's released.)
        let before = hang.started();
        let env = Env {
            count_budget: Duration::from_secs(5),
            ..env
        };
        let (_, d) = details_in(&env, wire).await.unwrap();
        assert_eq!(hang.started(), before + 1);
        assert_eq!(d.item_count, Some(7));
    }

    #[tokio::test]
    async fn stuck_counts_leave_the_other_lookups_working() {
        let (_dir, wire) = folder().await;
        let hang = Hang::new();
        let env = hung_counts(&hang, 1);
        details_in(&env, wire.clone()).await.unwrap();
        assert_eq!(free_optional(&env), 0);
        // A file (no count) and the names still work with the slot taken.
        let file = std::path::Path::new(&wire).join("a");
        let (_, d) = details_in(&env, w(&file)).await.unwrap();
        assert!(d.owner.is_some() && d.group.is_some());
        hang.until_gone().await;
    }

    #[tokio::test]
    async fn hung_name_lookups_fall_back_to_ids_and_are_bounded() {
        let (_dir, wire) = folder().await;
        let hang = Hang::new();
        let block = hang.block();
        let env = Env {
            gate: Gate::system_shared(),
            gates: Gates::new(1),
            probe: Probe {
                count: Arc::new(count_blocking),
                names: Arc::new(move |_, _| {
                    block();
                    (Some("alice".into()), Some("staff".into()))
                }),
                image: Arc::new(crate::ops::image::dimensions),
            },
            count_budget: COUNT_BUDGET,
            name_budget: Duration::from_millis(20),
            image_budget: IMAGE_BUDGET,
        };
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(&wire).unwrap();
        for _ in 0..4 {
            let (_, d) = details_in(&env, wire.clone()).await.unwrap();
            assert_eq!(d.owner, Some(meta.uid().to_string()));
            assert_eq!(d.group, Some(meta.gid().to_string()));
            assert_eq!(d.item_count, Some(1), "the rest of the answer is intact");
        }
        assert_eq!(hang.started(), 1);
        hang.until_gone().await;
    }

    #[tokio::test]
    async fn names_come_from_the_lookup_when_it_answers() {
        let (_dir, wire) = folder().await;
        let env = Env {
            probe: Probe {
                count: Arc::new(count_blocking),
                names: Arc::new(|_, _| (Some("alice".into()), None)),
                image: Arc::new(crate::ops::image::dimensions),
            },
            ..env_with(COUNT_BUDGET)
        };
        let (_, d) = details_in(&env, wire).await.unwrap();
        assert_eq!(d.owner.as_deref(), Some("alice"));
        // A group without a name keeps its id.
        assert!(d.group.as_deref().is_some_and(|g| g.parse::<u32>().is_ok()));
    }

    fn gate_for(mounts: &[&str], quick: usize) -> Arc<Gate> {
        use super::super::gate::{Limits, Mounts};
        Arc::new(Gate::new(
            Mounts::fixed(crate::paths::Flavor::Unix, mounts),
            Limits {
                quick,
                long: 1,
                optional: 1,
                global: 100,
            },
        ))
    }

    #[tokio::test]
    async fn stat_with_every_slot_stuck_is_a_timeout_error_not_a_wait() {
        let (_dir, wire) = folder().await;
        let env = Env {
            gate: gate_for(&["/"], 0),
            ..env_with(COUNT_BUDGET)
        };
        let err = details_in(&env, wire).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
    }

    #[tokio::test]
    async fn stuck_stats_on_one_mount_leave_the_other_mounts_answering() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("mount-a"), dir.path().join("mount-b"));
        for m in [&a, &b] {
            std::fs::create_dir(m).unwrap();
            std::fs::write(m.join("f"), b"x").unwrap();
        }
        let (a, b) = (w(&a), w(&b));
        let gate = gate_for(&["/", &a, &b], 2);
        let env = Env {
            gate: Arc::clone(&gate),
            ..env_with(COUNT_BUDGET)
        };
        // Two lookups on the first mount are stuck inside the kernel.
        let hang = Hang::new();
        let on_a = super::super::gate::Scope::paths_on(&gate, Class::Quick, &[&a]);
        let stuck: Vec<_> = (0..2)
            .map(|_| {
                let block = hang.block();
                gate.spawn(&on_a, block).unwrap()
            })
            .collect();
        while hang.started() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The next lookups there fail at once; the other mount answers.
        for _ in 0..3 {
            let err = details_in(&env, format!("{a}/f")).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::Timeout);
            assert!(err.message.contains(&a), "{}", err.message);
        }
        let (entry, _) = details_in(&env, format!("{b}/f")).await.unwrap();
        assert_eq!(entry.size, 1);
        // When the stuck lookups return, the first mount answers again.
        hang.until_gone().await;
        for h in stuck {
            h.await.unwrap();
        }
        let answered = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if details_in(&env, format!("{a}/f")).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(answered.is_ok(), "the slots never came back");
    }

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend_from_slice(&13u32.to_be_bytes());
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    #[tokio::test]
    async fn an_image_reports_its_pixel_size() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("Photo.PNG");
        std::fs::write(&photo, tiny_png(640, 480)).unwrap();
        let (_, d) = details(w(&photo)).await.unwrap();
        assert_eq!((d.width, d.height), (Some(640), Some(480)));
        // A link to it describes the picture too.
        let link = dir.path().join("link.png");
        symlink(&photo, &link).unwrap();
        let (_, d) = details(w(&link)).await.unwrap();
        assert_eq!((d.width, d.height), (Some(640), Some(480)));
    }

    #[tokio::test]
    async fn files_that_are_not_images_have_no_size_and_cost_no_read() {
        let dir = tempfile::tempdir().unwrap();
        // A PNG's bytes under another extension: never opened for a size.
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, tiny_png(10, 10)).unwrap();
        let (_, d) = details(w(&text)).await.unwrap();
        assert_eq!((d.width, d.height), (None, None));
        // A folder named like an image has none either.
        let folder = dir.path().join("pictures.png");
        std::fs::create_dir(&folder).unwrap();
        let (_, d) = details(w(&folder)).await.unwrap();
        assert_eq!((d.width, d.height), (None, None));
        // The probe is never even asked about either of them.
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        let env = Env {
            probe: Probe {
                count: Arc::new(count_blocking),
                names: Arc::new(names_blocking),
                image: Arc::new(move |_| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Some((1, 1))
                }),
            },
            ..env_with(COUNT_BUDGET)
        };
        for p in [&text, &folder] {
            details_in(&env, w(p)).await.unwrap();
        }
        assert_eq!(asked.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_corrupt_or_empty_image_has_no_size_and_no_error() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("empty.jpg", Vec::new()),
            ("junk.png", b"not really a picture".to_vec()),
            ("cut.gif", b"GIF89a\x01".to_vec()),
            ("cut.png", tiny_png(5, 5)[..14].to_vec()),
        ] {
            let f = dir.path().join(name);
            std::fs::write(&f, bytes).unwrap();
            let (entry, d) = details(w(&f)).await.unwrap();
            assert_eq!(entry.name, name);
            assert_eq!((d.width, d.height), (None, None), "{name}");
            assert!(d.mode.is_some(), "the rest of the answer is intact");
        }
    }

    #[tokio::test]
    async fn a_hung_image_read_is_left_out_and_never_holds_more_than_its_slots() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.png");
        std::fs::write(&photo, tiny_png(3, 4)).unwrap();
        let hang = Hang::new();
        let block = hang.block();
        let env = Env {
            gate: gate_with_optional(2),
            probe: Probe {
                count: Arc::new(count_blocking),
                names: Arc::new(names_blocking),
                image: Arc::new(move |_| {
                    block();
                    Some((3, 4))
                }),
            },
            image_budget: Duration::from_millis(20),
            ..env_with(COUNT_BUDGET)
        };
        for _ in 0..5 {
            let (entry, d) = details_in(&env, w(&photo)).await.unwrap();
            assert_eq!(entry.kind, EntryKind::File);
            assert_eq!((d.width, d.height), (None, None));
            assert!(d.mode.is_some());
        }
        assert_eq!(hang.started(), 2);
        assert_eq!(free_optional(&env), 0);
        hang.until_gone().await;
        while free_optional(&env) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let env = Env {
            image_budget: Duration::from_secs(5),
            ..env
        };
        let (_, d) = details_in(&env, w(&photo)).await.unwrap();
        assert_eq!((d.width, d.height), (Some(3), Some(4)));
    }

    #[tokio::test]
    async fn stuck_image_reads_and_counts_on_one_mount_leave_every_other_mount_alone() {
        use super::super::gate::{Limits, MountKey, Mounts};
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("mount-a"), dir.path().join("mount-b"));
        for m in [&a, &b] {
            std::fs::create_dir(m).unwrap();
            std::fs::write(m.join("p.png"), tiny_png(30, 20)).unwrap();
            std::fs::create_dir(m.join("folder")).unwrap();
            std::fs::write(m.join("folder/x"), b"x").unwrap();
        }
        let (a, b) = (w(&a), w(&b));
        let gate = Arc::new(Gate::new(
            Mounts::fixed(crate::paths::Flavor::Unix, &["/", &a, &b]),
            Limits {
                quick: 16,
                long: 32,
                optional: 2,
                global: 100,
            },
        ));
        // Reads under the first mount hang, as on a dead network drive; the
        // second mount answers.
        let hang = Hang::new();
        let (block_image, block_count) = (hang.block(), hang.block());
        let (on_a_image, on_a_count) = (a.clone(), a.clone());
        let env = Env {
            gate: Arc::clone(&gate),
            probe: Probe {
                count: Arc::new(move |p: &Path, _, _: &AtomicBool| {
                    if p.starts_with(&on_a_count) {
                        block_count();
                    }
                    Some(1)
                }),
                names: Arc::new(names_blocking),
                image: Arc::new(move |p| {
                    if p.starts_with(&on_a_image) {
                        block_image();
                    }
                    Some((30, 20))
                }),
            },
            image_budget: Duration::from_millis(20),
            ..env_with(Duration::from_millis(20))
        };
        // More lookups than the mount has optional slots: each answers without
        // its size or count, and only the slots' worth ever got a thread.
        for i in 0..6 {
            let (_, d) = details_in(&env, format!("{a}/p.png")).await.unwrap();
            assert_eq!((d.width, d.height), (None, None), "{i}");
        }
        for _ in 0..6 {
            let (_, d) = details_in(&env, format!("{a}/folder")).await.unwrap();
            assert_eq!(d.item_count, None);
        }
        assert_eq!(hang.started(), 2);
        assert_eq!(gate.free(&MountKey::named(&a), Class::Optional), 0);
        // The other mount still has its image size and its count.
        let (_, d) = details_in(&env, format!("{b}/p.png")).await.unwrap();
        assert_eq!((d.width, d.height), (Some(30), Some(20)));
        let (_, d) = details_in(&env, format!("{b}/folder")).await.unwrap();
        assert_eq!(d.item_count, Some(1));
        assert_eq!(gate.free(&MountKey::named(&b), Class::Optional), 2);
        // And the first mount's stat (quick slots) never stopped working.
        let (entry, _) = details_in(&env, format!("{a}/p.png")).await.unwrap();
        assert_eq!(entry.name, "p.png");
        hang.until_gone().await;
    }

    #[tokio::test]
    async fn an_image_in_a_protected_place_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let docs = home.join("Documents");
        std::fs::create_dir_all(&docs).unwrap();
        let photo = docs.join("secret.png");
        std::fs::write(&photo, tiny_png(9, 9)).unwrap();
        let guard = crate::tcc::force_policy_for_tests(&home, false);
        // Details itself refuses the path, so there is nothing to read.
        let err = details(w(&photo)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        // With access granted the size is read like anywhere else.
        guard.set_granted(true);
        let (_, d) = details(w(&photo)).await.unwrap();
        assert_eq!((d.width, d.height), (Some(9), Some(9)));
    }
}
