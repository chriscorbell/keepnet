//! A real, in-process agent for write tests (M4): enrolled through the admin
//! API, indexing and trashing only inside the test's own temp folder.

use super::{Hub, within};
use keepnet_agent::JoinOptions;
use keepnet_proto::api::{CreateJoinTokenRequest, JoinTokenResponse, NodeList};
use keepnet_proto::routes;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub struct RealAgent {
    pub name: String,
    pub config: PathBuf,
    shutdown: CancellationToken,
    task: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
}

/// Extra lines for the agent config, e.g. `read_only_paths = ["/x"]`.
#[derive(Default)]
pub struct AgentSetup {
    /// Top-level TOML lines added before the tables, e.g.
    /// `read_only_paths = ["/tmp/x/files/keep"]`.
    pub extra_toml: String,
}

impl RealAgent {
    /// Enrolls `name`, then runs an agent whose index root is `files` and
    /// whose trash lives in `<files>/..` (its own temp folder, never the
    /// volume root or the home folder). Waits until the node is online.
    pub async fn start(
        hub: &Hub,
        cookie: &str,
        name: &str,
        files: &Path,
        setup: AgentSetup,
    ) -> RealAgent {
        RealAgent::start_via(hub, &hub.base, cookie, name, files, setup).await
    }

    /// Like [`RealAgent::start`], with the agent joining (and reconnecting
    /// forever after) at `base` instead of the hub's own address: a test can
    /// put a forwarder in between whose address outlives a hub restart.
    pub async fn start_via(
        hub: &Hub,
        base: &str,
        cookie: &str,
        name: &str,
        files: &Path,
        setup: AgentSetup,
    ) -> RealAgent {
        let token: JoinTokenResponse = hub
            .create_token(
                cookie,
                &CreateJoinTokenRequest {
                    node_name: Some(name.into()),
                    reenroll_node_id: None,
                },
            )
            .await
            .json()
            .await
            .unwrap();
        RealAgent::start_with_token(hub, base, cookie, name, &token.token, files, setup).await
    }

    /// Like [`RealAgent::start_via`], joining with a join token the caller
    /// already made (for example with the `keepnet-hub node join-token`
    /// command) instead of one from the admin API.
    pub async fn start_with_token(
        hub: &Hub,
        base: &str,
        cookie: &str,
        name: &str,
        token: &str,
        files: &Path,
        setup: AgentSetup,
    ) -> RealAgent {
        let dir = files.parent().expect("files has a parent");
        let config = dir.join(format!("{name}.toml"));
        within(
            30,
            "the agent to join",
            keepnet_agent::join(
                base,
                token,
                &config,
                JoinOptions {
                    allow_insecure_http: true,
                    ca_cert: None,
                },
            ),
        )
        .await
        .expect("agent joins");
        // Top-level keys must come before any table, so rebuild the file:
        // the joined config (tables last) plus our keys inserted first.
        let joined = std::fs::read_to_string(&config).unwrap();
        let (top, tables) = match joined.find("\n[") {
            Some(i) => joined.split_at(i + 1),
            None => (joined.as_str(), ""),
        };
        // Drop the keys we set ourselves (TOML refuses duplicate keys).
        let top: String = top
            .lines()
            .filter(|l| !l.starts_with("read_only_paths") && !l.starts_with("trash_roots"))
            .map(|l| format!("{l}\n"))
            .collect();
        let text = format!(
            "{top}trash_roots = [{dir:?}]\ntrash_roots_only = true\n{}\n{tables}\n[index]\nroots = [{files:?}]\n",
            setup.extra_toml,
            dir = dir.to_str().unwrap(),
            files = files.to_str().unwrap(),
        );
        std::fs::write(&config, text).unwrap();
        let (shutdown, task) = spawn_agent(&config, None);
        let agent = RealAgent {
            name: name.into(),
            config,
            shutdown,
            task: Some(task),
        };
        wait_online(hub, cookie, name).await;
        agent
    }

    /// Stops the agent but keeps its config, so [`RealAgent::restart`] can
    /// bring it back: the node goes offline.
    pub async fn stop_keeping_config(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            let _ = within(20, "the agent to stop", task).await;
        }
    }

    /// Runs the agent again from the same config and waits until it is online.
    pub async fn restart(&mut self, hub: &Hub, cookie: &str) {
        self.restart_with_grace(hub, cookie, None).await;
    }

    /// [`RealAgent::restart`] with another grace period for sweeping stale
    /// partial files (`None`: the agent's own, six hours). A zero grace lets a
    /// test see a sweep without waiting for hours.
    pub async fn restart_with_grace(&mut self, hub: &Hub, cookie: &str, grace: Option<Duration>) {
        self.stop_keeping_config().await;
        let (shutdown, task) = spawn_agent(&self.config, grace);
        self.shutdown = shutdown;
        self.task = Some(task);
        wait_online(hub, cookie, &self.name).await;
    }

    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            let _ = within(20, "the agent to stop", task).await;
        }
    }
}

impl Drop for RealAgent {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn spawn_agent(
    config: &Path,
    grace: Option<Duration>,
) -> (
    CancellationToken,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        let config = config.to_path_buf();
        async move {
            let mut timings = keepnet_agent::Timings::default();
            if let Some(grace) = grace {
                timings.partial_grace = grace;
            }
            keepnet_agent::run_with_timings(&config, shutdown, timings).await
        }
    });
    (shutdown, task)
}

/// Waits until `name` is online (up to 15 s).
pub async fn wait_online(hub: &Hub, cookie: &str, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let list: NodeList = hub.get(routes::NODES, cookie).await.json().await.unwrap();
        if list.nodes.iter().any(|n| n.name == name && n.online) {
            return;
        }
        assert!(Instant::now() < deadline, "{name} never came online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
