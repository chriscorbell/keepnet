//! Helpers for the M5 transfer tests: a hub with two real in-process agents
//! (`node-a` and `node-b`, each with its own files folder in the test's temp
//! dir), a typed client for `/api/v1/transfers`, deterministic test data, tree
//! snapshots and a hub restart on the same address and data folder.

use super::agent::{AgentSetup, RealAgent};
use super::{Hub, PASSWORD, client, session_cookie, within};
use keepnet_hub::{Config, start};
use keepnet_proto::api::{
    AuditEntry, AuditList, NodeList, TransferJob, TransferState, TrashItem, TrashList,
};
use keepnet_proto::error::ErrorBody;
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// A loopback TCP forwarder the agents connect through. Its address is chosen
/// once and kept for the test's life, so a restarted hub (which binds a new
/// free port, never one it might lose to another test) is reached at the same
/// address the agents already have in their configs.
pub struct Proxy {
    pub addr: SocketAddr,
    target: Arc<Mutex<SocketAddr>>,
    /// Ends every connection through the proxy and the accept loop.
    connections: Arc<Mutex<CancellationToken>>,
    stop: CancellationToken,
}

impl Proxy {
    async fn start(target: SocketAddr) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let addr = listener.local_addr().unwrap();
        let proxy = Proxy {
            addr,
            target: Arc::new(Mutex::new(target)),
            connections: Arc::new(Mutex::new(CancellationToken::new())),
            stop: CancellationToken::new(),
        };
        tokio::spawn(accept_loop(
            listener,
            proxy.target.clone(),
            proxy.stop.clone(),
            proxy.connections.clone(),
        ));
        proxy
    }

    /// Cuts every open connection, as the death of the hub process would.
    fn cut(&self) {
        let mut guard = self.connections.lock().unwrap();
        guard.cancel();
        *guard = CancellationToken::new();
    }

    /// Points new connections at `target`.
    fn retarget(&self, target: SocketAddr) {
        *self.target.lock().unwrap() = target;
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.cancel();
        self.connections.lock().unwrap().cancel();
    }
}

async fn accept_loop(
    listener: TcpListener,
    target: Arc<Mutex<SocketAddr>>,
    stop: CancellationToken,
    connections: Arc<Mutex<CancellationToken>>,
) {
    loop {
        let (client, _) = tokio::select! {
            _ = stop.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(_) => continue,
            },
        };
        let to = *target.lock().unwrap();
        let ended = connections.lock().unwrap().clone();
        tokio::spawn(async move {
            let Ok(upstream) = TcpStream::connect(to).await else {
                return; // no hub there (yet): the client retries
            };
            let (mut client, mut upstream) = (client, upstream);
            tokio::select! {
                _ = ended.cancelled() => {}
                _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
            }
        });
    }
}

/// Two nodes behind one hub. `files_a` and `files_b` are the nodes' index
/// roots; each node's trash lives in its own `work_*` folder.
pub struct Pair {
    pub hub: Hub,
    /// The agents' address for the hub (see [`Proxy`]).
    pub proxy: Proxy,
    pub cookie: String,
    pub a: RealAgent,
    pub b: RealAgent,
    pub id_a: String,
    pub id_b: String,
    pub work_a: tempfile::TempDir,
    pub work_b: tempfile::TempDir,
    pub files_a: PathBuf,
    pub files_b: PathBuf,
}

/// A hub config closure that limits all transfers together to `bps` bytes per
/// second. The relay is throttled, which gives the tests a window in which a
/// copy of a few MiB is reliably "in the middle".
pub fn throttled(bps: u64) -> impl FnOnce(&mut Config) {
    move |c| c.transfers.max_bytes_per_sec = bps
}

impl Pair {
    pub async fn start() -> Pair {
        Pair::start_with("", "", |_| {}).await
    }

    /// `toml_a` and `toml_b` are extra top-level lines for the two agent
    /// configs; `{files}` in them is replaced by that agent's files folder.
    pub async fn start_with(toml_a: &str, toml_b: &str, config: impl FnOnce(&mut Config)) -> Pair {
        let hub = Hub::start_with(config).await;
        let proxy = Proxy::start(hub.hub.addr).await;
        let via = format!("http://{}", proxy.addr);
        let cookie = hub.setup_owner().await;
        let work_a = tempfile::tempdir().unwrap();
        let work_b = tempfile::tempdir().unwrap();
        let files_a = work_a.path().join("files");
        let files_b = work_b.path().join("files");
        std::fs::create_dir_all(&files_a).unwrap();
        std::fs::create_dir_all(&files_b).unwrap();
        let a = RealAgent::start_via(
            &hub,
            &via,
            &cookie,
            "node-a",
            &files_a,
            AgentSetup {
                extra_toml: toml_a.replace("{files}", files_a.to_str().unwrap()),
            },
        )
        .await;
        let b = RealAgent::start_via(
            &hub,
            &via,
            &cookie,
            "node-b",
            &files_b,
            AgentSetup {
                extra_toml: toml_b.replace("{files}", files_b.to_str().unwrap()),
            },
        )
        .await;
        let mut pair = Pair {
            hub,
            proxy,
            cookie,
            a,
            b,
            id_a: String::new(),
            id_b: String::new(),
            work_a,
            work_b,
            files_a,
            files_b,
        };
        pair.id_a = pair.node_id("node-a").await;
        pair.id_b = pair.node_id("node-b").await;
        pair
    }

    pub async fn stop(self) {
        self.a.stop().await;
        self.b.stop().await;
        self.hub.shutdown().await;
    }

    // --- Paths and files ------------------------------------------------------

    /// The wire path of `rel` inside node-a's files folder.
    pub fn pa(&self, rel: &str) -> String {
        wire(&self.files_a, rel)
    }

    pub fn pb(&self, rel: &str) -> String {
        wire(&self.files_b, rel)
    }

    /// The path of `rel` on node-a's disk.
    pub fn da(&self, rel: &str) -> PathBuf {
        self.files_a.join(rel)
    }

    pub fn db(&self, rel: &str) -> PathBuf {
        self.files_b.join(rel)
    }

    // --- Nodes ----------------------------------------------------------------

    pub async fn node_id(&self, name: &str) -> String {
        let list: NodeList = self
            .hub
            .get(routes::NODES, &self.cookie)
            .await
            .json()
            .await
            .unwrap();
        list.nodes
            .into_iter()
            .find(|n| n.name == name)
            .unwrap_or_else(|| panic!("no node {name}"))
            .id
    }

    /// Waits until both nodes are online (up to `secs`).
    pub async fn wait_nodes_online(&self, secs: u64) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Ok(resp) = self
                .hub
                .req(Method::GET, routes::NODES, Some(&self.cookie))
                .send()
                .await
                && let Ok(list) = resp.json::<NodeList>().await
                && list.nodes.iter().filter(|n| n.online).count() >= 2
            {
                return;
            }
            assert!(Instant::now() < deadline, "the nodes never came online");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until the hub shows `name` as offline (up to 15 s).
    pub async fn wait_offline(&self, name: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let list: NodeList = self
                .hub
                .get(routes::NODES, &self.cookie)
                .await
                .json()
                .await
                .unwrap();
            if list.nodes.iter().any(|n| n.name == name && !n.online) {
                return;
            }
            assert!(Instant::now() < deadline, "{name} stayed online");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // --- The transfers API ----------------------------------------------------

    /// The create body for a job from node-a to node-b.
    pub fn body(
        &self,
        kind: &str,
        sources: &[&str],
        dest_rel: &str,
        conflict: Option<&str>,
    ) -> Value {
        let mut v = json!({
            "kind": kind,
            "source_node": "node-a",
            "sources": sources.iter().map(|s| self.pa(s)).collect::<Vec<_>>(),
            "dest_node": "node-b",
            "dest_dir": self.pb(dest_rel),
        });
        if let Some(c) = conflict {
            v["conflict"] = json!(c);
        }
        v
    }

    /// Raw `POST /api/v1/transfers`: (status, body).
    pub async fn create_raw(&self, body: Value) -> (u16, Value) {
        let resp = self
            .hub
            .post_json(routes::TRANSFERS, Some(&self.cookie), body)
            .await;
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    /// Creates a job from node-a to node-b and checks for 201.
    pub async fn start_job(
        &self,
        kind: &str,
        sources: &[&str],
        dest_rel: &str,
        conflict: Option<&str>,
    ) -> TransferJob {
        let (status, v) = self
            .create_raw(self.body(kind, sources, dest_rel, conflict))
            .await;
        assert_eq!(status, 201, "creating the transfer: {v}");
        serde_json::from_value(v).expect("a TransferJob")
    }

    pub async fn copy(&self, sources: &[&str], dest_rel: &str) -> TransferJob {
        self.start_job("copy", sources, dest_rel, None).await
    }

    pub async fn job(&self, id: &str) -> TransferJob {
        let (status, v) = self.act(Method::GET, routes::TRANSFER, id, None).await;
        assert_eq!(status, 200, "GET the transfer: {v}");
        serde_json::from_value(v).expect("a TransferJob")
    }

    /// Calls a `{id}` route: (status, body).
    pub async fn act(
        &self,
        method: Method,
        template: &str,
        id: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let url = routes::fill(template, &[("id", id)]);
        let mut req = self.hub.req(method, &url, Some(&self.cookie));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn control(&self, template: &str, id: &str, body: Option<Value>) -> TransferJob {
        let (status, v) = self.act(Method::POST, template, id, body).await;
        assert_eq!(status, 200, "{template}: {v}");
        serde_json::from_value(v).expect("a TransferJob")
    }

    pub async fn pause(&self, id: &str) -> TransferJob {
        self.control(routes::TRANSFER_PAUSE, id, None).await
    }

    pub async fn resume(&self, id: &str) -> TransferJob {
        self.control(routes::TRANSFER_RESUME, id, None).await
    }

    pub async fn cancel(&self, id: &str) -> TransferJob {
        self.control(routes::TRANSFER_CANCEL, id, None).await
    }

    pub async fn retry(&self, id: &str) -> TransferJob {
        self.control(routes::TRANSFER_RETRY, id, None).await
    }

    /// Answers conflicts: `(source rel in node-a's files, mode)` pairs.
    pub async fn resolve(&self, id: &str, answers: &[(&str, &str)]) -> TransferJob {
        let answers: Vec<Value> = answers
            .iter()
            .map(|(rel, mode)| json!({"source": self.pa(rel), "conflict": mode}))
            .collect();
        self.control(
            routes::TRANSFER_RESOLVE,
            id,
            Some(json!({"answers": answers})),
        )
        .await
    }

    /// Polls the job until `pred` holds (up to `secs`), then returns it. A job
    /// that reaches `done`, `failed` or `cancelled` while `pred` can't hold
    /// any more fails the test at once with the job as it is.
    pub async fn wait_job(
        &self,
        id: &str,
        secs: u64,
        what: &str,
        pred: impl Fn(&TransferJob) -> bool,
    ) -> TransferJob {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let job = self.job(id).await;
            if pred(&job) {
                return job;
            }
            assert!(
                Instant::now() < deadline,
                "timed out after {secs}s waiting for {what}; the job is {job:#?}"
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    /// Waits for `state`. Another finished state fails the test immediately.
    pub async fn wait_state(&self, id: &str, state: TransferState, secs: u64) -> TransferJob {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let job = self.job(id).await;
            if job.state == state {
                return job;
            }
            let finished = matches!(
                job.state,
                TransferState::Done | TransferState::Failed | TransferState::Cancelled
            );
            assert!(
                !finished,
                "waiting for {state:?}, but the job finished as {:?}: {job:#?}",
                job.state
            );
            assert!(
                Instant::now() < deadline,
                "timed out after {secs}s waiting for {state:?}; the job is {job:#?}"
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    pub async fn wait_done(&self, id: &str) -> TransferJob {
        self.wait_state(id, TransferState::Done, 60).await
    }

    /// Waits for any finished state.
    pub async fn wait_finished(&self, id: &str, secs: u64) -> TransferJob {
        self.wait_job(id, secs, "the job to finish", |j| {
            matches!(
                j.state,
                TransferState::Done | TransferState::Failed | TransferState::Cancelled
            )
        })
        .await
    }

    /// Like [`Pair::wait_done`], and records the length of the (first) stage
    /// file in `dir` at every poll, so a test can prove the copy continued
    /// from what the destination had and never started over.
    pub async fn wait_done_watching_stage(&self, id: &str, dir: &Path) -> Vec<u64> {
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut seen = Vec::new();
        loop {
            if let Some(len) = stage_len(dir) {
                seen.push(len);
            }
            let job = self.job(id).await;
            match job.state {
                TransferState::Done => return seen,
                TransferState::Failed | TransferState::Cancelled => {
                    panic!("the job finished as {:?}: {job:#?}", job.state)
                }
                _ => {}
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the job; it is {job:#?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    // --- Stage files ----------------------------------------------------------

    /// Waits until the stage file of a file item in `dir` is at least `min`
    /// bytes long, and returns its length.
    pub async fn wait_stage_len(&self, dir: &Path, min: u64) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            if let Some(len) = stage_len(dir)
                && len >= min
            {
                return len;
            }
            assert!(
                Instant::now() < deadline,
                "no stage file of at least {min} bytes appeared in {} (found {:?})",
                dir.display(),
                stages(dir)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the stage file stops growing (a paused or killed attempt
    /// has fully stopped) and returns its length.
    pub async fn settle_stage_len(&self, dir: &Path) -> u64 {
        let mut last = stage_len(dir).unwrap_or(0);
        let mut quiet = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        while quiet < 5 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = stage_len(dir).unwrap_or(0);
            if now == last {
                quiet += 1;
            } else {
                quiet = 0;
                last = now;
            }
            assert!(Instant::now() < deadline, "the stage file kept growing");
        }
        last
    }

    // --- Audit and trash ------------------------------------------------------

    /// Audit rows whose action starts with `prefix` (use `transfer.` for all),
    /// oldest first.
    pub async fn audit(&self, prefix: &str) -> Vec<AuditEntry> {
        let resp = self
            .hub
            .req(Method::GET, routes::AUDIT, Some(&self.cookie))
            .query(&[("action", prefix), ("limit", "200")])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let list: AuditList = resp.json().await.unwrap();
        let mut rows = list.entries;
        rows.sort_by_key(|e| e.id);
        rows
    }

    /// The trash items of one node (`node-a` or `node-b`).
    pub async fn trash_items(&self, node: &str) -> Vec<TrashItem> {
        let resp = self.hub.get(routes::TRASH, &self.cookie).await;
        assert_eq!(resp.status(), 200);
        let list: TrashList = resp.json().await.unwrap();
        list.nodes
            .into_iter()
            .find(|n| n.node == node)
            .unwrap_or_else(|| panic!("{node} in the trash list"))
            .items
    }

    // --- Restarting the hub ---------------------------------------------------

    /// Shuts the hub down and starts a new one on the same data folder. The
    /// agents keep their configured address (the [`Proxy`]'s), which now
    /// leads to the new hub, so they reconnect by themselves. Logs in again
    /// for a new cookie and waits until both nodes are back.
    pub async fn restart_hub(self, config: impl FnOnce(&mut Config)) -> Pair {
        self.restart_hub_with(config, |_| {}, true).await
    }

    /// Like [`Pair::restart_hub`]. `between` runs while no hub is running,
    /// with the data folder (the hub's database is `keepnet.db` in it): a
    /// test can make the database look the way a crash at a precise moment
    /// would have left it. With `wait_nodes` false the call returns without
    /// waiting for the agents to reconnect (a test that keeps one offline).
    pub async fn restart_hub_with(
        self,
        config: impl FnOnce(&mut Config),
        between: impl FnOnce(&Path),
        wait_nodes: bool,
    ) -> Pair {
        let Pair {
            hub,
            proxy,
            a,
            b,
            id_a,
            id_b,
            work_a,
            work_b,
            files_a,
            files_b,
            cookie: _,
        } = self;
        let Hub {
            hub: running, data, ..
        } = hub;
        within(30, "the old hub to shut down", running.shutdown()).await;
        // The old process is gone: whatever still runs through the proxy
        // belongs to it.
        proxy.cut();
        between(data.path());

        let mut cfg = Config::for_tests(data.path());
        config(&mut cfg);
        let running = within(30, "the new hub to start", start(cfg))
            .await
            .expect("the hub restarts");
        proxy.retarget(running.addr);
        let hub = Hub {
            base: format!("http://{}", running.addr),
            hub: running,
            http: client(),
            data,
        };
        let resp = hub.login("owner", PASSWORD).await;
        assert_eq!(resp.status(), 200, "logging in again");
        let cookie = session_cookie(&resp).expect("login sets a cookie");
        let pair = Pair {
            hub,
            proxy,
            cookie,
            a,
            b,
            id_a,
            id_b,
            work_a,
            work_b,
            files_a,
            files_b,
        };
        if wait_nodes {
            pair.wait_nodes_online(60).await;
        }
        pair
    }

    // --- Waiting for nothing to happen ----------------------------------------

    /// Checks every 100 ms for `dur` that the job is still in `state`. The
    /// runner looks at its jobs about once a second, so a wrong change of
    /// state (a node coming back overriding a pause) needs a few seconds to
    /// show; pass at least 4.
    pub async fn assert_stays(&self, id: &str, state: TransferState, dur: Duration) {
        let end = Instant::now() + dur;
        while Instant::now() < end {
            let job = self.job(id).await;
            assert_eq!(
                job.state, state,
                "the job changed state by itself: {job:#?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Runs SQL on the hub's database (`keepnet.db` in `data`). Only while no hub
/// is running on it.
pub fn edit_db(data: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(data.join("keepnet.db")).expect("open the hub database");
    conn.execute_batch(sql).expect("edit the hub database");
}

/// One number from the hub's database (`SELECT COUNT(*) ...`). Only while no
/// hub is running on it.
pub fn query_count(data: &Path, sql: &str) -> i64 {
    let conn = rusqlite::Connection::open(data.join("keepnet.db")).expect("open the hub database");
    conn.query_row(sql, [], |r| r.get(0))
        .expect("query the hub database")
}

fn wire(root: &Path, rel: &str) -> String {
    let base = root.to_str().unwrap();
    if rel.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rel}")
    }
}

/// The error code of an [`ErrorBody`] as its wire string (`read_only_path`).
pub fn code_of(e: &ErrorBody) -> String {
    serde_json::to_value(e.code)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

// --- Stage files ---------------------------------------------------------------

/// Hidden stage entries (`.keepnet-partial-*`) directly inside `dir`.
pub fn stages(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".keepnet-partial-")
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The length of the first stage entry in `dir`, if there is one.
pub fn stage_len(dir: &Path) -> Option<u64> {
    let first = stages(dir).into_iter().next()?;
    std::fs::metadata(first).ok().map(|m| m.len())
}

/// Entry names directly inside `dir`, sorted (empty when it doesn't exist).
pub fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

// --- Test data -------------------------------------------------------------------

/// `len` deterministic, hard-to-compress bytes (xorshift), different per `seed`.
pub fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Writes `bytes` to `root/rel`, creating the parent folders.
pub fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A fixed point in time `secs` seconds after a distant, round start (whole
/// seconds, so every filesystem keeps it exactly).
pub fn stamp(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000 + secs)
}

/// Sets the modification time of a file or folder.
pub fn set_mtime(path: &Path, when: SystemTime) {
    let f = std::fs::File::open(path).unwrap();
    f.set_modified(when).unwrap();
}

/// What [`build_tree`] made.
#[derive(Debug, Clone, Copy)]
pub struct TreeInfo {
    pub files: u64,
    pub bytes: u64,
}

/// Size of the big file in [`build_tree`].
pub const BIG: usize = 5 * 1024 * 1024 + 123;

/// A folder tree at `root/name`: nested folders, an empty folder, many small
/// files, a zero-byte file and a multi-MiB file. File and folder times are
/// set to distinct whole-second stamps.
pub fn build_tree(root: &Path, name: &str) -> TreeInfo {
    let base = root.join(name);
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut add = |rel: &str, data: Vec<u8>| {
        put(&base, rel, &data);
        files += 1;
        bytes += data.len() as u64;
    };
    add("top.txt", b"top level\n".to_vec());
    add("zero.bin", Vec::new());
    add("nested/deeper/deepest/leaf.txt", pattern(1500, 7));
    add("nested/mid.bin", pattern(70_000, 8));
    add("big.bin", pattern(BIG, 9));
    for i in 0..60 {
        add(
            &format!("many/f{i:03}.txt"),
            pattern(10 + i * 37, 100 + i as u64),
        );
    }
    std::fs::create_dir_all(base.join("empty")).unwrap();
    std::fs::create_dir_all(base.join("nested/also-empty")).unwrap();

    // Files first, then folders deepest first (writing into a folder changes
    // its time).
    let snap = snapshot(&base);
    let mut n = 0u64;
    for (rel, node) in &snap {
        if node.kind == Kind::File {
            n += 1;
            set_mtime(&base.join(rel), stamp(n * 61));
        }
    }
    let mut dirs: Vec<&String> = snap
        .iter()
        .filter(|(_, n)| n.kind == Kind::Dir)
        .map(|(r, _)| r)
        .collect();
    dirs.sort_by_key(|r| std::cmp::Reverse(r.matches('/').count()));
    for rel in dirs {
        n += 1;
        set_mtime(&base.join(rel), stamp(n * 61));
    }
    n += 1;
    set_mtime(&base, stamp(n * 61));
    TreeInfo { files, bytes }
}

// --- Snapshots -------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapNode {
    pub kind: Kind,
    pub len: u64,
    /// BLAKE3 of a file's bytes (empty for folders).
    pub digest: String,
    /// Modification time in whole seconds.
    pub mtime: i64,
    /// Unix permission bits (0 elsewhere).
    pub mode: u32,
}

/// Every entry below `root` (and `""` for `root` itself), keyed by its
/// `/`-separated path relative to `root`. Links are not followed.
pub fn snapshot(root: &Path) -> BTreeMap<String, SnapNode> {
    let mut out = BTreeMap::new();
    out.insert(String::new(), node_of(root));
    if root.is_dir() {
        walk(root, "", &mut out);
    }
    out
}

fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, SnapNode>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().into_owned();
        let child = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        out.insert(child.clone(), node_of(&e.path()));
        if e.file_type().unwrap().is_dir() {
            walk(&e.path(), &child, out);
        }
    }
}

fn node_of(path: &Path) -> SnapNode {
    let meta = std::fs::symlink_metadata(path).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o7777;
    #[cfg(not(unix))]
    let mode = 0;
    if meta.is_dir() {
        SnapNode {
            kind: Kind::Dir,
            len: 0,
            digest: String::new(),
            mtime,
            mode,
        }
    } else {
        let bytes = std::fs::read(path).unwrap();
        SnapNode {
            kind: Kind::File,
            len: meta.len(),
            digest: blake3::hash(&bytes).to_hex().to_string(),
            mtime,
            mode,
        }
    }
}

/// Same entries, kinds, sizes and bytes (not times or modes).
pub fn assert_same_content(
    want: &BTreeMap<String, SnapNode>,
    got: &BTreeMap<String, SnapNode>,
    what: &str,
) {
    let w: Vec<_> = want.keys().collect();
    let g: Vec<_> = got.keys().collect();
    assert_eq!(w, g, "{what}: the two trees hold different entries");
    for (rel, a) in want {
        let b = &got[rel];
        assert_eq!(a.kind, b.kind, "{what}: kind of {rel:?}");
        assert_eq!(a.len, b.len, "{what}: size of {rel:?}");
        assert_eq!(a.digest, b.digest, "{what}: bytes of {rel:?}");
    }
}

/// Same modification times for every entry (the roots included).
pub fn assert_same_mtimes(
    want: &BTreeMap<String, SnapNode>,
    got: &BTreeMap<String, SnapNode>,
    what: &str,
) {
    for (rel, a) in want {
        assert_eq!(a.mtime, got[rel].mtime, "{what}: mtime of {rel:?}");
    }
}

/// Same permission bits for every entry (the roots included).
pub fn assert_same_modes(
    want: &BTreeMap<String, SnapNode>,
    got: &BTreeMap<String, SnapNode>,
    what: &str,
) {
    for (rel, a) in want {
        assert_eq!(a.mode, got[rel].mode, "{what}: permission bits of {rel:?}");
    }
}
