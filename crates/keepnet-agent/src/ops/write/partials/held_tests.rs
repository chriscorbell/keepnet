//! Held items: the user's own file or folder, staged under a partial name by
//! a move with `replace`. A crash is simulated by journaling the item, leaving
//! it staged, and opening the journal again as a new process would.

use super::super::guard::WriteGuard;
use super::super::trash::TrashConfig;
use super::super::upload::UploadLocks;
use super::*;
use std::fs;
#[cfg(unix)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

const STAGED: &str = ".keepnet-partial-00000000000000aa";

struct Area {
    _dir: tempfile::TempDir,
    /// The folder the item came from.
    a: PathBuf,
    /// The folder it was being moved to (and where it is staged).
    b: PathBuf,
    journal_file: PathBuf,
}

fn area() -> Area {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let (a, b) = (base.join("files/a"), base.join("files/b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::create_dir_all(base.join("state")).unwrap();
    let journal_file = base.join("state").join(JOURNAL_FILE);
    Area {
        _dir: dir,
        a,
        b,
        journal_file,
    }
}

impl Area {
    fn staged(&self) -> PathBuf {
        self.b.join(STAGED)
    }

    fn open(&self) -> PartialJournal {
        PartialJournal::open(&self.journal_file, GRACE)
    }

    /// The process that staged `name` for a move from `a` to `b` and died:
    /// the entry is journaled and the item sits at the staged name.
    fn crash_with(&self, name: &str, shape: Shape) {
        let journal = self.open();
        assert!(journal.record_held(
            &self.staged(),
            &self.a.join(name),
            &self.b.join(name),
            shape
        ));
        match shape {
            Shape::Dir => {
                fs::create_dir(self.staged()).unwrap();
                fs::write(self.staged().join("inner.txt"), b"mine").unwrap();
            }
            _ => fs::write(self.staged(), b"mine").unwrap(),
        }
    }

    fn crash(&self, name: &str) {
        self.crash_with(name, Shape::File);
    }

    /// A new process starts: the journal is read again and recovery runs.
    fn restart(&self, read_only: &[&Path]) -> (PartialJournal, HeldCounts) {
        let ro: Vec<String> = read_only
            .iter()
            .map(|p| p.to_str().unwrap().to_string())
            .collect();
        let journal = self.open();
        let counts = journal.recover_held(&WriteGuard::with_case(&ro, false).unwrap());
        (journal, counts)
    }

    fn assert_no_entries_left(&self) {
        assert!(self.open().is_empty(), "the journal still has entries");
    }
}

#[test]
fn a_staged_item_goes_back_to_its_origin() {
    let a = area();
    // The old destination item is still there: the crash was before the trash.
    fs::write(a.b.join("doc.txt"), b"old").unwrap();
    a.crash("doc.txt");
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(counts.recovered(), 1);
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"mine");
    assert_eq!(fs::read(a.b.join("doc.txt")).unwrap(), b"old");
    assert!(!a.staged().exists());
    assert!(journal.is_empty());
    drop(journal);
    a.assert_no_entries_left();
}

#[test]
fn a_staged_folder_goes_back_to_its_origin_too() {
    let a = area();
    a.crash_with("tree", Shape::Dir);
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(fs::read(a.a.join("tree/inner.txt")).unwrap(), b"mine");
    assert!(!a.staged().exists());
    assert!(journal.is_empty());
}

#[test]
fn the_origin_is_preferred_even_when_the_destination_is_free() {
    // The crash came after the old item was trashed: both places are free.
    // Undoing the staging rename is the one step that is safe whatever else
    // happened, so the item goes back to where the user last saw it.
    let a = area();
    a.crash("doc.txt");
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"mine");
    assert!(!a.b.join("doc.txt").exists());
}

#[test]
fn when_the_origin_is_taken_the_move_is_finished_at_the_destination() {
    let a = area();
    fs::write(a.a.join("doc.txt"), b"someone else's").unwrap();
    a.crash("doc.txt");
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.to_dest, 1);
    assert_eq!(fs::read(a.b.join("doc.txt")).unwrap(), b"mine");
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"someone else's");
    assert!(!a.staged().exists());
    assert!(journal.is_empty());
}

#[test]
fn when_both_places_are_taken_it_gets_a_visible_recovered_name() {
    let a = area();
    fs::write(a.a.join("doc.txt"), b"theirs a").unwrap();
    fs::write(a.b.join("doc.txt"), b"theirs b").unwrap();
    a.crash("doc.txt");
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.renamed, 1);
    assert_eq!(
        fs::read(a.a.join("doc (recovered).txt")).unwrap(),
        b"mine",
        "next to the origin, with the extension kept"
    );
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"theirs a");
    assert_eq!(fs::read(a.b.join("doc.txt")).unwrap(), b"theirs b");
    assert!(!a.staged().exists());
    assert!(journal.is_empty());
    drop(journal);

    // Again: the first recovered name is taken, so the next one is used.
    a.crash("doc.txt");
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.renamed, 1);
    assert_eq!(
        fs::read(a.a.join("doc (recovered 2).txt")).unwrap(),
        b"mine"
    );
    assert!(a.a.join("doc (recovered).txt").exists());
}

#[test]
fn a_folder_with_nothing_free_is_recovered_under_a_visible_name() {
    let a = area();
    fs::create_dir(a.a.join("tree")).unwrap();
    fs::create_dir(a.b.join("tree")).unwrap();
    a.crash_with("tree", Shape::Dir);
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.renamed, 1);
    assert_eq!(
        fs::read(a.a.join("tree (recovered)/inner.txt")).unwrap(),
        b"mine"
    );
}

#[test]
fn a_read_only_origin_is_not_written_to() {
    let a = area();
    // The config changed since the move started: the origin's folder is now
    // read-only. The destination's folder (where the item is staged) isn't.
    a.crash("doc.txt");
    let (journal, counts) = a.restart(&[&a.a]);
    assert_eq!(counts.to_dest, 1, "{counts:?}");
    assert_eq!(fs::read(a.b.join("doc.txt")).unwrap(), b"mine");
    assert!(!a.a.join("doc.txt").exists());
    assert!(journal.is_empty());
    drop(journal);

    // With the destination taken as well, it gets a recovered name next to
    // the destination instead (the origin's folder is never used).
    fs::remove_file(a.b.join("doc.txt")).unwrap();
    fs::write(a.b.join("doc.txt"), b"theirs").unwrap();
    a.crash("doc.txt");
    let (_, counts) = a.restart(&[&a.a]);
    assert_eq!(counts.renamed, 1, "{counts:?}");
    assert_eq!(fs::read(a.b.join("doc (recovered).txt")).unwrap(), b"mine");
    assert_eq!(fs::read_dir(&a.a).unwrap().count(), 0);
}

#[test]
fn a_staged_item_under_a_read_only_path_waits_for_the_next_start() {
    let a = area();
    a.crash("doc.txt");
    let (journal, counts) = a.restart(&[&a.b]);
    assert_eq!(counts.kept, 1);
    assert_eq!(counts.recovered(), 0);
    assert_eq!(fs::read(a.staged()).unwrap(), b"mine");
    assert!(journal.contains(&a.staged()));
    drop(journal);
    // The entry survives a rewrite, and is recovered once the path is writable.
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"mine");
}

// Unix-only: needs symlinks, a privilege on Windows.
#[cfg(unix)]
#[test]
fn an_item_of_another_shape_than_journaled_is_still_given_back() {
    // The staged name is random, so whatever is there is the user's item,
    // even if it isn't the shape that was journaled (it was swapped, or the
    // source changed between the request's look and the rename).
    let a = area();
    let outside = a.a.join("outside.txt");
    fs::write(&outside, b"not ours").unwrap();
    a.crash("doc.txt");
    fs::remove_file(a.staged()).unwrap();
    symlink(&outside, a.staged()).unwrap();
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(counts.dropped, 0);
    // The link itself moved; what it points at wasn't touched.
    assert!(!a.staged().exists());
    assert!(
        fs::symlink_metadata(a.a.join("doc.txt"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(fs::read(&outside).unwrap(), b"not ours");
    assert!(journal.is_empty());

    // A folder recorded, a file there now.
    a.crash_with("tree", Shape::Dir);
    fs::remove_dir_all(a.staged()).unwrap();
    fs::write(a.staged(), b"a file").unwrap();
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(fs::read(a.a.join("tree")).unwrap(), b"a file");
    assert!(!a.staged().exists());
}

#[test]
fn an_entry_without_origin_or_destination_is_kept() {
    let a = area();
    fs::write(a.staged(), b"mine").unwrap();
    let line = format!(
        r#"{{"op":"add","path":{},"kind":"held","shape":"file","at":1}}"#,
        serde_json::to_string(a.staged().to_str().unwrap()).unwrap()
    );
    fs::write(&a.journal_file, format!("{line}\n")).unwrap();
    for _ in 0..2 {
        let (journal, counts) = a.restart(&[]);
        assert_eq!(counts.kept, 1);
        assert_eq!(counts.dropped, 0);
        assert!(journal.contains(&a.staged()));
        assert_eq!(fs::read(a.staged()).unwrap(), b"mine");
    }
}

// Unix-only: needs symlinks, a privilege on Windows.
#[cfg(unix)]
#[test]
fn a_staged_link_is_given_back_as_a_link() {
    let a = area();
    let journal = a.open();
    assert!(journal.record_held(
        &a.staged(),
        &a.a.join("shortcut"),
        &a.b.join("shortcut"),
        Shape::Link
    ));
    symlink("../elsewhere", a.staged()).unwrap();
    drop(journal);
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    let back = a.a.join("shortcut");
    assert!(fs::symlink_metadata(&back).unwrap().is_symlink());
    assert_eq!(fs::read_link(&back).unwrap(), Path::new("../elsewhere"));
}

#[test]
fn an_entry_whose_item_is_gone_is_dropped() {
    // The crash came after the final rename but before the entry was forgotten.
    let a = area();
    a.crash("doc.txt");
    fs::rename(a.staged(), a.b.join("doc.txt")).unwrap();
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.dropped, 1);
    assert_eq!(counts.recovered(), 0);
    assert_eq!(fs::read(a.b.join("doc.txt")).unwrap(), b"mine");
    assert!(journal.is_empty());
}

#[test]
fn a_held_item_is_never_swept() {
    let a = area();
    a.crash("doc.txt");
    // The local sweep at startup.
    let journal = a.open();
    let guard = WriteGuard::with_case(&[], false).unwrap();
    assert_eq!(journal.sweep_inherited_local(&guard), (0, 0));
    assert!(a.staged().exists());
    // The sweep by id, long after the grace period, with no live ids at all.
    let ctx = WriteCtx {
        guard,
        trash: TrashConfig::default(),
        uploads: UploadLocks::default(),
        receipts: Default::default(),
        partials: Arc::new(journal),
    };
    let counts = sweep_blocking(&ctx, &HashSet::new(), &HashSet::new(), i64::MAX / 2);
    assert_eq!(counts, SweepCounts::default());
    assert!(a.staged().exists());
    assert!(ctx.partials.contains(&a.staged()));
    // Only recovery moves it.
    let counts = ctx
        .partials
        .recover_held(&WriteGuard::with_case(&[], false).unwrap());
    assert_eq!(counts.to_origin, 1);
    assert!(!a.staged().exists());
}

#[test]
fn journal_lines_from_a_newer_agent_are_kept_and_never_acted_on() {
    let a = area();
    // An item the future format owns, at a partial name.
    let theirs = a.b.join(".keepnet-partial-ffffffffffffffff");
    fs::write(&theirs, b"future").unwrap();
    let future_add = format!(
        r#"{{"op":"add","path":{},"kind":"quarantine","shape":"file","at":1,"extra":{{"k":[1,2]}}}}"#,
        serde_json::to_string(theirs.to_str().unwrap()).unwrap()
    );
    let future_op = r#"{"op":"note","path":"/somewhere/else","text":"hi"}"#;
    let removed_later = r#"{"op":"add","path":"/gone/soon","kind":"quarantine","shape":"dir","at":2}
{"op":"del","path":"/gone/soon"}"#;
    fs::write(
        &a.journal_file,
        format!("{future_add}\n{future_op}\n{removed_later}\n{{\"torn"),
    )
    .unwrap();

    // Several starts in a row: the lines survive every rewrite, the torn one
    // and the removed one don't, and nothing is removed from disk.
    for _ in 0..3 {
        let journal = a.open();
        assert!(journal.is_empty(), "unknown lines aren't live entries");
        let guard = WriteGuard::with_case(&[], false).unwrap();
        assert_eq!(journal.recover_held(&guard), HeldCounts::default());
        assert_eq!(journal.sweep_inherited_local(&guard), (0, 0));
        let ctx = WriteCtx {
            guard,
            trash: TrashConfig::default(),
            uploads: UploadLocks::default(),
            receipts: Default::default(),
            partials: Arc::new(journal),
        };
        let counts = sweep_blocking(&ctx, &HashSet::new(), &HashSet::new(), i64::MAX / 2);
        assert_eq!(counts, SweepCounts::default());
        assert_eq!(fs::read(&theirs).unwrap(), b"future");
    }
    let text = fs::read_to_string(&a.journal_file).unwrap();
    assert!(text.lines().any(|l| l == future_add), "{text}");
    assert!(text.lines().any(|l| l == future_op), "{text}");
    assert!(!text.contains("/gone/soon") && !text.contains("torn"));

    // New entries are added next to them, and a removal for a known path
    // of theirs drops it.
    let journal = a.open();
    journal.record(
        &a.b.join(".keepnet-partial-0000000000000001"),
        &Owner::Local,
        Shape::File,
    );
    journal.forget(&theirs);
    drop(journal);
    let text = fs::read_to_string(&a.journal_file).unwrap();
    assert!(text.lines().any(|l| l == future_op));
}

// Unix-only: needs POSIX calls.
#[cfg(unix)]
#[test]
fn a_held_entry_survives_other_journal_traffic() {
    // Uploads and scratch copies come and go; compaction keeps the held entry.
    let a = area();
    let journal = a.open();
    assert!(journal.record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    fs::write(a.staged(), b"mine").unwrap();
    for i in 0..400 {
        let p = a.b.join(format!(".keepnet-partial-ff{i:014x}"));
        journal.record(&p, &Owner::Local, Shape::File);
        journal.forget(&p);
    }
    drop(journal);
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"mine");
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[test]
fn a_journal_that_cannot_be_written_refuses_to_hold_anything() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let a = area();
    let journal = a.open();
    // A file that can't be appended to, and no open handle left over.
    fs::set_permissions(&a.journal_file, fs::Permissions::from_mode(0o444)).unwrap();
    journal.lock().writer = None;
    assert!(!journal.record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    // A journal that is memory-only by design has nothing to lose.
    assert!(PartialJournal::in_memory().record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
}

#[test]
fn an_unreadable_line_for_a_held_path_does_not_remove_the_held_entry() {
    let a = area();
    let journal = a.open();
    assert!(journal.record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    fs::write(a.staged(), b"mine").unwrap();
    drop(journal);
    // A line from a newer format about the same path, after the held line.
    let future = format!(
        r#"{{"op":"add","path":{},"kind":"quarantine","shape":"file","at":9}}"#,
        serde_json::to_string(a.staged().to_str().unwrap()).unwrap()
    );
    let mut text = fs::read_to_string(&a.journal_file).unwrap();
    text.push_str(&future);
    text.push('\n');
    fs::write(&a.journal_file, text).unwrap();

    // It survives several rewrites, and the item is still given back.
    for _ in 0..2 {
        let journal = a.open();
        assert!(journal.contains(&a.staged()));
    }
    let text = fs::read_to_string(&a.journal_file).unwrap();
    assert!(text.lines().any(|l| l == future), "{text}");
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"mine");
}

#[test]
fn a_held_line_after_a_torn_fragment_is_not_lost() {
    // A crash (or a full disk) left a fragment with no newline; the next
    // append must not be glued onto it.
    let a = area();
    let first = a.b.join(".keepnet-partial-00000000000000bb");
    let line = format!(
        r#"{{"op":"add","path":{},"kind":"local","shape":"file","at":1}}"#,
        serde_json::to_string(first.to_str().unwrap()).unwrap()
    );
    fs::write(&a.journal_file, format!("{line}\n{{\"op\":\"add\",\"pa")).unwrap();
    // Opened without a rewrite, as after an unreadable read: the fragment is
    // still in the file when the append happens.
    let journal =
        PartialJournal::build(Some(a.journal_file.clone()), GRACE, HashMap::new(), vec![]);
    assert!(journal.record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    fs::write(a.staged(), b"mine").unwrap();
    drop(journal);
    let (journal, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1, "the held entry was lost");
    assert_eq!(fs::read(a.a.join("doc.txt")).unwrap(), b"mine");
    assert!(!journal.contains(&a.staged()));
    // The line before the fragment is still there.
    assert!(journal.contains(&first));
}

// Unix-only: needs POSIX calls.
#[cfg(unix)]
#[test]
fn a_failed_write_does_not_glue_the_next_line_on() {
    let a = area();
    let journal = a.open();
    journal.record(
        &a.b.join(".keepnet-partial-00000000000000cc"),
        &Owner::Local,
        Shape::File,
    );
    // Simulate what a failed write_all leaves: a fragment, and the flag.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&a.journal_file)
            .unwrap();
        f.write_all(b"{\"op\":\"add\",\"path\":\"/frag").unwrap();
    }
    {
        let mut inner = journal.lock();
        inner.writer = None;
        inner.torn = true;
    }
    assert!(journal.record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    fs::write(a.staged(), b"mine").unwrap();
    drop(journal);
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.to_origin, 1);
}

// Unix-only: needs Unix permission modes.
#[cfg(unix)]
#[test]
fn a_refused_held_entry_leaves_nothing_in_memory() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let a = area();
    let journal = a.open();
    fs::set_permissions(&a.journal_file, fs::Permissions::from_mode(0o444)).unwrap();
    journal.lock().writer = None;
    assert!(!journal.record_held(
        &a.staged(),
        &a.a.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    assert!(!journal.contains(&a.staged()));
    assert!(journal.is_empty());
}

#[test]
fn the_recovered_name_fits_in_a_file_name() {
    for (name, dir) in [
        (format!("{}.txt", "a".repeat(246)), false),
        (format!("{}.tar.gz", "é".repeat(120)), false),
        ("b".repeat(255), true),
        (format!("x.{}", "e".repeat(254)), false),
    ] {
        for n in [1, 2, 1000] {
            let out = recovered_name(&name, n, dir);
            assert!(out.len() <= 255, "{} bytes: {out}", out.len());
            assert!(out.contains("(recovered"));
        }
    }
    // A short name is untouched apart from the label.
    assert_eq!(recovered_name("doc.txt", 1, false), "doc (recovered).txt");
    assert_eq!(recovered_name("doc.txt", 2, false), "doc (recovered 2).txt");
    // The extension is kept when the stem is cut.
    let out = recovered_name(&format!("{}.txt", "a".repeat(250)), 1, false);
    assert!(
        out.ends_with(" (recovered).txt") && out.len() == 255,
        "{out}"
    );
}

#[test]
fn a_250_byte_name_is_recovered_under_a_name_that_fits() {
    let a = area();
    let long = "n".repeat(250);
    a.crash(&long);
    // Both places are taken.
    fs::write(a.a.join(&long), b"x").unwrap();
    fs::write(a.b.join(&long), b"y").unwrap();
    let (_, counts) = a.restart(&[]);
    assert_eq!(counts.renamed, 1);
    let found: Vec<_> = fs::read_dir(&a.a)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.contains("(recovered"))
        .collect();
    assert_eq!(found.len(), 1);
    assert!(found[0].len() <= 255);
    assert_eq!(fs::read(a.a.join(&found[0])).unwrap(), b"mine");
}

#[test]
fn a_staged_item_in_a_protected_place_is_never_looked_at_until_the_grant() {
    let a = area();
    // The folder the item is staged in is a protected one (a Mac without
    // Full Disk Access). Nothing is on disk: a look would find it gone and
    // drop the entry, so a kept entry proves nothing was looked at.
    let docs = a.b.join("Documents");
    fs::create_dir(&docs).unwrap();
    let staged = docs.join(STAGED);
    let journal = a.open();
    assert!(journal.record_held(
        &staged,
        &a.a.join("doc.txt"),
        &docs.join("doc.txt"),
        Shape::File
    ));
    drop(journal);
    let policy = crate::tcc::force_policy_for_tests(&a.b, false);
    let journal = a.open();
    let guard = WriteGuard::with_case(&[], false).unwrap();
    let counts = journal.recover_held(&guard);
    assert_eq!((counts.kept, counts.dropped), (1, 0));
    assert!(journal.contains(&staged));
    // A later connect tries again, and still doesn't look.
    let counts = journal.recover_held(&guard);
    assert_eq!((counts.kept, counts.dropped), (1, 0));
    // The grant arrives: the entry is looked at (and found gone).
    policy.set_granted(true);
    let counts = journal.recover_held(&guard);
    assert_eq!((counts.kept, counts.dropped), (0, 1));
    assert!(journal.is_empty());
}

#[test]
fn an_item_is_never_put_back_into_a_protected_folder() {
    let a = area();
    let docs = a.b.join("Documents");
    fs::create_dir(&docs).unwrap();
    // Staged in an ordinary folder; its origin is in a protected one.
    let journal = a.open();
    assert!(journal.record_held(
        &a.staged(),
        &docs.join("doc.txt"),
        &a.b.join("doc.txt"),
        Shape::File
    ));
    drop(journal);
    fs::write(a.staged(), b"mine").unwrap();
    let _policy = crate::tcc::force_policy_for_tests(&a.b, false);
    let (journal, counts) = a.restart(&[]);
    // Not given back to the protected origin: finished at the destination.
    assert_eq!(counts.to_dest, 1);
    assert!(!docs.join("doc.txt").exists());
    assert_eq!(fs::read(a.b.join("doc.txt")).unwrap(), b"mine");
    assert!(journal.is_empty());
}
