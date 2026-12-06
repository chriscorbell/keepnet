//! Picking a destination under a `ConflictMode` (owner: A1).

use super::fsutil::entry_for;
use super::guard::Checked;
use super::{Work, WriteCtx, trash};
use crate::ops::io_error;
use keepnet_proto::api::ConflictMode;
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry, names, path};
use std::path::PathBuf;

/// How many numbered names `keep_both` tries before giving up.
const MAX_NUMBERED: u32 = 10_000;

/// Where the new item may go.
#[derive(Debug)]
pub enum Target {
    /// Nothing is there (any existing item was trashed for `replace`, or a
    /// numbered name was picked for `keep_both`). Still write with
    /// [`super::fsutil::rename_noreplace`]: another process may race.
    Free { wire: String, native: PathBuf },
    /// Taken and the mode was `ask`.
    Conflict(FileEntry),
    /// Taken and the mode was `skip`.
    Skip(FileEntry),
}

/// Resolves `dest` (already checked) for a new item. `is_dir` says what the
/// incoming item is (numbered names don't split a folder's "extension").
/// `replace` trashes the existing item with [`super::trash::trash_checked`]
/// (so it fails with `cannot_trash` when there is no trash there).
pub fn resolve(
    ctx: &WriteCtx,
    dest: &Checked,
    mode: ConflictMode,
    is_dir: bool,
    work: &Work,
) -> Result<Target, ErrorBody> {
    work.check()?;
    if !exists(dest)? {
        return Ok(free(dest));
    }
    match mode {
        ConflictMode::Ask => Ok(Target::Conflict(entry_for(&dest.native, &dest.wire)?)),
        ConflictMode::Skip => Ok(Target::Skip(entry_for(&dest.native, &dest.wire)?)),
        ConflictMode::Replace => {
            trash::trash_checked(ctx, dest, work)?;
            Ok(free(dest))
        }
        ConflictMode::KeepBoth => keep_both(ctx, dest, is_dir, work),
    }
}

fn free(dest: &Checked) -> Target {
    Target::Free {
        wire: dest.wire.clone(),
        native: dest.native.clone(),
    }
}

/// Whether anything (a symlink included, even a dangling one) has this name.
fn exists(dest: &Checked) -> Result<bool, ErrorBody> {
    match std::fs::symlink_metadata(&dest.native) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(&e, &dest.wire)),
    }
}

fn keep_both(
    ctx: &WriteCtx,
    dest: &Checked,
    is_dir: bool,
    work: &Work,
) -> Result<Target, ErrorBody> {
    let name = path::file_name(&dest.wire);
    let parent = path::parent(&dest.wire).unwrap_or("/");
    for n in 1..=MAX_NUMBERED {
        work.check()?;
        let candidate = names::numbered_name(name, n, is_dir);
        let wire = path::join(parent, &candidate);
        // The guard resolves the path afresh: the numbered name is a new
        // path like any other.
        let checked = ctx.guard.check(&wire)?;
        if !exists(&checked)? {
            return Ok(free(&checked));
        }
    }
    Err(ErrorBody::new(
        ErrorCode::Conflict,
        format!("no free name for {} after {MAX_NUMBERED} tries", dest.wire),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::guard::WriteGuard;
    use super::super::trash::TrashConfig;
    use super::super::upload::UploadLocks;
    use super::*;
    use std::path::Path;

    fn ctx(trash: TrashConfig, ro: &[String]) -> WriteCtx {
        WriteCtx {
            guard: WriteGuard::with_case(ro, false).unwrap(),
            trash,
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Default::default(),
        }
    }

    fn base() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        (d, root)
    }

    fn checked(ctx: &WriteCtx, p: &Path) -> Checked {
        ctx.guard.check(&crate::paths::wire(p)).unwrap()
    }

    fn free_wire(t: Target) -> String {
        match t {
            Target::Free { wire, .. } => wire,
            other => panic!("expected a free target, got {other:?}"),
        }
    }

    #[test]
    fn a_free_name_is_free_in_every_mode() {
        let (_d, root) = base();
        let c = ctx(TrashConfig::default(), &[]);
        let dest = checked(&c, &root.join("new.txt"));
        for mode in [
            ConflictMode::Ask,
            ConflictMode::Skip,
            ConflictMode::Replace,
            ConflictMode::KeepBoth,
        ] {
            let t = resolve(&c, &dest, mode, false, &Work::new()).unwrap();
            assert_eq!(free_wire(t), dest.wire, "{mode:?}");
        }
    }

    #[test]
    fn ask_and_skip_report_the_existing_entry() {
        let (_d, root) = base();
        let c = ctx(TrashConfig::default(), &[]);
        std::fs::write(root.join("a.txt"), b"abc").unwrap();
        let dest = checked(&c, &root.join("a.txt"));
        match resolve(&c, &dest, ConflictMode::Ask, false, &Work::new()).unwrap() {
            Target::Conflict(e) => assert_eq!((e.name.as_str(), e.size), ("a.txt", 3)),
            other => panic!("{other:?}"),
        }
        match resolve(&c, &dest, ConflictMode::Skip, false, &Work::new()).unwrap() {
            Target::Skip(e) => assert_eq!(e.path, dest.wire),
            other => panic!("{other:?}"),
        }
        // Nothing changed.
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"abc");
    }

    // Unix-only: needs symlinks, a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_counts_as_taken() {
        let (_d, root) = base();
        let c = ctx(TrashConfig::default(), &[]);
        std::os::unix::fs::symlink(root.join("nowhere"), root.join("l")).unwrap();
        let dest = checked(&c, &root.join("l"));
        assert!(matches!(
            resolve(&c, &dest, ConflictMode::Ask, false, &Work::new()).unwrap(),
            Target::Conflict(_)
        ));
    }

    #[test]
    fn keep_both_picks_the_first_free_numbered_name() {
        let (_d, root) = base();
        let c = ctx(TrashConfig::default(), &[]);
        std::fs::write(root.join("report.pdf"), b"0").unwrap();
        let dest = checked(&c, &root.join("report.pdf"));
        let t = resolve(&c, &dest, ConflictMode::KeepBoth, false, &Work::new()).unwrap();
        assert_eq!(
            free_wire(t),
            format!("{}/report (1).pdf", crate::paths::wire(&root))
        );
        std::fs::write(root.join("report (1).pdf"), b"1").unwrap();
        std::fs::write(root.join("report (3).pdf"), b"3").unwrap();
        let t = resolve(&c, &dest, ConflictMode::KeepBoth, false, &Work::new()).unwrap();
        assert_eq!(
            free_wire(t),
            format!("{}/report (2).pdf", crate::paths::wire(&root))
        );
        // Folders keep their whole name.
        std::fs::create_dir(root.join("v1.2")).unwrap();
        let dir = checked(&c, &root.join("v1.2"));
        let t = resolve(&c, &dir, ConflictMode::KeepBoth, true, &Work::new()).unwrap();
        assert_eq!(
            free_wire(t),
            format!("{}/v1.2 (1)", crate::paths::wire(&root))
        );
    }

    #[test]
    fn keep_both_refuses_numbered_names_inside_read_only_paths() {
        // A numbered name is checked like any other path.
        let (_d, root) = base();
        let c = ctx(TrashConfig::default(), &[]);
        std::fs::write(root.join("a.txt"), b"0").unwrap();
        let dest = checked(&c, &root.join("a.txt"));
        let guarded = ctx(
            TrashConfig::default(),
            &[format!("{}/a (1).txt", crate::paths::wire(&root))],
        );
        let e = resolve(&guarded, &dest, ConflictMode::KeepBoth, false, &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ReadOnlyPath);
    }

    #[test]
    fn replace_trashes_the_existing_item_first() {
        let (_d, root) = base();
        let work_root = root.join("files");
        std::fs::create_dir(&work_root).unwrap();
        let trash_cfg = TrashConfig {
            roots: vec![root.clone()],
            home: None,
            roots_only: true,
        };
        let c = ctx(trash_cfg, &[]);
        std::fs::write(work_root.join("a.txt"), b"old").unwrap();
        let dest = checked(&c, &work_root.join("a.txt"));
        let t = resolve(&c, &dest, ConflictMode::Replace, false, &Work::new()).unwrap();
        assert_eq!(free_wire(t), dest.wire);
        assert!(!work_root.join("a.txt").exists());
        // The old item is in the trash, not gone.
        let trashed: Vec<_> = std::fs::read_dir(root.join(".keepnet-trash"))
            .unwrap()
            .collect();
        assert_eq!(trashed.len(), 1);
    }

    #[test]
    fn replace_without_a_trash_fails_and_keeps_the_item() {
        let (_d, root) = base();
        let c = ctx(
            TrashConfig {
                roots: vec![],
                home: None,
                roots_only: true,
            },
            &[],
        );
        std::fs::write(root.join("a.txt"), b"old").unwrap();
        let dest = checked(&c, &root.join("a.txt"));
        let e = resolve(&c, &dest, ConflictMode::Replace, false, &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::CannotTrash);
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"old");
    }

    #[test]
    fn a_cancelled_request_resolves_nothing() {
        let (_d, root) = base();
        let c = ctx(TrashConfig::default(), &[]);
        let dest = checked(&c, &root.join("x"));
        let w = Work::new();
        w.cancel();
        let e = resolve(&c, &dest, ConflictMode::Ask, false, &w).unwrap_err();
        assert_eq!(e.code, ErrorCode::Cancelled);
    }
}
