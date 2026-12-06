//! `Details`: a `Stat` plus what the Details pane shows (creation time, owner,
//! permissions, a folder's item count).

use super::io_error;
use crate::paths::{self, Target};
use keepnet_proto::fs::EntryDetails;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileEntry, path};
use std::fs::Metadata;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How long counting a folder's entries may take. A huge or slow folder (or a
/// network mount that stalls) is left without a count rather than slowing the
/// pane down.
pub const COUNT_BUDGET: Duration = Duration::from_secs(2);

/// How many entries are read between looks at the clock.
const COUNT_CHECK_EVERY: u64 = 256;

/// `Details`: the entry exactly as `Stat` reports it, and its details.
pub async fn details(wire: String) -> Result<(FileEntry, EntryDetails), ErrorBody> {
    details_within(wire, COUNT_BUDGET).await
}

async fn details_within(
    wire: String,
    budget: Duration,
) -> Result<(FileEntry, EntryDetails), ErrorBody> {
    // The protected-place check looks at links on disk, which can hang on a
    // dead network mount: it runs on the blocking pool with the metadata.
    let (entry, mut details, count_native) =
        tokio::task::spawn_blocking(move || metadata_blocking(&paths::resolve_checked(&wire)?))
            .await
            .map_err(|e| {
                ErrorBody::new(ErrorCode::Internal, format!("details task failed: {e}"))
            })??;
    if let Some(native) = count_native {
        details.item_count = count_entries(native, budget).await;
    }
    Ok((entry, details))
}

/// The entry, the details that come from its metadata, and the native path of
/// a folder whose entries should be counted.
type Gathered = (FileEntry, EntryDetails, Option<std::path::PathBuf>);

fn metadata_blocking(target: &Target) -> Result<Gathered, ErrorBody> {
    let (wire, native) = match target {
        Target::VirtualRoot => {
            let entry = FileEntry::new("", "/", EntryKind::Dir, 0);
            return Ok((entry, EntryDetails::default(), None));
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
    let details = details_of(&described);
    let count = (entry.kind == EntryKind::Dir
        && !entry.unreadable
        && crate::tcc::blocked_native(native).is_none())
    .then(|| native.to_path_buf());
    Ok((entry, details, count))
}

/// The fields the OS reports for `meta` (everything but the item count).
fn details_of(meta: &Metadata) -> EntryDetails {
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
    {
        use std::os::unix::fs::MetadataExt;
        details.mode = Some(meta.mode() & 0o7777);
        let (uid, gid) = (meta.uid(), meta.gid());
        details.owner = Some(crate::sysuser::uid_name(uid).unwrap_or_else(|| uid.to_string()));
        details.group = Some(crate::sysuser::gid_name(gid).unwrap_or_else(|| gid.to_string()));
    }
    details
}

/// How many entries `native` holds directly (hidden ones included, Keepnet's
/// own names and names a listing would skip left out, so the count matches
/// the listing). `None` when it can't be read or doesn't finish within
/// `budget`.
async fn count_entries(native: std::path::PathBuf, budget: Duration) -> Option<u64> {
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    let work = tokio::task::spawn_blocking(move || count_blocking(&native, budget, &stop));
    match tokio::time::timeout(budget + Duration::from_millis(250), work).await {
        Ok(Ok(count)) => count,
        // A stalled read can't be interrupted; tell the loop to stop if it
        // ever wakes up, and move on without a count.
        _ => {
            cancel.store(true, Ordering::Relaxed);
            None
        }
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
}
