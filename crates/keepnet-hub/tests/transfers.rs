//! Verified copies and moves between two real nodes (M5): contents, metadata,
//! moves and the trash, read-only paths, name conflicts, API errors, the
//! audit log and the bounded relay. Interruptions (pause, kill, restart,
//! hash mismatch) are in `transfers_resume.rs`.
//!
//! Every test runs a hub and two real in-process agents (`node-a`, `node-b`)
//! with their own files folders in temp dirs, loopback only, and drives the
//! hub through its HTTP API.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::transfers::*;
use keepnet_proto::agent::CAP_HASH;
use keepnet_proto::api::{
    ConflictMode, MAX_BATCH_ITEMS, TransferItemStatus, TransferJob, TransferKind, TransferList,
    TransferState,
};
use keepnet_proto::fs::EntryKind;
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::json;

fn item(job: &TransferJob, i: usize) -> &keepnet_proto::api::TransferItem {
    &job.items[i]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_a_file() {
    let p = Pair::start().await;
    let data = pattern(300_000, 1);
    put(&p.files_a, "docs/report.bin", &data);
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let created = p.copy(&["docs/report.bin"], "inbox").await;
    assert_eq!(created.kind, TransferKind::Copy);
    assert_eq!(created.source_node, "node-a");
    assert_eq!(created.dest_node, "node-b");
    assert_eq!(created.dest_dir, p.pb("inbox"));
    assert_eq!(created.items.len(), 1);
    assert_eq!(item(&created, 0).source, p.pa("docs/report.bin"));
    assert_eq!(item(&created, 0).name, "report.bin");

    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert_eq!(it.kind, EntryKind::File);
    assert_eq!(it.dest.as_deref(), Some(p.pb("inbox/report.bin").as_str()));
    assert_eq!((it.files_total, it.files_done, it.files_failed), (1, 1, 0));
    assert_eq!(it.bytes_total, data.len() as u64);
    assert_eq!(it.bytes_done, data.len() as u64);
    assert_eq!(it.left_out, 0);
    assert!(it.source_kept.is_none() && it.error.is_none());
    assert_eq!(
        (
            job.files_total,
            job.files_done,
            job.bytes_total,
            job.bytes_done
        ),
        (1, 1, data.len() as u64, data.len() as u64)
    );
    assert!(job.finished_at_ms.is_some());
    assert!(job.error.is_none() && job.waiting_for.is_none());

    assert_eq!(std::fs::read(p.db("inbox/report.bin")).unwrap(), data);
    assert!(stages(&p.db("inbox")).is_empty(), "no stage left behind");
    assert!(p.da("docs/report.bin").exists(), "a copy keeps the source");
    assert!(p.trash_items("node-a").await.is_empty());
    p.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_a_folder_tree() {
    let p = Pair::start().await;
    let info = build_tree(&p.files_a, "proj");
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let before = snapshot(&p.da("proj"));

    let created = p.copy(&["proj"], "inbox").await;
    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert_eq!(it.kind, EntryKind::Dir);
    assert_eq!(it.dest.as_deref(), Some(p.pb("inbox/proj").as_str()));
    assert_eq!(it.files_total, info.files);
    assert_eq!(it.files_done, info.files);
    assert_eq!(it.files_failed, 0);
    assert_eq!(it.bytes_total, info.bytes);
    assert_eq!(it.bytes_done, info.bytes);
    assert_eq!(it.left_out, 0);
    assert!(it.failures.is_empty());
    assert_eq!((job.files_done, job.bytes_done), (info.files, info.bytes));

    let after = snapshot(&p.db("inbox/proj"));
    assert!(after.contains_key("empty"), "the empty folder is copied");
    assert!(after.contains_key("nested/deeper/deepest/leaf.txt"));
    assert_eq!(after["zero.bin"].len, 0);
    assert_eq!(after["big.bin"].len, BIG as u64);
    assert_same_content(&before, &after, "the copied tree");
    assert!(stages(&p.db("inbox")).is_empty(), "no stage left behind");
    assert_eq!(snapshot(&p.da("proj")), before, "the source is untouched");
    p.stop().await;
}

/// Times are kept for files and folders, permission bits between two Unix
/// nodes (a file item, and a folder item with its contents).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_times_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let p = Pair::start().await;
    build_tree(&p.files_a, "proj");
    let mode = |rel: &str, m: u32| {
        std::fs::set_permissions(p.da(rel), std::fs::Permissions::from_mode(m)).unwrap()
    };
    mode("proj/top.txt", 0o640);
    mode("proj/nested/mid.bin", 0o755);
    mode("proj/many/f001.txt", 0o600);
    mode("proj/empty", 0o700);
    mode("proj/nested/deeper", 0o750);
    mode("proj/nested", 0o750);
    put(&p.files_a, "single.txt", b"one file\n");
    mode("single.txt", 0o640);
    set_mtime(&p.da("single.txt"), stamp(424_242));
    // Changing modes doesn't touch mtimes, but make sure of the folders'.
    let before = snapshot(&p.da("proj"));
    assert_eq!(before["nested"].mode, 0o750);
    assert_eq!(before["top.txt"].mode, 0o640);
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let created = p.copy(&["proj", "single.txt"], "inbox").await;
    let job = p.wait_done(&created.id).await;
    assert!(
        job.items
            .iter()
            .all(|i| i.status == TransferItemStatus::Done)
    );

    let after = snapshot(&p.db("inbox/proj"));
    assert_same_content(&before, &after, "the tree");
    assert_same_mtimes(&before, &after, "the tree");
    assert_same_modes(&before, &after, "the tree");
    assert_eq!(after["nested"].mode, 0o750);
    assert_eq!(after["top.txt"].mode, 0o640);

    let single = snapshot(&p.db("inbox/single.txt"));
    assert_eq!(single[""].mode, 0o640);
    assert_eq!(single[""].mtime, 1_500_000_000 + 424_242);
    p.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moves_a_file_to_the_source_trash() {
    let p = Pair::start().await;
    let data = pattern(200_000, 2);
    put(&p.files_a, "m/move.bin", &data);
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let created = p.start_job("move", &["m/move.bin"], "inbox", None).await;
    assert_eq!(created.kind, TransferKind::Move);
    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert!(it.source_kept.is_none(), "{it:?}");
    assert_eq!(it.dest.as_deref(), Some(p.pb("inbox/move.bin").as_str()));

    assert_eq!(std::fs::read(p.db("inbox/move.bin")).unwrap(), data);
    assert!(!p.da("m/move.bin").exists(), "the source left its place");
    let trash = p.trash_items("node-a").await;
    assert_eq!(trash.len(), 1, "{trash:?}");
    assert_eq!(trash[0].name, "move.bin");
    assert_eq!(trash[0].original_path, p.pa("m/move.bin"));
    assert_eq!(trash[0].size, data.len() as u64);
    assert!(
        p.trash_items("node-b").await.is_empty(),
        "nothing was trashed at the destination"
    );

    let rows = p.audit("transfer.move").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "ok");
    assert!(rows[0].detail.to_lowercase().contains("trash"), "{rows:?}");
    p.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moves_a_folder_to_the_source_trash() {
    let p = Pair::start().await;
    let info = build_tree(&p.files_a, "proj");
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let before = snapshot(&p.da("proj"));

    let created = p.start_job("move", &["proj"], "inbox", None).await;
    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert!(it.source_kept.is_none(), "{it:?}");
    assert_eq!(it.files_done, info.files);

    assert_same_content(&before, &snapshot(&p.db("inbox/proj")), "the moved tree");
    assert!(!p.da("proj").exists(), "the source folder left its place");
    let trash = p.trash_items("node-a").await;
    assert_eq!(trash.len(), 1, "{trash:?}");
    assert_eq!(trash[0].name, "proj");
    assert_eq!(trash[0].original_path, p.pa("proj"));
    assert_eq!(trash[0].kind, EntryKind::Dir);
    p.stop().await;
}

/// The source sits under a read-only path of node-a: the copy is made and
/// verified, but the source can't be trashed, so it stays and the item says
/// why. The job still counts as done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_keeps_a_source_that_cannot_be_trashed() {
    let p = Pair::start_with("read_only_paths = [\"{files}/ro\"]", "", |_| {}).await;
    let data = pattern(50_000, 3);
    put(&p.files_a, "ro/keep.bin", &data);
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let created = p.start_job("move", &["ro/keep.bin"], "inbox", None).await;
    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    let kept = it.source_kept.as_ref().expect("source_kept");
    assert_eq!(code_of(kept), "read_only_path", "{kept:?}");
    assert_eq!(it.dest.as_deref(), Some(p.pb("inbox/keep.bin").as_str()));

    assert_eq!(std::fs::read(p.db("inbox/keep.bin")).unwrap(), data);
    assert_eq!(std::fs::read(p.da("ro/keep.bin")).unwrap(), data);
    assert!(p.trash_items("node-a").await.is_empty());

    let rows = p.audit("transfer.move").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].detail.to_lowercase().contains("source kept"),
        "the audit row says the source stayed: {rows:?}"
    );
    p.stop().await;
}

/// A folder with links and a named pipe in it: only the regular files and
/// folders are copied, and the item counts what it left out.
#[cfg(unix)]
fn folder_with_links(p: &Pair) {
    use std::os::unix::fs::symlink;
    let base = p.files_a.join("mix");
    put(&base, "real.txt", b"real file\n");
    put(&base, "sub/inner.txt", &pattern(40_000, 4));
    symlink("real.txt", base.join("link-to-file")).unwrap();
    symlink("..", base.join("sub/link-to-folder")).unwrap();
    symlink("no-such-file", base.join("dangling")).unwrap();
    let fifo = std::ffi::CString::new(base.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0, "mkfifo");
}

/// Every entry below `root` as `path: what it is` (links not followed, their
/// targets included), for comparing a tree that holds links.
#[cfg(unix)]
fn shape(root: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, rel: &str, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let path = if rel.is_empty() {
                e.file_name().to_string_lossy().into_owned()
            } else {
                format!("{rel}/{}", e.file_name().to_string_lossy())
            };
            let t = e.file_type().unwrap();
            let what = if t.is_symlink() {
                format!(
                    "link to {}",
                    std::fs::read_link(e.path()).unwrap().display()
                )
            } else if t.is_dir() {
                "folder".to_string()
            } else if t.is_file() {
                format!("file {}", std::fs::metadata(e.path()).unwrap().len())
            } else {
                "special".to_string()
            };
            out.push(format!("{path}: {what}"));
            if t.is_dir() {
                walk(&e.path(), &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}

/// Of the entries in [`folder_with_links`], the four that aren't regular.
#[cfg(unix)]
const LEFT_OUT: u64 = 4;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_and_special_files_in_a_folder_are_left_out() {
    let p = Pair::start().await;
    folder_with_links(&p);
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let created = p.copy(&["mix"], "inbox").await;
    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert_eq!(it.left_out, LEFT_OUT, "{it:?}");
    assert_eq!(it.files_total, 2, "{it:?}");
    assert_eq!(it.files_done, 2, "{it:?}");
    assert!(it.source_kept.is_none(), "a copy keeps its source anyway");

    let copied = snapshot(&p.db("inbox/mix"));
    let names: Vec<&str> = copied.keys().map(String::as_str).collect();
    assert_eq!(names, ["", "real.txt", "sub", "sub/inner.txt"], "{names:?}");
    assert_eq!(
        std::fs::read(p.db("inbox/mix/sub/inner.txt")).unwrap(),
        pattern(40_000, 4)
    );
    assert!(stages(&p.db("inbox")).is_empty());
    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "ok");
    assert!(
        rows[0].detail.contains(&LEFT_OUT.to_string()) && rows[0].detail.contains("left out"),
        "the audit row counts what was left out: {rows:?}"
    );
    p.stop().await;
}

/// Moving that folder copies what can be copied, then keeps the source: the
/// links and the pipe would be lost in the trash otherwise. Nothing of the
/// source is touched, and the item says why.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_a_folder_with_links_keeps_the_source() {
    let p = Pair::start().await;
    folder_with_links(&p);
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let before = shape(&p.da("mix"));
    assert_eq!(before.len(), 7, "{before:?}");

    let created = p.start_job("move", &["mix"], "inbox", None).await;
    let job = p.wait_done(&created.id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert_eq!(it.left_out, LEFT_OUT, "{it:?}");
    let kept = it.source_kept.as_ref().expect("source_kept");
    assert_eq!(code_of(kept), "invalid_request", "{kept:?}");
    assert!(
        kept.message.contains("4 links or special files") && kept.message.contains("node-a"),
        "{}",
        kept.message
    );

    // The copy is there; the source is exactly as it was, links included.
    assert_eq!(shape(&p.da("mix")), before, "the source is untouched");
    assert_eq!(
        std::fs::read(p.db("inbox/mix/real.txt")).unwrap(),
        b"real file\n"
    );
    assert!(p.trash_items("node-a").await.is_empty());
    let rows = p.audit("transfer.move").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].detail.to_lowercase().contains("source kept"),
        "{rows:?}"
    );
    p.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_destination_fails_the_item_and_creates_nothing() {
    let p = Pair::start_with("", "read_only_paths = [\"{files}/ro\"]", |_| {}).await;
    put(&p.files_a, "a.txt", b"some text");
    put(&p.files_a, "dir/inner.txt", b"inside");
    std::fs::create_dir_all(p.db("ro")).unwrap();

    let created = p.copy(&["a.txt", "dir"], "ro").await;
    let job = p.wait_state(&created.id, TransferState::Failed, 30).await;
    assert_eq!(job.items.len(), 2);
    for it in &job.items {
        assert_eq!(it.status, TransferItemStatus::Failed, "{it:?}");
        let e = it.error.as_ref().expect("an error");
        assert_eq!(code_of(e), "read_only_path", "{it:?}");
        assert!(it.dest.is_none());
    }
    assert!(
        names_in(&p.db("ro")).is_empty(),
        "nothing was created under the read-only path: {:?}",
        names_in(&p.db("ro"))
    );

    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter().all(|r| r.result == "read_only_path"),
        "{rows:?}"
    );
    p.stop().await;
}

// --- Name conflicts ------------------------------------------------------------

/// `ask` (the default) stops the item in `conflict` with the entry in the
/// way, the rest of the job goes on, and the answer `replace` sends the old
/// file to the destination's trash.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_then_replace() {
    let p = Pair::start().await;
    put(&p.files_a, "x.txt", b"new content");
    put(&p.files_a, "y.txt", b"y content");
    put(&p.files_b, "inbox/x.txt", b"old");

    let created = p.copy(&["x.txt", "y.txt"], "inbox").await;
    let job = p
        .wait_state(&created.id, TransferState::NeedsAnswer, 30)
        .await;
    let x = item(&job, 0);
    assert_eq!(x.status, TransferItemStatus::Conflict, "{x:?}");
    let existing = x.existing.as_ref().expect("the entry in the way");
    assert_eq!(existing.path, p.pb("inbox/x.txt"));
    assert_eq!(existing.size, 3);
    let y = item(&job, 1);
    assert_eq!(
        y.status,
        TransferItemStatus::Done,
        "the rest went on: {y:?}"
    );
    assert_eq!(y.dest.as_deref(), Some(p.pb("inbox/y.txt").as_str()));
    assert_eq!(std::fs::read(p.db("inbox/x.txt")).unwrap(), b"old");
    assert!(stages(&p.db("inbox")).is_empty(), "nothing is staged yet");

    let job = p.resolve(&created.id, &[("x.txt", "replace")]).await;
    assert_ne!(item(&job, 0).status, TransferItemStatus::Conflict);
    let job = p.wait_done(&created.id).await;
    let x = item(&job, 0);
    assert_eq!(x.status, TransferItemStatus::Done, "{x:?}");
    assert_eq!(x.conflict, ConflictMode::Replace);
    assert_eq!(x.dest.as_deref(), Some(p.pb("inbox/x.txt").as_str()));
    assert_eq!(std::fs::read(p.db("inbox/x.txt")).unwrap(), b"new content");
    let trash = p.trash_items("node-b").await;
    assert_eq!(
        trash.len(),
        1,
        "the old file is in node-b's trash: {trash:?}"
    );
    assert_eq!(trash[0].name, "x.txt");
    assert_eq!(trash[0].original_path, p.pb("inbox/x.txt"));
    assert_eq!(trash[0].size, 3);

    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter()
            .any(|r| r.detail.to_lowercase().contains("replace")),
        "{rows:?}"
    );
    p.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_then_keep_both_for_a_file_and_a_folder() {
    let p = Pair::start().await;
    put(&p.files_a, "x.txt", b"new content");
    put(&p.files_a, "dir/a.txt", b"from a");
    put(&p.files_a, "dir/sub/b.txt", b"from a, deeper");
    put(&p.files_b, "inbox/x.txt", b"old");
    put(&p.files_b, "inbox/dir/old.txt", b"old folder");

    let created = p.copy(&["x.txt", "dir"], "inbox").await;
    let job = p
        .wait_state(&created.id, TransferState::NeedsAnswer, 30)
        .await;
    assert!(
        job.items
            .iter()
            .all(|i| i.status == TransferItemStatus::Conflict),
        "{job:#?}"
    );
    assert_eq!(
        item(&job, 1).existing.as_ref().map(|e| e.kind),
        Some(EntryKind::Dir)
    );

    p.resolve(&created.id, &[("x.txt", "keep_both"), ("dir", "keep_both")])
        .await;
    let job = p.wait_done(&created.id).await;
    assert_eq!(
        item(&job, 0).dest.as_deref(),
        Some(p.pb("inbox/x (1).txt").as_str())
    );
    assert_eq!(
        item(&job, 1).dest.as_deref(),
        Some(p.pb("inbox/dir (1)").as_str())
    );
    assert_eq!(std::fs::read(p.db("inbox/x.txt")).unwrap(), b"old");
    assert_eq!(
        std::fs::read(p.db("inbox/x (1).txt")).unwrap(),
        b"new content"
    );
    assert_eq!(
        std::fs::read(p.db("inbox/dir/old.txt")).unwrap(),
        b"old folder"
    );
    assert_same_content(
        &snapshot(&p.da("dir")),
        &snapshot(&p.db("inbox/dir (1)")),
        "the second copy of the folder",
    );
    assert!(p.trash_items("node-b").await.is_empty());
    p.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_then_skip() {
    let p = Pair::start().await;
    put(&p.files_a, "x.txt", b"new content");
    put(&p.files_b, "inbox/x.txt", b"old");

    let created = p.copy(&["x.txt"], "inbox").await;
    p.wait_state(&created.id, TransferState::NeedsAnswer, 30)
        .await;
    p.resolve(&created.id, &[("x.txt", "skip")]).await;
    let job = p.wait_done(&created.id).await;
    let x = item(&job, 0);
    assert_eq!(x.status, TransferItemStatus::Skipped, "{x:?}");
    assert_eq!(x.files_done, 0);
    assert_eq!(std::fs::read(p.db("inbox/x.txt")).unwrap(), b"old");
    assert_eq!(names_in(&p.db("inbox")), ["x.txt"]);
    assert!(p.trash_items("node-b").await.is_empty());

    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "skipped");
    p.stop().await;
}

/// The mode can come with the request, and then nothing is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflict_modes_passed_up_front() {
    let p = Pair::start().await;
    for (name, content) in [("r.txt", "r new"), ("k.txt", "k new"), ("s.txt", "s new")] {
        put(&p.files_a, name, content.as_bytes());
        put(&p.files_b, &format!("inbox/{name}"), b"old");
    }

    let replace = p
        .start_job("copy", &["r.txt"], "inbox", Some("replace"))
        .await;
    let job = p.wait_done(&replace.id).await;
    assert_eq!(item(&job, 0).conflict, ConflictMode::Replace);
    assert_eq!(std::fs::read(p.db("inbox/r.txt")).unwrap(), b"r new");
    assert_eq!(p.trash_items("node-b").await.len(), 1);

    let both = p
        .start_job("copy", &["k.txt"], "inbox", Some("keep_both"))
        .await;
    let job = p.wait_done(&both.id).await;
    assert_eq!(
        item(&job, 0).dest.as_deref(),
        Some(p.pb("inbox/k (1).txt").as_str())
    );
    assert_eq!(std::fs::read(p.db("inbox/k.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(p.db("inbox/k (1).txt")).unwrap(), b"k new");

    let skip = p.start_job("copy", &["s.txt"], "inbox", Some("skip")).await;
    let job = p.wait_done(&skip.id).await;
    assert_eq!(item(&job, 0).status, TransferItemStatus::Skipped);
    assert_eq!(std::fs::read(p.db("inbox/s.txt")).unwrap(), b"old");
    assert_eq!(
        p.trash_items("node-b").await.len(),
        1,
        "nothing else trashed"
    );
    p.stop().await;
}

// --- The API ---------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_errors() {
    let mut p = Pair::start().await;
    put(&p.files_a, "a.txt", b"hello");
    let code = |v: &serde_json::Value| v["error"]["code"].as_str().unwrap_or("").to_string();

    // The same node on both sides.
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["dest_node"] = json!("node-a");
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");

    // Unknown nodes.
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["source_node"] = json!("no-such-node");
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (404, "node_not_found"), "{v}");
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["dest_node"] = json!("no-such-node");
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (404, "node_not_found"), "{v}");

    // Bad sources and destinations.
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["sources"] = json!([]);
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["sources"] = json!(["relative/a.txt"]);
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["dest_dir"] = json!("relative");
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");

    // Browser guard: no CSRF header, no session.
    let body = p.body("copy", &["a.txt"], "", None);
    let resp = p
        .hub
        .http
        .post(p.hub.url(routes::TRANSFERS))
        .header("cookie", &p.cookie)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "no CSRF header");
    let resp = p.hub.post_json(routes::TRANSFERS, None, body.clone()).await;
    assert_eq!(resp.status(), 401, "no session");

    // An offline node on either side.
    p.b.stop_keeping_config().await;
    p.wait_offline("node-b").await;
    let (status, v) = p.create_raw(body.clone()).await;
    assert_eq!((status, code(&v).as_str()), (503, "node_offline"), "{v}");
    p.b.restart(&p.hub, &p.cookie).await;
    p.a.stop_keeping_config().await;
    p.wait_offline("node-a").await;
    let (status, v) = p.create_raw(body.clone()).await;
    assert_eq!((status, code(&v).as_str()), (503, "node_offline"), "{v}");
    p.a.restart(&p.hub, &p.cookie).await;

    // None of the refused requests left a job behind.
    let list: TransferList = p
        .hub
        .get(routes::TRANSFERS, &p.cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(list.jobs.is_empty(), "{list:?}");
    assert!(p.audit("transfer.").await.is_empty());

    // And a good request works again once both nodes are back.
    let job = p.copy(&["a.txt"], "").await;
    p.wait_done(&job.id).await;
    assert_eq!(std::fs::read(p.db("a.txt")).unwrap(), b"hello");
    p.stop().await;
}

/// What the capability, size and name checks answer. Two extra nodes join as
/// fake agents: one without the `hash` capability, one that runs Windows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_errors_for_capabilities_sources_and_names() {
    let p = Pair::start().await;
    put(&p.files_a, "a.txt", b"hello");
    put(&p.files_a, "colon:name.txt", b"hello");
    let code = |v: &serde_json::Value| v["error"]["code"].as_str().unwrap_or("").to_string();

    let old_root = tempfile::tempdir().unwrap();
    let old_cred = p.hub.enroll(&p.cookie, Some("node-old")).await;
    // Reads and writes files, but can't hash: an agent from before M5.
    let mut old_opts = FakeOpts::default().with_writes(0);
    old_opts.hostname = "old-host".into();
    let _old = FakeAgent::connect(&p.hub, &old_cred.credential, old_root.path(), old_opts).await;
    let win_root = tempfile::tempdir().unwrap();
    let win_cred = p.hub.enroll(&p.cookie, Some("node-win")).await;
    let mut win_opts = FakeOpts::default().with_writes(0);
    win_opts.capabilities.push(CAP_HASH.to_string());
    win_opts.os = "windows".into();
    let _win = FakeAgent::connect(&p.hub, &win_cred.credential, win_root.path(), win_opts).await;
    common::eventually(10, "the fake nodes to be online", || {
        p.hub.hub.state().agents.is_online(&old_cred.node_id)
            && p.hub.hub.state().agents.is_online(&win_cred.node_id)
    })
    .await;

    // The destination can't receive (no `hash`): 501, naming the node.
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["dest_node"] = json!("node-old");
    body["dest_dir"] = json!("/srv/data");
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (501, "unsupported"), "{v}");
    let message = v["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("node-old") && message.contains("receive"),
        "{message}"
    );

    // The source can't send: 501 too.
    let mut body = p.body("copy", &["a.txt"], "", None);
    body["source_node"] = json!("node-old");
    body["sources"] = json!(["/srv/data/a.txt"]);
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (501, "unsupported"), "{v}");
    let message = v["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("node-old") && message.contains("send"),
        "{message}"
    );

    // Too many sources: refused before anything else.
    let mut body = p.body("copy", &["a.txt"], "", None);
    let many: Vec<String> = (0..=MAX_BATCH_ITEMS)
        .map(|i| p.pa(&format!("many/f{i}.txt")))
        .collect();
    body["sources"] = json!(many);
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("too many"),
        "{v}"
    );
    // A name the destination's OS can't hold: Windows has no ":" in names.
    let jobs_before = jobs_listed(&p).await;
    let mut body = p.body("copy", &["colon:name.txt"], "", None);
    body["dest_node"] = json!("node-win");
    body["dest_dir"] = json!("/data");
    let (status, v) = p.create_raw(body).await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");
    let message = v["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("colon:name.txt") && message.contains("node-win"),
        "{message}"
    );
    assert_eq!(jobs_listed(&p).await, jobs_before, "no job was created");
    // The same name is fine for a Linux destination.
    let job = p.copy(&["colon:name.txt"], "").await;
    p.wait_done(&job.id).await;
    assert_eq!(std::fs::read(p.db("colon:name.txt")).unwrap(), b"hello");
    p.stop().await;
}

async fn jobs_listed(p: &Pair) -> usize {
    let list: TransferList = p
        .hub
        .get(routes::TRANSFERS, &p.cookie)
        .await
        .json()
        .await
        .unwrap();
    list.jobs.len()
}

/// Controls on jobs in the wrong state answer 409, `ask` is no answer, and
/// finished jobs can be removed one by one or all at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn job_controls_and_their_errors() {
    // 128 KiB/s keeps the 1 MiB copy unfinished for ~8 s.
    let p = Pair::start_with("", "", throttled(128 * 1024)).await;
    put(&p.files_a, "slow.bin", &pattern(1024 * 1024, 4));
    put(&p.files_a, "small.txt", b"small");
    put(&p.files_a, "x.txt", b"conflicting");
    put(&p.files_b, "inbox/x.txt", b"old");
    let code = |v: &serde_json::Value| v["error"]["code"].as_str().unwrap_or("").to_string();

    // Unknown ids.
    for (method, route) in [
        (Method::GET, routes::TRANSFER),
        (Method::POST, routes::TRANSFER_CANCEL),
        (Method::POST, routes::TRANSFER_PAUSE),
    ] {
        let (status, v) = p.act(method, route, "no-such-job", None).await;
        assert_eq!(
            (status, code(&v).as_str()),
            (404, "not_found"),
            "{route}: {v}"
        );
    }

    // A running job can't be removed, resumed or retried.
    let slow = p.copy(&["slow.bin"], "inbox").await;
    p.wait_job(&slow.id, 30, "the copy to start", |j| {
        j.state == TransferState::Running
    })
    .await;
    for (method, route) in [
        (Method::DELETE, routes::TRANSFER),
        (Method::POST, routes::TRANSFER_RESUME),
        (Method::POST, routes::TRANSFER_RETRY),
    ] {
        let (status, v) = p.act(method, route, &slow.id, None).await;
        assert_eq!(
            (status, code(&v).as_str()),
            (409, "conflict"),
            "{route}: {v}"
        );
    }
    let job = p.pause(&slow.id).await;
    assert_eq!(job.state, TransferState::Paused);
    let (status, _) = p
        .act(Method::DELETE, routes::TRANSFER, &slow.id, None)
        .await;
    assert_eq!(status, 409, "a paused job is unfinished too");
    let job = p.resume(&slow.id).await;
    assert!(
        matches!(job.state, TransferState::Queued | TransferState::Running),
        "{job:?}"
    );
    let job = p.cancel(&slow.id).await;
    assert_eq!(job.state, TransferState::Cancelled);
    let (status, _) = p
        .act(Method::DELETE, routes::TRANSFER, &slow.id, None)
        .await;
    assert_eq!(status, 204, "a cancelled job can be removed");
    let (status, v) = p.act(Method::GET, routes::TRANSFER, &slow.id, None).await;
    assert_eq!((status, code(&v).as_str()), (404, "not_found"), "{v}");

    // `ask` is not an answer.
    let ask = p.copy(&["x.txt"], "inbox").await;
    p.wait_state(&ask.id, TransferState::NeedsAnswer, 30).await;
    let (status, v) = p
        .act(
            Method::POST,
            routes::TRANSFER_RESOLVE,
            &ask.id,
            Some(json!({"answers": [{"source": p.pa("x.txt"), "conflict": "ask"}]})),
        )
        .await;
    assert_eq!((status, code(&v).as_str()), (400, "invalid_request"), "{v}");
    let job = p.job(&ask.id).await;
    assert_eq!(job.state, TransferState::NeedsAnswer, "{job:?}");
    p.resolve(&ask.id, &[("x.txt", "skip")]).await;
    p.wait_done(&ask.id).await;

    // A finished job can't be cancelled, paused, resumed or retried.
    let done = p.copy(&["small.txt"], "inbox").await;
    p.wait_done(&done.id).await;
    for route in [
        routes::TRANSFER_CANCEL,
        routes::TRANSFER_PAUSE,
        routes::TRANSFER_RESUME,
        routes::TRANSFER_RETRY,
    ] {
        let (status, v) = p.act(Method::POST, route, &done.id, None).await;
        assert_eq!(
            (status, code(&v).as_str()),
            (409, "conflict"),
            "{route}: {v}"
        );
    }

    // The list holds both finished jobs, newest first; clearing empties it.
    let list: TransferList = p
        .hub
        .get(routes::TRANSFERS, &p.cookie)
        .await
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = list.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(ids, [done.id.as_str(), ask.id.as_str()]);
    let (status, _) = p
        .act(Method::DELETE, routes::TRANSFER, &done.id, None)
        .await;
    assert_eq!(status, 204);
    let list: TransferList = p
        .hub
        .get(routes::TRANSFERS, &p.cookie)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(list.jobs.len(), 1);
    let resp = p
        .hub
        .post_json(routes::TRANSFERS_CLEAR, Some(&p.cookie), json!({}))
        .await;
    assert_eq!(resp.status(), 204);
    let list: TransferList = p
        .hub
        .get(routes::TRANSFERS, &p.cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(list.jobs.is_empty(), "{list:?}");
    p.stop().await;
}

/// One audit row per item, when it ends: `transfer.copy` / `transfer.move`,
/// the target names both sides, and the detail says the copy was verified.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audit_rows_per_item() {
    let p = Pair::start().await;
    put(&p.files_a, "one.txt", b"first");
    put(&p.files_a, "dir/two.txt", b"second");
    put(&p.files_a, "moved.txt", b"third");
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let copy = p.copy(&["one.txt", "dir"], "inbox").await;
    p.wait_done(&copy.id).await;
    let mv = p.start_job("move", &["moved.txt"], "inbox", None).await;
    p.wait_done(&mv.id).await;

    let all = p.audit("transfer.").await;
    assert_eq!(all.len(), 3, "{all:?}");
    let copies = p.audit("transfer.copy").await;
    let moves = p.audit("transfer.move").await;
    assert_eq!((copies.len(), moves.len()), (2, 1), "{all:?}");
    for row in &all {
        assert_eq!(row.result, "ok", "{row:?}");
        assert_eq!(row.actor, "owner", "{row:?}");
        assert!(
            row.target.contains("node-a:") && row.target.contains("node-b:"),
            "{row:?}"
        );
        assert!(row.target.contains("->"), "{row:?}");
        assert!(
            row.detail.contains("verified"),
            "the detail mentions the verification: {row:?}"
        );
    }
    assert!(
        copies
            .iter()
            .any(|r| r.target.contains(&format!("node-a:{}", p.pa("one.txt")))),
        "{copies:?}"
    );
    assert!(
        copies
            .iter()
            .any(|r| r.target.contains(&format!("node-a:{}", p.pa("dir")))),
        "{copies:?}"
    );
    assert!(
        moves[0]
            .target
            .contains(&format!("node-b:{}", p.pb("inbox"))),
        "{moves:?}"
    );

    // The Details pane's Activity finds a finished transfer by the source
    // file, by the file it made, and by the folders around them.
    let found = |place: String| {
        let p = &p;
        async move {
            let resp = p
                .hub
                .req(Method::GET, routes::AUDIT, Some(&p.cookie))
                .query(&[("target", place.as_str()), ("limit", "200")])
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            let list: keepnet_proto::api::AuditList = resp.json().await.unwrap();
            let mut actions: Vec<_> = list.entries.into_iter().map(|e| e.action).collect();
            actions.sort();
            actions
        }
    };
    let one_dest = format!("node-b:{}/one.txt", p.pb("inbox"));
    assert_eq!(found(one_dest).await, ["transfer.copy"]);
    let moved_dest = format!("node-b:{}/moved.txt", p.pb("inbox"));
    assert_eq!(found(moved_dest).await, ["transfer.move"]);
    assert_eq!(
        found(format!("node-a:{}", p.pa("one.txt"))).await,
        ["transfer.copy"],
        "the source file"
    );
    assert_eq!(
        found(format!("node-b:{}", p.pb("inbox"))).await,
        ["transfer.copy", "transfer.copy", "transfer.move"],
        "the destination folder"
    );
    p.stop().await;
}

/// A destination that stops reading stops the source too: the hub holds only
/// a few chunks, whatever the size of the file.
///
/// The destination's pull is blocked by a test hook (as if its disk stalled).
/// The hub must then stop taking bytes from the source's upload after the
/// pipe's few chunks, so the source's progress stays at the destination's
/// (nothing). When the destination reads again the copy finishes, and the
/// most the hub ever held in transit stayed within the pipe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stalled_destination_stalls_the_source() {
    const MIB: usize = 1024 * 1024;
    // A fixed budget, not derived from the hub's constants (the pipe is a few
    // 128 KiB chunks), so that raising the pipe's depth makes this fail.
    let pipe = MIB as u64;
    let p = Pair::start().await;
    let jobs = &p.hub.hub.state().transfer_jobs;
    let data = pattern(32 * MIB, 5);
    put(&p.files_a, "huge.bin", &data);
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    jobs.set_destination_reads_blocked(true);
    let created = p.copy(&["huge.bin"], "inbox").await;

    // The source starts uploading, fills the pipe and then stalls: its
    // progress settles and stays put while 32 MiB are still waiting.
    common::eventually(30, "the source to start uploading", || {
        jobs.relay_bytes_taken() > 0
    })
    .await;
    let mut last = jobs.relay_bytes_taken();
    let mut quiet = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while quiet < 15 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let now = jobs.relay_bytes_taken();
        if now == last {
            quiet += 1;
        } else {
            quiet = 0;
            last = now;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the source never stalled: the hub took {now} bytes"
        );
    }
    assert!(
        last <= pipe,
        "the destination read nothing, yet the hub took {last} bytes from the source (pipe: {pipe})"
    );
    assert!(last > 0, "the source never sent anything");
    assert!(jobs.relay_peak_buffered_bytes() <= pipe);
    let job = p.job(&created.id).await;
    assert!(
        !matches!(job.state, TransferState::Done | TransferState::Failed),
        "{job:#?}"
    );
    assert!(
        stage_len(&p.db("inbox")).unwrap_or(0) == 0,
        "nothing reached the destination"
    );

    // The destination reads again: the copy completes, still within the pipe.
    jobs.set_destination_reads_blocked(false);
    let job = p.wait_done(&created.id).await;
    assert_eq!(item(&job, 0).status, TransferItemStatus::Done);
    let copied = std::fs::read(p.db("inbox/huge.bin")).unwrap();
    assert!(
        blake3::hash(&copied) == blake3::hash(&data),
        "the 32 MiB copy is identical"
    );
    assert_eq!(jobs.relay_bytes_taken(), data.len() as u64);
    let peak = jobs.relay_peak_buffered_bytes();
    assert!(
        peak <= pipe,
        "the hub held {peak} bytes in transit while relaying a {} byte file (pipe: {pipe})",
        data.len()
    );
    p.stop().await;
}

/// The same source twice, or one source inside another, is refused before
/// anything is created: a move would trash the inner source with the outer
/// one, and a replace would trash its own first copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_and_nested_sources_are_refused() {
    let p = Pair::start().await;
    put(&p.files_a, "a/b.txt", b"inside");
    put(&p.files_a, "a/sub/c.txt", b"deeper");
    put(&p.files_a, "a2/x.txt", b"sibling");
    std::fs::create_dir_all(p.db("inbox")).unwrap();

    let cases: [(&[&str], &str); 5] = [
        (&["a", "a"], "twice"),
        (&["a", "a/"], "twice"),
        (&["a", "a/b.txt"], "inside"),
        (&["a/sub/c.txt", "a"], "inside"),
        (&["a2", "a/b.txt", "a"], "inside"),
    ];
    for kind in ["copy", "move"] {
        for (sources, what) in cases {
            let (status, v) = p
                .create_raw(p.body(kind, sources, "inbox", Some("replace")))
                .await;
            assert_eq!(status, 400, "{kind} {sources:?}: {v}");
            assert_eq!(v["error"]["code"], "invalid_request", "{v}");
            let message = v["error"]["message"].as_str().unwrap_or_default();
            assert!(message.contains(what), "{sources:?}: {message}");
        }
    }
    let resp = p.hub.get(routes::TRANSFERS, &p.cookie).await;
    let list: TransferList = resp.json().await.unwrap();
    assert!(list.jobs.is_empty(), "nothing was created: {list:?}");
    assert!(p.da("a/b.txt").exists() && p.da("a/sub/c.txt").exists());

    // Siblings that only share a name prefix are fine.
    let job = p.copy(&["a", "a2"], "inbox").await;
    let job = p.wait_done(&job.id).await;
    assert_eq!(job.items.len(), 2);
    assert_eq!(names_in(&p.db("inbox")), ["a", "a2"]);
    p.stop().await;
}

/// Failed jobs keep their partial copies on the destination until they are
/// cancelled, removed or cleared. Clearing several at once must leave no
/// stage behind (the cleanups of the cancelled jobs must not shadow each
/// other).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_several_failed_jobs_leaves_no_stage_behind() {
    use std::os::unix::fs::PermissionsExt;
    let p = Pair::start().await;
    let names = ["p1", "p2", "p3", "p4", "p5"];
    for n in names {
        put(&p.files_a, &format!("{n}/ok.txt"), &pattern(20_000, 5));
        put(&p.files_a, &format!("{n}/locked.txt"), b"nobody reads this");
        std::fs::set_permissions(
            p.da(&format!("{n}/locked.txt")),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
    }
    if std::fs::read(p.da("p1/locked.txt")).is_ok() {
        // Running as a user that can read anything: nothing can fail here.
        p.stop().await;
        return;
    }
    let inbox = p.db("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let mut ids = Vec::new();
    for n in names {
        ids.push(p.copy(&[n], "inbox").await.id);
    }
    for id in &ids {
        let job = p.wait_finished(id, 30).await;
        assert_eq!(job.state, TransferState::Failed, "{job:#?}");
    }
    assert_eq!(
        stages(&inbox).len(),
        names.len(),
        "each failure keeps its stage"
    );

    let resp = p
        .hub
        .post_json(routes::TRANSFERS_CLEAR, Some(&p.cookie), json!({}))
        .await;
    assert_eq!(resp.status(), 204);
    let list: TransferList = p
        .hub
        .get(routes::TRANSFERS, &p.cookie)
        .await
        .json()
        .await
        .unwrap();
    assert!(list.jobs.is_empty(), "{list:?}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !stages(&inbox).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "stages left after clearing: {:?}",
            stages(&inbox)
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(names_in(&inbox).is_empty(), "{:?}", names_in(&inbox));
    for n in names {
        std::fs::set_permissions(
            p.da(&format!("{n}/locked.txt")),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }
    p.stop().await;
}
