//! Sweeping stale `.keepnet-partial-*` files: what the hub tells an agent is
//! still live when it connects (the fake agent records the lists), and what a
//! real in-process agent then does with partials whose job is gone for good.

mod common;

use common::agent::{AgentSetup, RealAgent};
use common::fake_agent::{FakeAgent, FakeOpts};
use common::{Hub, eventually};
use keepnet_proto::agent::AgentRequest;
use keepnet_proto::agent::AgentResponse;
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::api::{ConflictMode, CreateUploadResponse, UploadOpenStatus, UploadSession};
use keepnet_proto::{EntryKind, routes};
use reqwest::Method;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

const NODE: &str = "node-a";

fn wire(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

fn partials_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(".keepnet-partial"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

async fn exec(hub: &Hub, sql: &'static str, args: Vec<String>) {
    hub.hub
        .state()
        .db
        .call(move |c| c.execute(sql, rusqlite::params_from_iter(args)))
        .await
        .unwrap();
}

async fn add_upload(hub: &Hub, id: &str, node_id: &str) {
    exec(
        hub,
        "INSERT INTO uploads(id, node_id, path, size, conflict, created_at, updated_at) \
         VALUES (?1, ?2, '/srv/data/x', 10, 'ask', 1, 1)",
        vec![id.into(), node_id.into()],
    )
    .await;
}

/// A transfer job copying to `dest`, in `state`, with one item staged under
/// `receive_id`.
async fn add_job(hub: &Hub, job: &str, source: &str, dest: &str, state: &str, receive_id: &str) {
    exec(
        hub,
        "INSERT INTO transfer_jobs(id, kind, source_node_id, dest_node_id, dest_dir, state, created_at, updated_at) \
         VALUES (?1, 'copy', ?2, ?3, '/srv/data', ?4, 1, 1)",
        vec![job.into(), source.into(), dest.into(), state.into()],
    )
    .await;
    exec(
        hub,
        "INSERT INTO transfer_items(job_id, idx, source, name, kind, status, conflict, receive_id) \
         VALUES (?1, 0, '/srv/data/a', 'a', 'file', 'pending', 'ask', ?2)",
        vec![job.into(), receive_id.into()],
    )
    .await;
}

async fn add_cleanup(hub: &Hub, receive_id: &str, node_id: &str) {
    exec(
        hub,
        "INSERT INTO transfer_cleanup(receive_id, node_id, path, created_at) VALUES (?1, ?2, '/srv/data/a', 1)",
        vec![receive_id.into(), node_id.into()],
    )
    .await;
}

// --- What the hub sends ---------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hub_lists_every_live_id_of_the_node_when_it_connects() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    let b = hub.enroll(&cookie, Some("node-b")).await;

    add_upload(&hub, "upload-a-1", &a.node_id).await;
    add_upload(&hub, "upload-a-2", &a.node_id).await;
    add_upload(&hub, "upload-b-1", &b.node_id).await;
    // Every state that still owns its stage on node-a...
    for (i, state) in [
        "queued",
        "running",
        "paused",
        "waiting_node",
        "needs_answer",
        "failed",
    ]
    .iter()
    .enumerate()
    {
        add_job(
            &hub,
            &format!("job-{i}"),
            &b.node_id,
            &a.node_id,
            state,
            &format!("receive-{state}"),
        )
        .await;
    }
    // ...and the ones that don't.
    add_job(
        &hub,
        "job-done",
        &b.node_id,
        &a.node_id,
        "done",
        "receive-done",
    )
    .await;
    add_job(
        &hub,
        "job-cancelled",
        &b.node_id,
        &a.node_id,
        "cancelled",
        "receive-cancelled",
    )
    .await;
    // A copy *from* node-a is staged on node-b, not on node-a.
    add_job(
        &hub,
        "job-out",
        &a.node_id,
        &b.node_id,
        "running",
        "receive-elsewhere",
    )
    .await;
    // Stages the hub is going to remove itself.
    add_cleanup(&hub, "receive-cleanup", &a.node_id).await;
    add_cleanup(&hub, "receive-cleanup-b", &b.node_id).await;

    let root = tempfile::tempdir().unwrap();
    let agent = FakeAgent::connect(
        &hub,
        &a.credential,
        root.path(),
        FakeOpts::default().with_writes(0).with_partials(),
    )
    .await;
    eventually(10, "the sweep request", || !agent.sweeps().is_empty()).await;
    let sweeps = agent.sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    let (uploads, receives) = &sweeps[0];
    assert_eq!(uploads, &["upload-a-1", "upload-a-2"]);
    assert_eq!(
        receives,
        &[
            "receive-cleanup",
            "receive-failed",
            "receive-needs_answer",
            "receive-paused",
            "receive-queued",
            "receive-running",
            "receive-waiting_node",
        ]
    );
    // It is asked again after a reconnect, with whatever is live by then.
    exec(&hub, "DELETE FROM uploads WHERE id = 'upload-a-1'", vec![]).await;
    agent.kill();
    eventually(10, "the node to drop", || {
        !hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    let agent = FakeAgent::connect(
        &hub,
        &a.credential,
        root.path(),
        FakeOpts::default().with_writes(0).with_partials(),
    )
    .await;
    eventually(10, "the second sweep", || !agent.sweeps().is_empty()).await;
    assert_eq!(agent.sweeps()[0].0, ["upload-a-2"]);
    drop(agent);
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_without_the_capability_is_never_asked() {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let a = hub.enroll(&cookie, Some("node-a")).await;
    add_upload(&hub, "upload-a-1", &a.node_id).await;
    let root = tempfile::tempdir().unwrap();
    // An agent from before the sweep: `fs.write`, no `partials`.
    let agent = FakeAgent::connect(
        &hub,
        &a.credential,
        root.path(),
        FakeOpts::default().with_writes(0),
    )
    .await;
    eventually(10, "the node to come online", || {
        hub.hub.state().agents.is_online(&a.node_id)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !agent
            .requests()
            .iter()
            .any(|r| matches!(r, AgentRequest::Partials(_))),
        "{:?}",
        agent.requests()
    );
    drop(agent);
    hub.shutdown().await;
}

// --- A real agent ---------------------------------------------------------

struct Env {
    hub: Hub,
    cookie: String,
    work: tempfile::TempDir,
    files: PathBuf,
    agent: RealAgent,
    node_id: String,
}

async fn env() -> Env {
    let hub = Hub::start().await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();
    let files = work.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    let agent = RealAgent::start(&hub, &cookie, NODE, &files, AgentSetup::default()).await;
    let nodes: keepnet_proto::api::NodeList =
        hub.get(routes::NODES, &cookie).await.json().await.unwrap();
    let node_id = nodes
        .nodes
        .iter()
        .find(|n| n.name == NODE)
        .unwrap()
        .id
        .clone();
    Env {
        hub,
        cookie,
        work,
        files,
        agent,
        node_id,
    }
}

impl Env {
    async fn open_upload(&self, rel: &str, size: u64, first_bytes: &[u8]) -> UploadSession {
        let resp = self
            .hub
            .post_json(
                &routes::fill(routes::NODE_UPLOADS, &[("node", NODE)]),
                Some(&self.cookie),
                json!({"dir": wire(&self.files), "relative_path": rel, "size": size}),
            )
            .await;
        assert_eq!(resp.status(), 200);
        let r: CreateUploadResponse = resp.json().await.unwrap();
        assert_eq!(r.status, UploadOpenStatus::Ready);
        let session = r.session.unwrap();
        let resp = self
            .hub
            .req(
                Method::PUT,
                &format!(
                    "{}?offset=0",
                    routes::fill(routes::UPLOAD, &[("id", &session.id)])
                ),
                Some(&self.cookie),
            )
            .body(first_bytes.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        session
    }

    /// Opens a stage on the node directly, as a copy to this node would.
    async fn open_stage(&self, receive_id: &str, name: &str, kind: EntryKind) {
        let answer = self
            .hub
            .hub
            .state()
            .agents
            .request(
                &self.node_id,
                AgentRequest::Write(WriteRequest::ReceiveOpen {
                    receive_id: receive_id.into(),
                    path: wire(&self.files.join(name)),
                    kind,
                    size: 4,
                    conflict: ConflictMode::Ask,
                }),
            )
            .await
            .unwrap();
        assert!(matches!(
            answer,
            AgentResponse::Write(WriteResponse::ReceiveState { .. })
        ));
    }

    /// Restarts the agent (the hub sweeps when it connects) with no grace
    /// period.
    async fn restart(&mut self) {
        self.agent
            .restart_with_grace(&self.hub, &self.cookie, Some(Duration::ZERO))
            .await;
    }

    /// The hub's sweep of a connected agent, on demand.
    async fn sweep_now(&self) {
        keepnet_hub::agents::partials::sweep_node(self.hub.hub.state(), &self.node_id)
            .await
            .unwrap()
            .expect("the agent can sweep");
    }

    fn partials(&self) -> Vec<String> {
        partials_in(&self.files)
    }

    async fn stop(self) {
        self.agent.stop().await;
        self.hub.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_whose_row_was_lost_is_swept_on_the_next_connect() {
    let mut env = env().await;
    let lost = env.open_upload("lost.bin", 10, b"12345").await;
    let kept = env.open_upload("kept.bin", 10, b"12345").await;
    assert_eq!(env.partials().len(), 2);
    // The hub's database loses one session (a restore from an older backup,
    // the node enrolled again under a new id).
    exec(
        &env.hub,
        "DELETE FROM uploads WHERE id = ?1",
        vec![lost.id.clone()],
    )
    .await;
    // The agent restarts and reconnects; the hub tells it what is live.
    env.restart().await;
    let (lost_name, kept_name) = (
        format!(".keepnet-partial-{}", lost.id),
        format!(".keepnet-partial-{}", kept.id),
    );
    eventually(15, "the lost partial to be swept", || {
        !env.partials().contains(&lost_name)
    })
    .await;
    // The session that still has a row keeps its bytes, and still resumes.
    assert_eq!(env.partials(), vec![kept_name]);
    assert_eq!(
        std::fs::read(env.files.join(format!(".keepnet-partial-{}", kept.id))).unwrap(),
        b"12345"
    );
    let resp = env
        .hub
        .req(
            Method::PUT,
            &format!(
                "{}?offset=5",
                routes::fill(routes::UPLOAD, &[("id", &kept.id)])
            ),
            Some(&env.cookie),
        )
        .body(b"67890".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let resp = env
        .hub
        .req(
            Method::POST,
            &routes::fill(routes::UPLOAD_FINISH, &[("id", &kept.id)]),
            Some(&env.cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        std::fs::read(env.files.join("kept.bin")).unwrap(),
        b"1234567890"
    );
    assert!(env.partials().is_empty());
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_young_partial_survives_even_without_a_row() {
    // The agent's real grace period (hours): a session the hub hasn't
    // recorded yet must keep its partial.
    let env = env().await;
    let session = env.open_upload("young.bin", 10, b"12345").await;
    exec(
        &env.hub,
        "DELETE FROM uploads WHERE id = ?1",
        vec![session.id.clone()],
    )
    .await;
    env.sweep_now().await;
    assert_eq!(
        env.partials(),
        vec![format!(".keepnet-partial-{}", session.id)]
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stages_of_live_jobs_survive_and_orphans_are_swept() {
    let mut env = env().await;
    let b = env.hub.enroll(&env.cookie, Some("node-b")).await;
    let ids = [
        ("receive-paused-0123456789", "paused.bin", EntryKind::File),
        ("receive-failed-0123456789", "failed-tree", EntryKind::Dir),
        ("receive-cleanup-012345678", "cleanup.bin", EntryKind::File),
        ("receive-orphan-0123456789", "orphan.bin", EntryKind::File),
        ("receive-orphan-tree-01234", "orphan-tree", EntryKind::Dir),
        (
            "receive-cancelled-0123456",
            "cancelled.bin",
            EntryKind::File,
        ),
    ];
    for (id, name, kind) in ids {
        env.open_stage(id, name, kind).await;
    }
    assert_eq!(env.partials().len(), 6);
    add_job(
        &env.hub,
        "job-paused",
        &b.node_id,
        &env.node_id,
        "paused",
        ids[0].0,
    )
    .await;
    add_job(
        &env.hub,
        "job-failed",
        &b.node_id,
        &env.node_id,
        "failed",
        ids[1].0,
    )
    .await;
    add_cleanup(&env.hub, ids[2].0, &env.node_id).await;
    add_job(
        &env.hub,
        "job-cancelled",
        &b.node_id,
        &env.node_id,
        "cancelled",
        ids[5].0,
    )
    .await;
    env.restart().await;
    let swept = |name: &str| !env.partials().contains(&format!(".keepnet-partial-{name}"));
    eventually(15, "the orphans to be swept", || {
        swept(ids[3].0) && swept(ids[4].0) && swept(ids[5].0)
    })
    .await;
    let mut left = env.partials();
    left.sort();
    let mut expected: Vec<String> = ids[..3]
        .iter()
        .map(|(id, _, _)| format!(".keepnet-partial-{id}"))
        .collect();
    expected.sort();
    assert_eq!(left, expected);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partials_nobody_journaled_are_never_touched() {
    let mut env = env().await;
    // Left by an older agent, or by the user: not in any journal.
    std::fs::write(
        env.files.join(".keepnet-partial-from-an-older-agent"),
        b"old",
    )
    .unwrap();
    std::fs::create_dir(env.files.join(".keepnet-partial-an-old-stage-dir")).unwrap();
    let session = env.open_upload("a.bin", 10, b"123").await;
    exec(
        &env.hub,
        "DELETE FROM uploads WHERE id = ?1",
        vec![session.id.clone()],
    )
    .await;
    env.restart().await;
    eventually(15, "the journaled partial to be swept", || {
        !env.partials()
            .contains(&format!(".keepnet-partial-{}", session.id))
    })
    .await;
    assert_eq!(
        env.partials(),
        vec![
            ".keepnet-partial-an-old-stage-dir",
            ".keepnet-partial-from-an-older-agent"
        ]
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scratch_partial_a_crash_left_is_removed_when_the_agent_starts() {
    let mut env = env().await;
    env.agent.stop_keeping_config().await;
    // What an agent that died in the middle of a copy or a quick edit leaves:
    // the partial, and its line in the journal (next to the config file).
    let scratch = env.files.join(".keepnet-partial-00000000deadbeef");
    std::fs::create_dir(&scratch).unwrap();
    std::fs::write(scratch.join("half"), b"half a copy").unwrap();
    let file_scratch = env.files.join(".keepnet-partial-00000000feedface");
    std::fs::write(&file_scratch, b"half an edit").unwrap();
    let user_file = env.files.join("keep-me.txt");
    std::fs::write(&user_file, b"mine").unwrap();
    let journal = env.work.path().join("partials.journal");
    let mut text = std::fs::read_to_string(&journal).unwrap_or_default();
    for (p, shape) in [(&scratch, "dir"), (&file_scratch, "file")] {
        text.push_str(
            &json!({"op": "add", "path": p, "kind": "local", "shape": shape, "at": 1}).to_string(),
        );
        text.push('\n');
    }
    std::fs::write(&journal, text).unwrap();
    env.agent
        .restart_with_grace(&env.hub, &env.cookie, None)
        .await;
    eventually(15, "the scratch partials to go", || {
        !scratch.exists() && !file_scratch.exists()
    })
    .await;
    assert!(user_file.exists());
    // Forgotten for good: the next start compacts the journal down to nothing.
    env.agent
        .restart_with_grace(&env.hub, &env.cookie, None)
        .await;
    let after = std::fs::read_to_string(&journal).unwrap_or_default();
    assert_eq!(after.trim(), "", "{after}");
    env.stop().await;
}

#[test]
fn the_sql_sees_the_state_names_the_hub_writes() {
    // The sweep reads `transfer_jobs.state` directly; if the names of the
    // finished states ever change, this must change with them.
    for s in [
        keepnet_proto::api::TransferState::Done,
        keepnet_proto::api::TransferState::Cancelled,
    ] {
        let name = serde_json::to_value(s).unwrap();
        assert!(
            matches!(name.as_str(), Some("done" | "cancelled")),
            "{name}"
        );
    }
}
