//! mkdir, rename and permanent delete (owner: A1).

use super::fsutil::{entry_for, remove_tree, rename_noreplace, same_entry};
use super::guard;
use super::{Work, WriteCtx};
use crate::ops::io_error;
use keepnet_proto::agent::write::WriteResponse;
use keepnet_proto::{ErrorBody, ErrorCode, names, path};
use std::io;

fn conflict(wire: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::Conflict, format!("already exists: {wire}"))
}

/// Creates one folder; the parent must exist.
pub fn mkdir(ctx: &WriteCtx, wire: &str, work: &Work) -> Result<WriteResponse, ErrorBody> {
    work.check()?;
    let target = ctx.guard.check(wire)?;
    guard::validate_new_name(&target.wire)?;
    match std::fs::create_dir(&target.native) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(conflict(&target.wire)),
        Err(e) => return Err(io_error(&e, &target.wire)),
    }
    if let Some(parent) = target.native.parent() {
        let _ = super::fsutil::sync_dir(parent);
    }
    Ok(WriteResponse::Done {
        entry: entry_for(&target.native, &target.wire)?,
    })
}

/// Renames an entry within its folder. Another entry with the new name is a
/// `conflict`; a change of case only (`a.txt` to `A.txt`) is fine when both
/// names are the same entry, which is how a case-insensitive filesystem
/// answers.
pub fn rename(
    ctx: &WriteCtx,
    wire: &str,
    new_name: &str,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    work.check()?;
    let old = ctx.guard.check(wire)?;
    names::validate_name(new_name, cfg!(windows))
        .map_err(|m| ErrorBody::new(ErrorCode::InvalidRequest, m))?;
    let parent = path::parent(&old.wire)
        .ok_or_else(|| ErrorBody::new(ErrorCode::InvalidRequest, "the root can't be renamed"))?;
    let new = ctx.guard.check(&path::join(parent, new_name))?;
    // The source has to be there (and a rename onto itself changes nothing).
    std::fs::symlink_metadata(&old.native).map_err(|e| io_error(&e, &old.wire))?;
    if old.wire == new.wire {
        return Ok(WriteResponse::Done {
            entry: entry_for(&old.native, &old.wire)?,
        });
    }
    let case_only = path::file_name(&old.wire).to_lowercase() == new_name.to_lowercase();
    let taken = match std::fs::symlink_metadata(&new.native) {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(io_error(&e, &new.wire)),
    };
    let renamed = if taken {
        if case_only && same_entry(&old.native, &new.native) {
            // Two spellings of one entry: a plain rename changes the spelling.
            std::fs::rename(&old.native, &new.native)
        } else {
            return Err(conflict(&new.wire));
        }
    } else {
        rename_noreplace(&old.native, &new.native)
    };
    match renamed {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(conflict(&new.wire)),
        Err(e) => return Err(io_error(&e, &old.wire)),
    }
    if let Some(parent) = new.native.parent() {
        let _ = super::fsutil::sync_dir(parent);
    }
    Ok(WriteResponse::Done {
        entry: entry_for(&new.native, &new.wire)?,
    })
}

/// Deletes permanently (folders with everything in them). A symlink is
/// removed as itself.
pub fn delete(ctx: &WriteCtx, wire: &str, work: &Work) -> Result<WriteResponse, ErrorBody> {
    work.check()?;
    let target = ctx.guard.check(wire)?;
    match remove_tree(&target.native, work) {
        Ok(()) => {}
        Err(_) if work.cancelled() => return Err(work.check().unwrap_err()),
        Err(e) => return Err(io_error(&e, &target.wire)),
    }
    if let Some(parent) = target.native.parent() {
        let _ = super::fsutil::sync_dir(parent);
    }
    Ok(WriteResponse::Ack)
}

#[cfg(test)]
mod tests {
    use super::super::guard::WriteGuard;
    use super::super::trash::TrashConfig;
    use super::super::upload::UploadLocks;
    use super::*;
    use keepnet_proto::EntryKind;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    fn ctx(ro: &[&Path]) -> WriteCtx {
        let ro: Vec<String> = ro.iter().map(|p| p.to_str().unwrap().to_string()).collect();
        WriteCtx {
            guard: WriteGuard::with_case(&ro, false).unwrap(),
            trash: TrashConfig::default(),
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

    fn w(p: &Path) -> String {
        crate::paths::wire(p)
    }

    fn entry(r: Result<WriteResponse, ErrorBody>) -> keepnet_proto::FileEntry {
        match r.unwrap() {
            WriteResponse::Done { entry } => entry,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mkdir_creates_one_folder() {
        let (_d, root) = base();
        let c = ctx(&[]);
        let e = entry(mkdir(&c, &w(&root.join("new")), &Work::new()));
        assert_eq!((e.name.as_str(), e.kind), ("new", EntryKind::Dir));
        assert!(root.join("new").is_dir());
        // Taken: a conflict, whatever is there.
        let err = mkdir(&c, &w(&root.join("new")), &Work::new()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        std::fs::write(root.join("file"), b"x").unwrap();
        let err = mkdir(&c, &w(&root.join("file")), &Work::new()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        // The parent must exist.
        let err = mkdir(&c, &w(&root.join("a/b/c")), &Work::new()).unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        assert!(!root.join("a").exists());
    }

    #[test]
    fn mkdir_refuses_read_only_and_reserved_places() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        // Symlinks need a privilege on Windows.
        #[cfg(unix)]
        symlink(&ro, root.join("link")).unwrap();
        let c = ctx(&[&ro]);
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut places = vec!["ro/new"];
        #[cfg(unix)]
        places.push("link/new");
        for p in places {
            let e = mkdir(&c, &w(&root.join(p)), &Work::new()).unwrap_err();
            assert_eq!(e.code, ErrorCode::ReadOnlyPath, "{p}");
        }
        assert!(std::fs::read_dir(&ro).unwrap().next().is_none());
        let e = mkdir(&c, &w(&root.join(".keepnet-trash")), &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest);
    }

    #[test]
    fn mkdir_validates_the_new_name() {
        let (_d, root) = base();
        let c = ctx(&[]);
        for bad in ["bad\u{1}name".to_string(), "x".repeat(300)] {
            let e = mkdir(&c, &w(&root.join(&bad)), &Work::new()).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidRequest, "{bad:?}");
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn rename_moves_within_the_folder() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::write(root.join("a.txt"), b"data").unwrap();
        let e = entry(rename(&c, &w(&root.join("a.txt")), "b.txt", &Work::new()));
        assert_eq!((e.name.as_str(), e.size), ("b.txt", 4));
        assert_eq!(e.path, w(&root.join("b.txt")));
        assert!(!root.join("a.txt").exists());
        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"data");
        // Folders too.
        std::fs::create_dir(root.join("d")).unwrap();
        let e = entry(rename(&c, &w(&root.join("d")), "e", &Work::new()));
        assert_eq!(e.kind, EntryKind::Dir);
    }

    #[test]
    fn rename_never_replaces_another_entry() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::write(root.join("a"), b"A").unwrap();
        std::fs::write(root.join("b"), b"B").unwrap();
        std::fs::create_dir(root.join("dir")).unwrap();
        for target in ["b", "dir"] {
            let e = rename(&c, &w(&root.join("a")), target, &Work::new()).unwrap_err();
            assert_eq!(e.code, ErrorCode::Conflict, "{target}");
        }
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"A");
        assert_eq!(std::fs::read(root.join("b")).unwrap(), b"B");
        // A hard link to the same file isn't "the same entry by another
        // case": it is another name, and it stays untouched.
        std::fs::hard_link(root.join("a"), root.join("a-link")).unwrap();
        let e = rename(&c, &w(&root.join("a")), "a-link", &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Conflict);
        assert!(root.join("a").exists() && root.join("a-link").exists());
    }

    #[test]
    fn rename_to_its_own_name_changes_nothing() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::write(root.join("a"), b"A").unwrap();
        let e = entry(rename(&c, &w(&root.join("a")), "a", &Work::new()));
        assert_eq!(e.name, "a");
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"A");
    }

    #[test]
    fn rename_validates_the_new_name() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::write(root.join("a"), b"A").unwrap();
        for bad in [
            "",
            "..",
            ".",
            "x/y",
            ".keepnet-trash",
            ".keepnet-partial-1",
            "a\0b",
        ] {
            let e = rename(&c, &w(&root.join("a")), bad, &Work::new()).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidRequest, "{bad:?}");
        }
        assert!(root.join("a").exists());
        // The source must exist.
        let e = rename(&c, &w(&root.join("gone")), "x", &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
    }

    #[test]
    fn rename_checks_read_only_for_source_and_destination() {
        let (_d, root) = base();
        let ro = root.join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::write(ro.join("a"), b"A").unwrap();
        std::fs::write(root.join("open"), b"O").unwrap();
        let c = ctx(&[&ro]);
        let e = rename(&c, &w(&ro.join("a")), "b", &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ReadOnlyPath);
        // The read-only folder itself can't be renamed either (and neither
        // can its parent, which holds it).
        let e = rename(&c, &w(&ro), "ro2", &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ReadOnlyPath);
        let e = rename(&c, &w(&root), "other", &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ReadOnlyPath);
        assert!(ro.join("a").exists());
    }

    // Unix-only: needs symlinks, a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn a_symlink_is_renamed_as_itself() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::write(root.join("target"), b"T").unwrap();
        symlink(root.join("target"), root.join("l")).unwrap();
        let e = entry(rename(&c, &w(&root.join("l")), "l2", &Work::new()));
        assert!(e.is_symlink);
        assert!(root.join("target").exists());
        assert!(std::fs::symlink_metadata(root.join("l2")).is_ok());
    }

    // Unix-only: needs symlinks, a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn delete_removes_files_folders_and_links_but_not_what_links_point_to() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::create_dir_all(root.join("tree/sub")).unwrap();
        std::fs::write(root.join("tree/sub/f"), b"x").unwrap();
        std::fs::create_dir(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/keep"), b"k").unwrap();
        symlink(root.join("outside"), root.join("tree/link")).unwrap();
        assert_eq!(
            delete(&c, &w(&root.join("tree")), &Work::new()).unwrap(),
            WriteResponse::Ack
        );
        assert!(!root.join("tree").exists());
        assert!(root.join("outside/keep").exists());
        // A link on its own.
        symlink(root.join("outside"), root.join("l")).unwrap();
        delete(&c, &w(&root.join("l")), &Work::new()).unwrap();
        assert!(root.join("outside/keep").exists());
        // Missing.
        let e = delete(&c, &w(&root.join("nope")), &Work::new()).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
    }

    #[test]
    fn delete_respects_read_only_paths_and_the_root() {
        let (_d, root) = base();
        let ro = root.join("data/ro");
        std::fs::create_dir_all(&ro).unwrap();
        std::fs::write(ro.join("f"), b"x").unwrap();
        // Symlinks need a privilege on Windows.
        #[cfg(unix)]
        symlink(&ro, root.join("link")).unwrap();
        let c = ctx(&[&ro]);
        for p in [
            "data/ro",
            "data/ro/f",
            #[cfg(unix)]
            "link/f",
            "data",
            "",
        ] {
            let target = if p.is_empty() {
                "/".to_string()
            } else {
                w(&root.join(p))
            };
            assert!(delete(&c, &target, &Work::new()).is_err(), "{p}");
        }
        assert!(ro.join("f").exists());
        // Deleting the link itself leaves the folder alone.
        #[cfg(unix)]
        {
            delete(&c, &w(&root.join("link")), &Work::new()).unwrap();
            assert!(ro.join("f").exists());
        }
    }

    #[test]
    fn delete_can_be_cancelled() {
        let (_d, root) = base();
        let c = ctx(&[]);
        std::fs::create_dir(root.join("t")).unwrap();
        std::fs::write(root.join("t/f"), b"x").unwrap();
        let work = Work::new();
        work.cancel();
        let e = delete(&c, &w(&root.join("t")), &work).unwrap_err();
        assert_eq!(e.code, ErrorCode::Cancelled);
        assert!(root.join("t/f").exists());
    }
}
