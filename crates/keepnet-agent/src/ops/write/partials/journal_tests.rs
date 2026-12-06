//! How the journal file is read, rewritten and re-checked.

use super::*;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[cfg(unix)]
fn is_root() -> bool {
    // SAFETY: no arguments, no side effects.
    unsafe { libc::geteuid() == 0 }
}

fn add_line(path: &Path, owner: &str) -> String {
    format!(
        r#"{{"op":"add","path":{},"kind":"upload","id":"{owner}","shape":"file","at":5}}"#,
        serde_json::to_string(path.to_str().unwrap()).unwrap()
    )
}

#[test]
fn a_last_line_torn_inside_a_character_keeps_the_earlier_entries() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(JOURNAL_FILE);
    let (one, two) = (
        dir.path().join(".keepnet-partial-upload-1111"),
        dir.path().join(".keepnet-partial-upload-2222"),
    );
    let mut bytes = Vec::new();
    for (p, id) in [(&one, "upload-1111"), (&two, "upload-2222")] {
        bytes.extend_from_slice(add_line(p, id).as_bytes());
        bytes.push(b'\n');
    }
    // A write that stopped in the middle of "é" (0xC3 0xA9).
    bytes.extend_from_slice(b"{\"op\":\"add\",\"path\":\"/x/caf\xC3");
    fs::write(&file, &bytes).unwrap();
    // And a line of garbage bytes in the middle.
    let mut with_junk = add_line(&one, "upload-1111").into_bytes();
    with_junk.extend_from_slice(b"\n\xFF\xFE not json\n");
    with_junk.extend_from_slice(add_line(&two, "upload-2222").as_bytes());
    with_junk.extend_from_slice(b"\n");
    let junk_file = dir.path().join("junk").join(JOURNAL_FILE);
    fs::create_dir(junk_file.parent().unwrap()).unwrap();
    fs::write(&junk_file, &with_junk).unwrap();

    for f in [&file, &junk_file] {
        let journal = PartialJournal::open(f, GRACE);
        assert_eq!(journal.len(), 2, "{}", f.display());
        assert!(journal.contains(&one) && journal.contains(&two));
        drop(journal);
        // Rewritten compactly, with both entries still in it.
        assert_eq!(PartialJournal::open(f, GRACE).len(), 2);
    }
}

// Unix-only: needs a file made unreadable with Unix permission modes.
#[cfg(unix)]
#[test]
fn a_journal_that_cannot_be_read_is_never_rewritten() {
    if is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(JOURNAL_FILE);
    let kept = dir.path().join(".keepnet-partial-upload-1111");
    let original = format!("{}\n", add_line(&kept, "upload-1111"));
    fs::write(&file, &original).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();

    let journal = PartialJournal::open(&file, GRACE);
    // Plenty of traffic, enough to want a rewrite several times over.
    for i in 0..400 {
        let p = dir.path().join(format!(".keepnet-partial-ff{i:014x}"));
        journal.record(&p, &Owner::Local, Shape::File);
        journal.forget(&p);
    }
    drop(journal);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    // Readable again: the entry is still there.
    assert!(PartialJournal::open(&file, GRACE).contains(&kept));
}

// Unix-only: needs a folder made unwritable with Unix permission modes.
#[cfg(unix)]
#[test]
fn a_failed_rewrite_backs_off() {
    if is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    fs::create_dir(&state).unwrap();
    let journal = PartialJournal::open(&state.join(JOURNAL_FILE), GRACE);
    // No new files can be made in the folder, so a rewrite always fails.
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    for i in 0..300 {
        let p = dir.path().join(format!(".keepnet-partial-ff{i:014x}"));
        journal.record(&p, &Owner::Local, Shape::File);
        journal.forget(&p);
    }
    let lines = journal.lock().lines;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    // The count was reset when the rewrite failed (the first time past 256
    // lines), so the next attempt waits for the file to grow again instead
    // of repeating the failed rewrite on every removal.
    assert!(lines < 300, "{lines} lines");
}

fn record_for(path: &Path, owner: &Owner, shape: Shape, at: i64) -> (PartialJournal, Record) {
    let journal = PartialJournal::in_memory();
    journal.record_at(path, owner, shape, at);
    let record = journal.current(path.to_str().unwrap()).unwrap().0;
    (journal, record)
}

#[test]
fn a_sweep_looks_again_after_taking_the_lock() {
    let path = Path::new("/srv/data/.keepnet-partial-upload-1111");
    let owner = Owner::Upload("upload-1111".into());
    let grace = 1000;
    let (journal, listed) = record_for(path, &owner, Shape::File, 0);
    assert_eq!(recheck(&journal, &listed, grace, 5000), Recheck::Due);

    // A chunk arrived after the candidates were listed.
    journal.record_at(path, &owner, Shape::File, 4500);
    assert_eq!(recheck(&journal, &listed, grace, 5000), Recheck::Fresh);

    // The upload finished and was forgotten.
    journal.forget(path);
    assert_eq!(recheck(&journal, &listed, grace, 5000), Recheck::Gone);

    // Started again under the same name, as another kind of partial.
    journal.record_at(path, &Owner::Receive("upload-1111".into()), Shape::File, 0);
    assert_eq!(recheck(&journal, &listed, grace, 5000), Recheck::Changed);
    journal.forget(path);
    journal.record_at(path, &owner, Shape::Dir, 0);
    assert_eq!(recheck(&journal, &listed, grace, 5000), Recheck::Changed);
}
