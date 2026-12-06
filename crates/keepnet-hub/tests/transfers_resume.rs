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
use keepnet_proto::api::{TransferItemStatus, TransferState};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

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
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        big.p.job(&id).await.state,
        TransferState::Paused,
        "a node coming back doesn't override the user's pause"
    );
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
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(p.job(&id).await.state, TransferState::Paused);
    p.resume(&id).await;
    let seen = p.wait_done_watching_stage(&id, &inbox).await;
    Big::assert_continued(&seen);
    let big = Big { p, data, inbox };
    big.assert_identical();
    big.p.stop().await;
}

/// The test harness itself: a hub restarted on the same address and data
/// folder gets both agents back, with their node ids unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hub_restart_helper_brings_both_agents_back() {
    let p = Pair::start().await;
    let (a, b) = (p.id_a.clone(), p.id_b.clone());
    let addr = p.hub.hub.addr;
    let p = p.restart_hub(|_| {}).await;
    assert_eq!(p.hub.hub.addr, addr, "same address");
    assert_eq!(p.node_id("node-a").await, a);
    assert_eq!(p.node_id("node-b").await, b);
    assert!(p.hub.hub.state().agents.is_online(&a));
    assert!(p.hub.hub.state().agents.is_online(&b));
    p.stop().await;
}
