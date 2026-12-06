//! Verified copies that get interrupted (M5): the user pauses or cancels, a
//! connection drops, an agent or the hub restarts, a node goes offline, or
//! the destination's partial copy is corrupted. Every copy that completes
//! must be byte-identical to its source.
//!
//! The hub's `max_bytes_per_sec` paces these copies so that a few MiB take
//! several seconds: that is the window in which the tests interrupt them.
//! They look at the destination's stage file (`.keepnet-partial-*` next to
//! the final name) to know how far a copy got and to prove that it continued
//! from there instead of starting over.

mod common;

use common::transfers::*;
use keepnet_proto::api::{TransferItemStatus, TransferJob, TransferState};
use keepnet_proto::routes;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

fn item(job: &TransferJob, i: usize) -> &keepnet_proto::api::TransferItem {
    &job.items[i]
}

const KIB: usize = 1024;
const SIZE: usize = 4 * 1024 * KIB;
/// The pace: the copy of [`SIZE`] bytes takes about 8 s.
const BPS: u64 = 512 * KIB as u64;
/// How much the destination has staged when a test interrupts the copy.
const STAGED: u64 = 1024 * KIB as u64;
/// A resumed copy must never fall back below this many staged bytes: the
/// destination confirmed (and fsynced) far more than that before the
/// interruption.
const FLOOR: u64 = 128 * KIB as u64;

struct Big {
    p: Pair,
    data: Vec<u8>,
    /// node-b's `inbox` folder (the destination, where the stage appears).
    inbox: PathBuf,
}

/// A paced hub with two nodes and a [`SIZE`] file `big.bin` on node-a.
async fn big_pair() -> Big {
    let p = Pair::start_with("", "", throttled(BPS)).await;
    let data = pattern(SIZE, 11);
    put(&p.files_a, "big.bin", &data);
    let inbox = p.db("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    Big { p, data, inbox }
}

impl Big {
    /// Starts the copy and waits until [`STAGED`] bytes are on node-b.
    async fn start(&self) -> String {
        let job = self.p.copy(&["big.bin"], "inbox").await;
        let len = self.p.wait_stage_len(&self.inbox, STAGED).await;
        assert!(len < SIZE as u64, "the copy was already over: {len}");
        job.id
    }

    /// The copy finished: the final file is identical and no stage is left.
    fn assert_identical(&self) {
        let copied = std::fs::read(self.inbox.join("big.bin")).expect("the copied file");
        assert_eq!(copied.len(), self.data.len());
        assert!(
            blake3::hash(&copied) == blake3::hash(&self.data),
            "the copy differs from the source"
        );
        assert!(
            stages(&self.inbox).is_empty(),
            "stage left behind: {:?}",
            stages(&self.inbox)
        );
    }

    /// The staged lengths seen while finishing never fell back near zero.
    fn assert_continued(seen: &[u64]) {
        assert!(!seen.is_empty(), "the stage was never observed");
        let low = *seen.iter().min().unwrap();
        assert!(
            low >= FLOOR,
            "the copy started over: stage lengths seen {seen:?}"
        );
    }
}

/// The user pauses (nothing moves), then resumes where it stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume() {
    let big = big_pair().await;
    let p = &big.p;
    let id = big.start().await;

    let job = p.pause(&id).await;
    assert_eq!(job.state, TransferState::Paused);
    let staged = p.settle_stage_len(&big.inbox).await;
    assert!(staged >= STAGED && staged < SIZE as u64, "{staged}");
    let before = p.job(&id).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let after = p.job(&id).await;
    assert_eq!(after.state, TransferState::Paused, "{after:#?}");
    assert_eq!(
        after.bytes_done, before.bytes_done,
        "nothing moves while paused"
    );
    assert_eq!(stage_len(&big.inbox), Some(staged));

    let job = p.resume(&id).await;
    assert!(
        matches!(job.state, TransferState::Queued | TransferState::Running),
        "{job:?}"
    );
    let seen = p.wait_done_watching_stage(&id, &big.inbox).await;
    Big::assert_continued(&seen);
    big.assert_identical();
    let done = p.job(&id).await;
    assert_eq!(done.items[0].status, TransferItemStatus::Done);
    assert_eq!(done.bytes_done, SIZE as u64);
    big.p.stop().await;
}

/// What the destination confirmed is shown (and stored) when a job is paused,
/// not only at the end of the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_job_reports_the_bytes_already_copied() {
    let big = big_pair().await;
    let p = &big.p;
    let id = big.start().await;
    p.pause(&id).await;
    let staged = p.settle_stage_len(&big.inbox).await;
    let job = p.job(&id).await;
    assert_eq!(job.state, TransferState::Paused);
    assert!(
        job.bytes_done > 0 && job.bytes_done <= staged,
        "{staged} bytes are staged on node-b but the job says {} are done: {job:#?}",
        job.bytes_done
    );
    p.cancel(&id).await;
    big.p.stop().await;
}

/// Cancel removes the stage, ends the job as `cancelled` (audited), and a
/// retry copies the file again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_removes_the_stage_and_retry_completes() {
    let big = big_pair().await;
    let p = &big.p;
    let id = big.start().await;

    let job = p.cancel(&id).await;
    assert_eq!(job.state, TransferState::Cancelled, "{job:#?}");
    // The agents stop and the destination drops its stage shortly after.
    let inbox = big.inbox.clone();
    common::eventually(30, "the stage to be removed", move || {
        stages(&inbox).is_empty()
    })
    .await;
    let job = p.job(&id).await;
    assert_eq!(job.state, TransferState::Cancelled);
    assert_eq!(
        job.items[0].status,
        TransferItemStatus::Cancelled,
        "{job:#?}"
    );
    assert!(job.finished_at_ms.is_some());
    assert!(
        !big.inbox.join("big.bin").exists(),
        "nothing appears at the final name"
    );
    assert!(
        names_in(&big.inbox).is_empty(),
        "{:?}",
        names_in(&big.inbox)
    );
    let rows = p.audit("transfer.copy").await;
    assert!(
        rows.iter().any(|r| r.result == "cancelled"),
        "the cancelled job is audited: {rows:?}"
    );

    // Retry starts the cancelled item again.
    let job = p.retry(&id).await;
    assert!(
        matches!(job.state, TransferState::Queued | TransferState::Running),
        "{job:?}"
    );
    p.wait_done(&id).await;
    big.assert_identical();
    let rows = p.audit("transfer.copy").await;
    assert!(rows.iter().any(|r| r.result == "ok"), "{rows:?}");
    big.p.stop().await;
}

/// A byte of the staged data goes bad while the job is paused. Both sides
/// rehash the prefix when it resumes, so the digests differ: the file fails
/// with `hash_mismatch`, its stage is discarded and nothing is put in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrupted_stage_fails_with_hash_mismatch() {
    let big = big_pair().await;
    let p = &big.p;
    let id = big.start().await;

    p.pause(&id).await;
    p.settle_stage_len(&big.inbox).await;
    let stage = stages(&big.inbox).remove(0);
    {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&stage)
            .unwrap();
        f.seek(SeekFrom::Start(10)).unwrap();
        let mut b = [0u8; 1];
        std::io::Read::read_exact(&mut f, &mut b).unwrap();
        f.seek(SeekFrom::Start(10)).unwrap();
        f.write_all(&[b[0] ^ 0xff]).unwrap();
        f.sync_all().unwrap();
    }
    p.resume(&id).await;

    let job = p.wait_state(&id, TransferState::Failed, 60).await;
    let it = &job.items[0];
    assert_eq!(it.status, TransferItemStatus::Failed, "{it:?}");
    assert_eq!(
        code_of(it.error.as_ref().expect("an error")),
        "hash_mismatch",
        "{it:?}"
    );
    assert_eq!(it.files_done, 0);
    let inbox = big.inbox.clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !stages(&inbox).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the bad stage was not discarded: {:?} (length {:?})",
            names_in(&inbox),
            stage_len(&inbox)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !big.inbox.join("big.bin").exists(),
        "a copy that failed verification never appears at the final name"
    );
    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "hash_mismatch", "{rows:?}");

    // The bad copy is gone, so a retry copies the file from scratch.
    p.retry(&id).await;
    p.wait_done(&id).await;
    big.assert_identical();
    big.p.stop().await;
}

/// A byte goes wrong on its way (a test hook flips one in the hub's relay)
/// during a fresh copy, not a resume. The two digests differ at the end: the
/// file fails with `hash_mismatch`, the bad copy and its stage are removed
/// and nothing shows at the final name. A retry copies it again, correctly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_byte_flipped_in_flight_fails_a_fresh_copy() {
    let p = Pair::start().await;
    let jobs = &p.hub.hub.state().transfer_jobs;
    let data = pattern(1536 * KIB, 21);
    put(&p.files_a, "a.bin", &data);
    let inbox = p.db("inbox");
    std::fs::create_dir_all(&inbox).unwrap();

    jobs.corrupt_a_relayed_file_after(0);
    let id = p.copy(&["a.bin"], "inbox").await.id;
    let job = p.wait_state(&id, TransferState::Failed, 60).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Failed, "{it:?}");
    let error = it.error.as_ref().expect("an error");
    assert_eq!(code_of(error), "hash_mismatch", "{it:?}");
    assert!(
        error.message.contains("different copy") && error.message.contains("discarded"),
        "{}",
        error.message
    );
    assert_eq!(it.files_done, 0);
    common::eventually(20, "the bad stage to be removed", || {
        stages(&inbox).is_empty()
    })
    .await;
    assert!(
        names_in(&inbox).is_empty(),
        "a copy that failed verification leaves nothing: {:?}",
        names_in(&inbox)
    );
    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "hash_mismatch", "{rows:?}");
    assert_eq!(jobs.relays_started(), 1);

    // The hook fired once: the retry starts from zero and verifies.
    p.retry(&id).await;
    p.wait_done(&id).await;
    assert_eq!(jobs.relays_started(), 2, "the file was relayed once more");
    let copied = std::fs::read(inbox.join("a.bin")).unwrap();
    assert!(blake3::hash(&copied) == blake3::hash(&data), "identical");
    assert!(stages(&inbox).is_empty());
    let rows = p.audit("transfer.copy").await;
    assert!(
        rows.iter().any(|r| r.result == "hash_mismatch") && rows.iter().any(|r| r.result == "ok"),
        "{rows:?}"
    );
    p.stop().await;
}

/// One file of a folder arrives different. That file fails, the others are
/// verified and kept in the stage, and the item fails with the stage kept
/// (nothing at the final name). A retry copies only the failed file, then
/// finishes the folder with every file correct.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mismatch_in_one_file_of_a_folder_fails_only_that_file() {
    let p = Pair::start().await;
    let jobs = &p.hub.hub.state().transfer_jobs;
    let tree = p.files_a.join("tree");
    put(&tree, "one.bin", &pattern(300 * KIB, 31));
    put(&tree, "sub/two.bin", &pattern(300 * KIB, 32));
    put(&tree, "three.bin", &pattern(300 * KIB, 33));
    put(&tree, "four.txt", b"small\n");
    put(&tree, "zero.bin", b"");
    let inbox = p.db("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let want = snapshot(&tree);

    // The second file that has bytes to relay goes wrong.
    jobs.corrupt_a_relayed_file_after(1);
    let id = p.copy(&["tree"], "inbox").await.id;
    let job = p.wait_state(&id, TransferState::Failed, 60).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Failed, "{it:?}");
    assert_eq!(it.files_total, 5, "{it:?}");
    assert_eq!(it.files_failed, 1, "{it:?}");
    assert_eq!(it.files_done, 4, "the other files finished: {it:?}");
    assert_eq!(it.failures.len(), 1, "{it:?}");
    let bad = it.failures[0].rel.clone();
    assert_eq!(code_of(&it.failures[0].error), "hash_mismatch", "{it:?}");
    assert!(
        want.get(&bad).is_some_and(|n| n.len > 0),
        "{bad:?} is one of the files"
    );
    assert_eq!(
        jobs.relays_started(),
        4,
        "every file with bytes was relayed"
    );

    // The stage is kept, holding the good files and not the bad one; nothing
    // is at the final name.
    assert!(!inbox.join("tree").exists(), "{:?}", names_in(&inbox));
    let stage = stages(&inbox);
    assert_eq!(stage.len(), 1, "the stage is kept: {:?}", names_in(&inbox));
    let staged = snapshot(&stage[0]);
    assert!(!staged.contains_key(&bad), "the bad copy was discarded");
    for (rel, node) in &want {
        if rel.is_empty() || node.kind == Kind::Dir || *rel == bad {
            continue;
        }
        let got = staged
            .get(rel)
            .unwrap_or_else(|| panic!("{rel:?} is missing from the stage"));
        assert_eq!(got.digest, node.digest, "{rel:?} in the stage is intact");
    }
    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "hash_mismatch", "{rows:?}");

    // Retry: only the failed file is copied again.
    p.retry(&id).await;
    let job = p.wait_done(&id).await;
    assert_eq!(item(&job, 0).status, TransferItemStatus::Done);
    assert_eq!(
        jobs.relays_started(),
        5,
        "only the failed file was relayed again"
    );
    assert_same_content(&want, &snapshot(&inbox.join("tree")), "the retried copy");
    assert_same_mtimes(&want, &snapshot(&inbox.join("tree")), "the retried copy");
    assert!(stages(&inbox).is_empty(), "{:?}", stages(&inbox));
    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].result, "ok", "{rows:?}");
    p.stop().await;
}

/// The user cancels while the destination node is offline: the stage can't
/// be removed yet, so the hub remembers it and sends `ReceiveAbort` when the
/// node reconnects. The job stays cancelled and no stage is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_while_the_destination_is_offline_cleans_up_on_reconnect() {
    let mut big = big_pair().await;
    let id = big.start().await;

    big.p.b.stop_keeping_config().await;
    big.p
        .wait_job(&id, 30, "the job to wait for node-b", |j| {
            j.state == TransferState::WaitingNode
        })
        .await;
    let job = big.p.cancel(&id).await;
    assert_eq!(job.state, TransferState::Cancelled, "{job:#?}");
    // Node-b can't be told: its stage is still on disk, and stays there for
    // as long as the node is away.
    assert!(
        !stages(&big.inbox).is_empty(),
        "the stage is on node-b's disk"
    );
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!stages(&big.inbox).is_empty(), "nothing can remove it yet");
    assert_eq!(big.p.job(&id).await.state, TransferState::Cancelled);

    // The node returns: the hub sends the abort by itself.
    big.p.b.restart(&big.p.hub, &big.p.cookie).await;
    let inbox = big.inbox.clone();
    common::eventually(
        30,
        "the stage to be removed after the reconnect",
        move || stages(&inbox).is_empty(),
    )
    .await;
    assert!(
        names_in(&big.inbox).is_empty(),
        "{:?}",
        names_in(&big.inbox)
    );
    let job = big.p.job(&id).await;
    assert_eq!(job.state, TransferState::Cancelled, "{job:#?}");
    let rows = big.p.audit("transfer.copy").await;
    assert!(rows.iter().any(|r| r.result == "cancelled"), "{rows:?}");

    // And the job can be retried from scratch.
    big.p.retry(&id).await;
    big.p.wait_done(&id).await;
    big.assert_identical();
    big.p.stop().await;
}

/// The destination's connection is cut mid-copy. The agent reconnects, the
/// job carries on from what the destination had confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_the_destination_connection_drops() {
    let big = big_pair().await;
    let p = &big.p;
    let id = big.start().await;
    let staged = stage_len(&big.inbox).unwrap_or(0);
    assert!(staged >= STAGED);

    p.hub
        .hub
        .state()
        .agents
        .disconnect(&p.id_b, None, 1001, "test");
    let seen = p.wait_done_watching_stage(&id, &big.inbox).await;
    Big::assert_continued(&seen);
    big.assert_identical();
    assert_eq!(p.job(&id).await.items[0].status, TransferItemStatus::Done);
    big.p.stop().await;
}

/// Same for the source's connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_the_source_connection_drops() {
    let big = big_pair().await;
    let p = &big.p;
    let id = big.start().await;

    p.hub
        .hub
        .state()
        .agents
        .disconnect(&p.id_a, None, 1001, "test");
    let seen = p.wait_done_watching_stage(&id, &big.inbox).await;
    Big::assert_continued(&seen);
    big.assert_identical();
    big.p.stop().await;
}

/// The destination agent restarts: the job waits for `node-b`, then goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_the_destination_agent_restarts() {
    let mut big = big_pair().await;
    let id = big.start().await;

    big.p.b.stop_keeping_config().await;
    let job = big
        .p
        .wait_job(&id, 30, "the job to wait for node-b", |j| {
            j.state == TransferState::WaitingNode
        })
        .await;
    assert_eq!(job.waiting_for.as_deref(), Some("node-b"), "{job:#?}");
    assert!(
        stage_len(&big.inbox).unwrap_or(0) >= FLOOR,
        "the stage stays while the agent is down"
    );

    big.p.b.restart(&big.p.hub, &big.p.cookie).await;
    let seen = big.p.wait_done_watching_stage(&id, &big.inbox).await;
    Big::assert_continued(&seen);
    big.assert_identical();
    let job = big.p.job(&id).await;
    assert!(job.waiting_for.is_none(), "{job:#?}");
    big.p.stop().await;
}

/// The source agent restarts: the job waits for `node-a`, then goes on (the
/// destination keeps its stage; the restarted source rehashes the prefix).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_the_source_agent_restarts() {
    let mut big = big_pair().await;
    let id = big.start().await;

    big.p.a.stop_keeping_config().await;
    let job = big
        .p
        .wait_job(&id, 30, "the job to wait for node-a", |j| {
            j.state == TransferState::WaitingNode
        })
        .await;
    assert_eq!(job.waiting_for.as_deref(), Some("node-a"), "{job:#?}");

    big.p.a.restart(&big.p.hub, &big.p.cookie).await;
    let seen = big.p.wait_done_watching_stage(&id, &big.inbox).await;
    Big::assert_continued(&seen);
    big.assert_identical();
    big.p.stop().await;
}

/// A node that stays offline for a while never fails the job: it waits, with
/// no attempt limit, and finishes once the node is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waits_while_a_node_is_offline_and_finishes_when_it_returns() {
    let mut big = big_pair().await;
    let id = big.start().await;

    big.p.b.stop_keeping_config().await;
    big.p
        .wait_job(&id, 30, "the job to wait for node-b", |j| {
            j.state == TransferState::WaitingNode
        })
        .await;
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let job = big.p.job(&id).await;
        assert_eq!(job.state, TransferState::WaitingNode, "{job:#?}");
        assert_eq!(job.waiting_for.as_deref(), Some("node-b"));
    }
    assert!(
        big.p.audit("transfer.").await.is_empty(),
        "waiting is not the end of an item"
    );
    // A user can still pause a job that is waiting.
    let paused = big.p.pause(&id).await;
    assert_eq!(paused.state, TransferState::Paused);

    big.p.b.restart(&big.p.hub, &big.p.cookie).await;
    // The runner looks at its jobs about once a second: stay a few ticks.
    big.p
        .assert_stays(&id, TransferState::Paused, Duration::from_secs(4))
        .await;
    big.p.resume(&id).await;
    let seen = big.p.wait_done_watching_stage(&id, &big.inbox).await;
    Big::assert_continued(&seen);
    big.assert_identical();
    big.p.stop().await;
}

/// The hub restarts mid-copy. The job (stored in the hub's database) goes
/// back to the queue, the agents reconnect, and it finishes by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_a_hub_restart() {
    let big = big_pair().await;
    let id = big.start().await;
    let Big { p, data, inbox } = big;

    let p = p.restart_hub(throttled(BPS)).await;
    let job = p.job(&id).await;
    assert!(
        !matches!(job.state, TransferState::Failed | TransferState::Cancelled),
        "the job survived the restart: {job:#?}"
    );
    assert_eq!(job.items.len(), 1);
    let seen = p.wait_done_watching_stage(&id, &inbox).await;
    Big::assert_continued(&seen);
    let big = Big { p, data, inbox };
    big.assert_identical();
    assert_eq!(
        big.p.job(&id).await.items[0].status,
        TransferItemStatus::Done
    );
    let rows = big.p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "one row, not one per attempt: {rows:?}");
    big.p.stop().await;
}

/// A paused job stays paused across a hub restart, and resumes on request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_job_stays_paused_across_a_hub_restart() {
    let big = big_pair().await;
    let id = big.start().await;
    let Big { p, data, inbox } = big;
    p.pause(&id).await;
    p.settle_stage_len(&inbox).await;

    let p = p.restart_hub(throttled(BPS)).await;
    p.assert_stays(&id, TransferState::Paused, Duration::from_secs(4))
        .await;
    p.resume(&id).await;
    let seen = p.wait_done_watching_stage(&id, &inbox).await;
    Big::assert_continued(&seen);
    let big = Big { p, data, inbox };
    big.assert_identical();
    big.p.stop().await;
}

/// The test harness itself: a hub restarted on the same data folder gets both
/// agents back at the address they already have, with their node ids
/// unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hub_restart_helper_brings_both_agents_back() {
    let p = Pair::start().await;
    let (a, b) = (p.id_a.clone(), p.id_b.clone());
    let (old_addr, proxy) = (p.hub.hub.addr, p.proxy.addr);
    let p = p.restart_hub(|_| {}).await;
    assert_ne!(p.hub.hub.addr, old_addr, "a new hub on a new free port");
    assert_eq!(p.proxy.addr, proxy, "the agents' address stays");
    assert_eq!(p.node_id("node-a").await, a);
    assert_eq!(p.node_id("node-b").await, b);
    assert!(p.hub.hub.state().agents.is_online(&a));
    assert!(p.hub.hub.state().agents.is_online(&b));
    p.stop().await;
}

// --- Finishing is never done twice --------------------------------------------

/// What the database looked like if the hub had died after the destination
/// finished every item of the job but before the answers were saved: the job
/// and its items running, the stage still marked open and "finishing".
fn forget_the_finish(data: &std::path::Path, job: &str) {
    edit_db(
        data,
        &format!(
            "UPDATE transfer_jobs SET state='running', finished_at=NULL WHERE id='{job}'; \
             UPDATE transfer_items SET status='running', dest=NULL, stage_open=1, finishing=1 \
             WHERE job_id='{job}';"
        ),
    );
}

/// A destination with old versions of the names the job copies, and a
/// source with a file and a small tree.
fn crash_setup(p: &Pair) {
    put(&p.files_a, "doc.txt", &pattern(30_000, 21));
    put(&p.files_a, "tree/one.txt", &pattern(1_000, 22));
    put(&p.files_a, "tree/sub/two.bin", &pattern(70_000, 23));
    put(&p.files_a, "tree/zero.bin", b"");
    set_mtime(&p.da("doc.txt"), stamp(10));
    set_mtime(&p.da("tree/one.txt"), stamp(20));
    set_mtime(&p.da("tree/sub/two.bin"), stamp(30));
    set_mtime(&p.da("tree/zero.bin"), stamp(35));
    set_mtime(&p.da("tree/sub"), stamp(40));
    set_mtime(&p.da("tree"), stamp(50));
    put(&p.files_b, "inbox/doc.txt", b"the old document");
    put(&p.files_b, "inbox/tree/old.txt", b"the old tree");
}

/// The hub crashes after the destination moved a copy into place. On the
/// next start the item finishes by asking again: the destination answers with
/// the copy it made. Nothing is replaced twice (that would trash the good
/// copy and leave an empty one), no numbered name appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_finish_changes_nothing_on_replace() {
    let p = Pair::start().await;
    crash_setup(&p);
    let created = p
        .start_job("copy", &["doc.txt", "tree"], "inbox", Some("replace"))
        .await;
    p.wait_done(&created.id).await;
    let inbox = p.db("inbox");
    let before = snapshot(&inbox);
    assert_eq!(before["doc.txt"].len, 30_000);
    let trashed = p.trash_items("node-b").await.len();
    assert_eq!(trashed, 2, "the two old items went to the trash once");

    let id = created.id.clone();
    let p = p
        .restart_hub_with(|_| {}, |data| forget_the_finish(data, &id), true)
        .await;
    let job = p.wait_done(&id).await;
    for it in &job.items {
        assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
        assert!(it.dest.is_some(), "{it:?}");
    }
    assert_eq!(
        item(&job, 0).dest.as_deref(),
        Some(p.pb("inbox/doc.txt").as_str())
    );
    assert_eq!(
        item(&job, 1).dest.as_deref(),
        Some(p.pb("inbox/tree").as_str())
    );
    let after = snapshot(&inbox);
    assert_same_content(&before, &after, "the destination");
    assert_same_mtimes(&before, &after, "the destination");
    assert_eq!(names_in(&inbox), ["doc.txt", "tree"]);
    assert!(stages(&inbox).is_empty(), "{:?}", stages(&inbox));
    assert_eq!(
        p.trash_items("node-b").await.len(),
        trashed,
        "nothing more was trashed"
    );
    p.stop().await;
}

/// Same crash with `keep_both`: the numbered copies stay the only ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_finish_changes_nothing_on_keep_both() {
    let p = Pair::start().await;
    crash_setup(&p);
    let created = p
        .start_job("copy", &["doc.txt", "tree"], "inbox", Some("keep_both"))
        .await;
    let job = p.wait_done(&created.id).await;
    assert_eq!(
        item(&job, 0).dest.as_deref(),
        Some(p.pb("inbox/doc (1).txt").as_str())
    );
    assert_eq!(
        item(&job, 1).dest.as_deref(),
        Some(p.pb("inbox/tree (1)").as_str())
    );
    let inbox = p.db("inbox");
    let before = snapshot(&inbox);

    let id = created.id.clone();
    let p = p
        .restart_hub_with(|_| {}, |data| forget_the_finish(data, &id), true)
        .await;
    let job = p.wait_done(&id).await;
    assert_eq!(
        item(&job, 0).dest.as_deref(),
        Some(p.pb("inbox/doc (1).txt").as_str())
    );
    assert_eq!(
        item(&job, 1).dest.as_deref(),
        Some(p.pb("inbox/tree (1)").as_str())
    );
    assert_same_content(&before, &snapshot(&inbox), "the destination");
    assert_eq!(
        names_in(&inbox),
        ["doc (1).txt", "doc.txt", "tree", "tree (1)"]
    );
    assert!(stages(&inbox).is_empty());
    p.stop().await;
}

/// Same crash with `ask`, on a free name: the item must not run into a
/// conflict with its own copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_finish_is_no_conflict_with_the_item_s_own_copy() {
    let p = Pair::start().await;
    crash_setup(&p);
    std::fs::remove_file(p.db("inbox/doc.txt")).unwrap();
    std::fs::remove_dir_all(p.db("inbox/tree")).unwrap();
    let created = p
        .start_job("copy", &["doc.txt", "tree"], "inbox", None)
        .await;
    p.wait_done(&created.id).await;
    let inbox = p.db("inbox");
    let before = snapshot(&inbox);

    let id = created.id.clone();
    let p = p
        .restart_hub_with(|_| {}, |data| forget_the_finish(data, &id), true)
        .await;
    let job = p.wait_done(&id).await;
    assert!(
        job.items
            .iter()
            .all(|i| i.status == TransferItemStatus::Done && i.existing.is_none()),
        "{job:#?}"
    );
    assert_same_content(&before, &snapshot(&inbox), "the destination");
    p.stop().await;
}

/// A move whose copy is in place but whose source can't be reached (its node
/// is offline) can be paused, resumed and restarted without ever opening the
/// finished copy's stage again, and ends with the source in the trash.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_waiting_to_trash_its_source_survives_pause_and_resume() {
    let mut p = Pair::start().await;
    let data = pattern(50_000, 31);
    put(&p.files_a, "f.bin", &data);
    set_mtime(&p.da("f.bin"), stamp(77));
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    // Copy first (the source stays), then make the job look like a move that
    // is about to trash its source.
    let created = p
        .start_job("copy", &["f.bin"], "inbox", Some("replace"))
        .await;
    p.wait_done(&created.id).await;
    let before = snapshot(&p.db("inbox"));
    p.a.stop_keeping_config().await;
    let id = created.id.clone();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| {
                edit_db(
                    data,
                    &format!(
                        "UPDATE transfer_jobs SET kind='move', state='running', finished_at=NULL \
                         WHERE id='{id}'; \
                         UPDATE transfer_items SET status='running' WHERE job_id='{id}';"
                    ),
                )
            },
            false,
        )
        .await;
    common::agent::wait_online(&p.hub, &p.cookie, "node-b").await;
    let job = p
        .wait_job(&id, 30, "the job to wait for node-a", |j| {
            j.state == TransferState::WaitingNode
        })
        .await;
    assert_eq!(job.waiting_for.as_deref(), Some("node-a"), "{job:#?}");
    assert_eq!(
        item(&job, 0).dest.as_deref(),
        Some(p.pb("inbox/f.bin").as_str())
    );

    // Pause and resume while it waits, then once more across a restart.
    assert_eq!(p.pause(&id).await.state, TransferState::Paused);
    p.resume(&id).await;
    p.wait_job(&id, 30, "the job to wait again", |j| {
        j.state == TransferState::WaitingNode
    })
    .await;
    assert_eq!(p.pause(&id).await.state, TransferState::Paused);
    let mut p = p.restart_hub_with(|_| {}, |_| {}, false).await;
    common::agent::wait_online(&p.hub, &p.cookie, "node-b").await;
    assert_eq!(p.job(&id).await.state, TransferState::Paused);
    p.resume(&id).await;
    p.wait_job(&id, 30, "the job to wait for node-a", |j| {
        j.state == TransferState::WaitingNode
    })
    .await;
    assert_eq!(std::fs::read(p.db("inbox/f.bin")).unwrap(), data);
    assert!(stages(&p.db("inbox")).is_empty());
    assert!(
        p.da("f.bin").exists(),
        "the source stays while node-a is away"
    );

    p.a.restart(&p.hub, &p.cookie).await;
    let job = p.wait_done(&id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert!(it.source_kept.is_none(), "{it:?}");
    assert_same_content(&before, &snapshot(&p.db("inbox")), "the copy");
    assert_eq!(names_in(&p.db("inbox")), ["f.bin"], "no second copy");
    assert!(!p.da("f.bin").exists(), "the source went to the trash");
    assert_eq!(p.trash_items("node-a").await.len(), 1);
    assert!(
        p.trash_items("node-b").await.is_empty(),
        "the finished copy was not replaced"
    );
    p.stop().await;
}

/// The stage on the destination vanished (somebody removed it) after some
/// files of a folder were verified. A retry copies those files again; it
/// doesn't finish a tree that is missing them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vanished_stage_is_copied_again_on_retry() {
    use std::os::unix::fs::PermissionsExt;
    let p = Pair::start().await;
    put(&p.files_a, "proj/a-first.txt", &pattern(40_000, 41));
    put(&p.files_a, "proj/b-locked.txt", &pattern(9_000, 42));
    std::fs::set_permissions(
        p.da("proj/b-locked.txt"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    if std::fs::read(p.da("proj/b-locked.txt")).is_ok() {
        p.stop().await;
        return;
    }
    let inbox = p.db("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let created = p.copy(&["proj"], "inbox").await;
    let job = p.wait_finished(&created.id, 30).await;
    assert_eq!(job.state, TransferState::Failed, "{job:#?}");
    let stage = stages(&inbox).remove(0);
    assert!(stage.join("a-first.txt").exists(), "one file was verified");

    std::fs::set_permissions(
        p.da("proj/b-locked.txt"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    std::fs::remove_dir_all(&stage).unwrap();
    p.retry(&created.id).await;
    let job = p.wait_done(&created.id).await;
    assert_eq!(item(&job, 0).status, TransferItemStatus::Done, "{job:#?}");
    assert_eq!(
        std::fs::read(inbox.join("proj/a-first.txt")).unwrap(),
        pattern(40_000, 41)
    );
    assert_eq!(
        std::fs::read(inbox.join("proj/b-locked.txt")).unwrap(),
        pattern(9_000, 42)
    );
    assert!(stages(&inbox).is_empty());
    p.stop().await;
}

// --- Audit rows are written once ------------------------------------------------

const TRANSFER_ROWS: &str = "SELECT COUNT(*) FROM audit_log WHERE action LIKE 'transfer.%'";

/// The crash that `forget_the_finish` stands for loses the whole write that
/// would have saved the item as ended; the item's audit row is part of that
/// write, so it is lost too. The replay ends the item and writes the row
/// once, and a job that is replayed after every item was saved as ended
/// writes nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_finish_writes_one_audit_row() {
    let p = Pair::start().await;
    put(&p.files_a, "doc.txt", &pattern(30_000, 21));
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let created = p.copy(&["doc.txt"], "inbox").await;
    p.wait_done(&created.id).await;
    assert_eq!(p.audit("transfer.copy").await.len(), 1);

    // The hub died before the answer was saved: neither the item as ended
    // nor its audit row exists.
    let id = created.id.clone();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| {
                forget_the_finish(data, &id);
                edit_db(
                    data,
                    "DELETE FROM audit_log WHERE action LIKE 'transfer.%';",
                );
                assert_eq!(query_count(data, TRANSFER_ROWS), 0);
            },
            true,
        )
        .await;
    p.wait_done(&id).await;
    let rows = p.audit("transfer.copy").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, "ok");
    assert_eq!(names_in(&p.db("inbox")), ["doc.txt"], "no second copy");

    // The hub died after the item was saved as ended (and audited) but
    // before the job was: the replay finds nothing to do.
    let id = created.id.clone();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| {
                edit_db(
                    data,
                    &format!(
                        "UPDATE transfer_jobs SET state='running', finished_at=NULL WHERE id='{id}';"
                    ),
                );
                assert_eq!(query_count(data, TRANSFER_ROWS), 1);
            },
            true,
        )
        .await;
    p.wait_done(&created.id).await;
    assert_eq!(p.audit("transfer.copy").await.len(), 1);
    p.stop().await;
}

// --- Shutdown and the last steps of a move -----------------------------------------

/// A shutdown that begins while a move trashes its source waits for that
/// step: the source is in the trash, the item is saved as done and its audit
/// row is written, all before the hub is gone. The next start has nothing
/// left to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shutdown_waits_for_a_move_to_trash_its_source() {
    let p = Pair::start().await;
    put(&p.files_a, "f.bin", &pattern(40_000, 51));
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    p.hub.hub.state().transfer_jobs.set_finish_pause_ms(2_000);
    let created = p.start_job("move", &["f.bin"], "inbox", None).await;
    p.wait_job(&created.id, 30, "the trashing step", |j| {
        j.phase == Some(keepnet_proto::api::TransferPhase::Trashing)
    })
    .await;

    let source = p.da("f.bin");
    let id = created.id.clone();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| {
                // The hub has stopped; this is what it left behind.
                assert!(!source.exists(), "the source was not trashed before the stop");
                assert_eq!(
                    query_count(
                        data,
                        &format!(
                            "SELECT COUNT(*) FROM transfer_items WHERE job_id='{id}' AND status='done'"
                        )
                    ),
                    1,
                    "the item was saved as done"
                );
                assert_eq!(
                    query_count(
                        data,
                        "SELECT COUNT(*) FROM audit_log WHERE action='transfer.move' AND result='ok'"
                    ),
                    1,
                    "its audit row was written"
                );
            },
            true,
        )
        .await;
    let job = p.wait_done(&created.id).await;
    assert!(item(&job, 0).source_kept.is_none(), "{job:#?}");
    assert_eq!(p.audit("transfer.move").await.len(), 1);
    assert_eq!(p.trash_items("node-a").await.len(), 1);
    p.stop().await;
}

/// A shutdown doesn't wait for a node that is away: a step that needs it is
/// left for the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shutdown_does_not_wait_for_an_offline_node() {
    let mut p = Pair::start().await;
    put(&p.files_a, "f.bin", &pattern(40_000, 52));
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let created = p.copy(&["f.bin"], "inbox").await;
    p.wait_done(&created.id).await;
    p.a.stop_keeping_config().await;
    let id = created.id.clone();
    let started = std::time::Instant::now();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| {
                edit_db(
                    data,
                    &format!(
                        "UPDATE transfer_jobs SET kind='move', state='running', finished_at=NULL \
                         WHERE id='{id}'; \
                         UPDATE transfer_items SET status='running' WHERE job_id='{id}';"
                    ),
                )
            },
            false,
        )
        .await;
    common::agent::wait_online(&p.hub, &p.cookie, "node-b").await;
    p.wait_job(&id, 30, "the job to wait for node-a", |j| {
        j.state == TransferState::WaitingNode
    })
    .await;
    let again = std::time::Instant::now();
    let mut p = p.restart_hub_with(|_| {}, |_| {}, false).await;
    assert!(
        again.elapsed() < Duration::from_secs(20),
        "the restart waited for the offline node: {:?} (first start {:?})",
        again.elapsed(),
        started.elapsed()
    );
    common::agent::wait_online(&p.hub, &p.cookie, "node-b").await;
    p.a.restart(&p.hub, &p.cookie).await;
    p.wait_done(&id).await;
    p.stop().await;
}

// --- A move whose source is already gone -------------------------------------------

/// A move job whose copy is in place and whose source is about to be trashed,
/// as the database looks when the hub died around the trash step.
fn become_a_move_at_the_trash_step(data: &std::path::Path, job: &str) {
    edit_db(
        data,
        &format!(
            "UPDATE transfer_jobs SET kind='move', state='running', finished_at=NULL \
             WHERE id='{job}'; \
             UPDATE transfer_items SET status='running' WHERE job_id='{job}';"
        ),
    );
}

/// The hub died after node-a trashed the source but before the item was
/// saved. The replay finds the source gone, sees it in node-a's trash, and
/// ends the item as a move that worked, not as "changed after it was
/// copied".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_trashed_before_a_crash_counts_as_moved() {
    let p = Pair::start().await;
    put(&p.files_a, "f.bin", &pattern(40_000, 61));
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let created = p.copy(&["f.bin"], "inbox").await;
    p.wait_done(&created.id).await;
    let resp = p
        .hub
        .post_json(
            &routes::fill(routes::NODE_TRASH, &[("node", "node-a")]),
            Some(&p.cookie),
            serde_json::json!({ "paths": [p.pa("f.bin")] }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert!(!p.da("f.bin").exists());

    let id = created.id.clone();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| become_a_move_at_the_trash_step(data, &id),
            true,
        )
        .await;
    let job = p.wait_done(&id).await;
    let it = item(&job, 0);
    assert_eq!(it.status, TransferItemStatus::Done, "{it:?}");
    assert!(it.source_kept.is_none(), "{it:?}");
    let rows = p.audit("transfer.move").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].detail.contains("source moved to the trash"),
        "{rows:?}"
    );
    assert_eq!(p.trash_items("node-a").await.len(), 1, "trashed once");
    p.stop().await;
}

/// A source that is gone without a trace in the trash (deleted for good,
/// say) is reported as gone, not as changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_that_vanished_is_reported_as_gone() {
    let p = Pair::start().await;
    put(&p.files_a, "f.bin", &pattern(40_000, 62));
    std::fs::create_dir_all(p.db("inbox")).unwrap();
    let created = p.copy(&["f.bin"], "inbox").await;
    p.wait_done(&created.id).await;
    std::fs::remove_file(p.da("f.bin")).unwrap();

    let id = created.id.clone();
    let p = p
        .restart_hub_with(
            |_| {},
            |data| become_a_move_at_the_trash_step(data, &id),
            true,
        )
        .await;
    let job = p.wait_done(&id).await;
    let kept = item(&job, 0).source_kept.as_ref().expect("source_kept");
    assert_eq!(code_of(kept), "not_found", "{kept:?}");
    assert!(kept.message.contains("no longer on node-a"), "{kept:?}");
    assert!(!kept.message.contains("changed"), "{kept:?}");
    p.stop().await;
}
