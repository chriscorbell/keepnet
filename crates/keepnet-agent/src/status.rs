//! `agent-status.json`: what the running agent says about itself.
//!
//! The agent keeps this small file next to its config, owner-only, and
//! rewrites it on every state change and every [`HEARTBEAT`]. `healthcheck`
//! (container health checks) and `doctor` read it to tell a connected agent
//! from one that stopped, hung, lost its credential or is too old for the hub.

use crate::index::Indexer;
use crate::private;
use anyhow::{Context, Result};
use keepnet_proto::agent::index::AgentIndexStatus;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub const STATUS_FILE: &str = "agent-status.json";
/// How often the running agent rewrites the file even when nothing changed.
pub const HEARTBEAT: Duration = Duration::from_secs(60);
/// A status file not rewritten for this long means the agent stopped or hung.
pub const STALE_AFTER: Duration = Duration::from_secs(180);
/// How long `Starting` and `Disconnected` still count as healthy: the agent
/// is reconnecting with backoff (at most a minute between attempts).
pub const RECONNECT_GRACE: Duration = Duration::from_secs(300);

/// Where the status file lives for a given config path.
pub fn status_path(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(STATUS_FILE),
        _ => PathBuf::from(STATUS_FILE),
    }
}

/// The agent's connection to the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    /// Started; no handshake yet.
    Starting,
    /// Handshake done; serving the hub.
    Connected,
    /// The connection dropped or can't be made; retrying with backoff.
    Disconnected,
    /// The hub refused the credential. Needs `keepnet-agent join` again.
    Rejected,
    /// The hub and the agent speak different protocol versions.
    Incompatible,
    /// The agent shut down on purpose (the file is its last word).
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub state: ConnState,
    /// When `state` began (ms since the Unix epoch).
    pub since_ms: i64,
    /// When the file was last written.
    pub updated_ms: i64,
    pub pid: u32,
    pub agent_version: String,
    pub hub_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The indexer's status when the file was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<AgentIndexStatus>,
    /// macOS: whether this process can read the TCC database, which only
    /// processes with Full Disk Access can. `None` elsewhere or when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_disk_access: Option<bool>,
}

/// Reads the status file next to `config_path`. `None`: missing or unreadable.
pub fn read_status(config_path: &Path) -> Option<AgentStatus> {
    let text = std::fs::read_to_string(status_path(config_path)).ok()?;
    serde_json::from_str(&text).ok()
}

/// What the status file says about the agent's health.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Healthy(String),
    Unhealthy(String),
}

impl Health {
    pub fn is_healthy(&self) -> bool {
        matches!(self, Health::Healthy(_))
    }

    pub fn message(&self) -> &str {
        match self {
            Health::Healthy(m) | Health::Unhealthy(m) => m,
        }
    }
}

/// Judges a status file read at `now_ms` (ms since the Unix epoch).
pub fn health(status: Option<&AgentStatus>, now_ms: i64) -> Health {
    use Health::{Healthy, Unhealthy};
    let Some(st) = status else {
        return Unhealthy("no status file: the agent isn't running or hasn't started yet".into());
    };
    if st.state == ConnState::Stopped {
        return Unhealthy("the agent stopped".into());
    }
    let age = now_ms.saturating_sub(st.updated_ms);
    if age > STALE_AFTER.as_millis() as i64 {
        return Unhealthy(format!(
            "the status file hasn't been updated for {}: the agent stopped or is hung",
            human_age(age)
        ));
    }
    let in_state = now_ms.saturating_sub(st.since_ms);
    let within_grace = in_state <= RECONNECT_GRACE.as_millis() as i64;
    let why = |what: &str| match &st.last_error {
        Some(e) => format!("{what} for {}: {e}", human_age(in_state)),
        None => format!("{what} for {}", human_age(in_state)),
    };
    match st.state {
        ConnState::Connected => Healthy(format!("connected to {}", st.hub_url)),
        ConnState::Starting if within_grace => Healthy("connecting to the hub".into()),
        ConnState::Disconnected if within_grace => Healthy(match &st.last_error {
            Some(e) => format!("reconnecting to the hub ({e})"),
            None => "reconnecting to the hub".into(),
        }),
        ConnState::Starting => Unhealthy(why("still connecting")),
        ConnState::Disconnected => Unhealthy(why("disconnected")),
        ConnState::Rejected => Unhealthy(
            "credential rejected: the hub no longer accepts this agent, re-enroll with \
             `keepnet-agent join`"
                .into(),
        ),
        ConnState::Incompatible => Unhealthy(
            "version mismatch: the hub can't work with this agent version, update the agent \
             (or the hub)"
                .into(),
        ),
        ConnState::Stopped => Unhealthy("the agent stopped".into()),
    }
}

fn human_age(ms: i64) -> String {
    let secs = (ms / 1000).max(0);
    match secs {
        0..=119 => format!("{secs}s"),
        120..=7199 => format!("{} min", secs / 60),
        _ => format!("{} h", secs / 3600),
    }
}

/// macOS only: whether this process has Full Disk Access, found by trying to
/// read the TCC database (readable only with that grant). `Some(false)` means
/// the grant is missing; `None` means unknown or not macOS.
///
/// The running agent records this at start, because `doctor` run from a
/// terminal inherits the terminal's grant, not the LaunchAgent's.
pub fn probe_full_disk_access(home: &Path) -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    probe_readable(
        &home
            .join("Library")
            .join("Application Support")
            .join("com.apple.TCC")
            .join("TCC.db"),
    )
}

/// `Some(true)` if `path` opens for reading, `Some(false)` if the OS says no
/// (permission denied or EPERM), `None` for anything else (such as a missing
/// file).
fn probe_readable(path: &Path) -> Option<bool> {
    match std::fs::File::open(path) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Some(false),
        Err(e) if e.raw_os_error() == Some(1) => Some(false),
        Err(_) => None,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Shared {
    path: PathBuf,
    indexer: Indexer,
    current: Mutex<AgentStatus>,
    /// Serializes file writes, so the last one to start has the latest state.
    write: Mutex<()>,
    wake: Notify,
    /// Stops the heartbeat task.
    stop: CancellationToken,
}

impl Shared {
    /// Writes the current state to the file now. Failures are only logged.
    fn write_now(&self) {
        let _serialize = lock(&self.write);
        let mut snapshot = lock(&self.current).clone();
        snapshot.updated_ms = now_ms();
        snapshot.index = Some(self.indexer.status());
        if let Err(e) = write_status(&self.path, &snapshot) {
            tracing::debug!("cannot write {}: {e:#}", self.path.display());
        }
    }

    fn finish(&self) {
        {
            let mut cur = lock(&self.current);
            if cur.state != ConnState::Stopped {
                cur.state = ConnState::Stopped;
                cur.since_ms = now_ms();
                cur.last_error = None;
            }
        }
        self.write_now();
        self.stop.cancel();
    }
}

/// Atomically replaces the status file, owner-only.
fn write_status(path: &Path, status: &AgentStatus) -> Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    private::create_private_dir(&dir)?;
    let text = serde_json::to_string_pretty(status).context("cannot encode the status")?;
    let tmp = dir.join(format!(".{STATUS_FILE}.tmp-{:08x}", rand::random::<u32>()));
    let result = (|| -> Result<()> {
        let mut f = private::open_private(&tmp)?;
        f.write_all(text.as_bytes())?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Keeps the status file up to date. Cheap to clone; every clone reports into
/// the same file.
#[derive(Clone)]
pub struct StatusReporter {
    shared: Arc<Shared>,
}

impl StatusReporter {
    /// Writes the `Starting` state now and starts the heartbeat task, which
    /// rewrites the file every [`HEARTBEAT`] with a fresh index snapshot. When
    /// `shutdown` is cancelled the task writes the final `Stopped` state and
    /// ends. Must run inside a tokio runtime.
    pub fn spawn(
        config_path: &Path,
        hub_url: &str,
        indexer: Indexer,
        shutdown: CancellationToken,
    ) -> Self {
        Self::spawn_with(config_path, hub_url, indexer, shutdown, HEARTBEAT)
    }

    #[doc(hidden)]
    pub fn spawn_with(
        config_path: &Path,
        hub_url: &str,
        indexer: Indexer,
        shutdown: CancellationToken,
        heartbeat: Duration,
    ) -> Self {
        let now = now_ms();
        let shared = Arc::new(Shared {
            path: status_path(config_path),
            indexer,
            current: Mutex::new(AgentStatus {
                state: ConnState::Starting,
                since_ms: now,
                updated_ms: now,
                pid: std::process::id(),
                agent_version: env!("CARGO_PKG_VERSION").to_string(),
                hub_url: hub_url.to_string(),
                last_error: None,
                index: None,
                full_disk_access: crate::sysuser::home_dir()
                    .and_then(|home| probe_full_disk_access(&home)),
            }),
            write: Mutex::new(()),
            wake: Notify::new(),
            stop: shutdown,
        });
        shared.write_now();

        let task = shared.clone();
        tokio::spawn(async move {
            let mut tick =
                tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = task.stop.cancelled() => {
                        task.finish();
                        return;
                    }
                    _ = task.wake.notified() => {}
                    _ = tick.tick() => {}
                }
                let writer = task.clone();
                // A blocking write must not stall the runtime's workers.
                let _ = tokio::task::spawn_blocking(move || writer.write_now()).await;
            }
        });
        Self { shared }
    }

    /// Records a state change and writes it soon. `error` says why (shown by
    /// `doctor`). The same state again only updates the error: the time the
    /// state began stays. Once stopped, nothing changes.
    pub fn set(&self, state: ConnState, error: Option<String>) {
        {
            let mut cur = lock(&self.shared.current);
            if cur.state == ConnState::Stopped {
                return;
            }
            if cur.state != state {
                cur.state = state;
                cur.since_ms = now_ms();
            }
            cur.last_error = error;
        }
        self.shared.wake.notify_one();
    }

    /// Records the hub the agent now talks to (after a re-enroll).
    pub fn set_hub_url(&self, hub_url: &str) {
        let changed = {
            let mut cur = lock(&self.shared.current);
            let changed = cur.hub_url != hub_url;
            if changed {
                cur.hub_url = hub_url.to_string();
            }
            changed
        };
        if changed {
            self.shared.wake.notify_one();
        }
    }

    /// Writes the final `Stopped` state right now and ends the heartbeat task.
    pub fn finish(&self) {
        self.shared.finish();
    }

    /// A guard that calls [`StatusReporter::finish`] when dropped, so every way
    /// out of the connection loop leaves a `Stopped` file.
    pub fn finish_on_drop(&self) -> FinishOnDrop {
        FinishOnDrop(self.clone())
    }
}

/// See [`StatusReporter::finish_on_drop`].
pub struct FinishOnDrop(StatusReporter);

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const SEC: i64 = 1000;

    fn status(state: ConnState, in_state_s: i64, age_s: i64) -> AgentStatus {
        AgentStatus {
            state,
            since_ms: NOW - in_state_s * SEC,
            updated_ms: NOW - age_s * SEC,
            pid: 1234,
            agent_version: "0.1.0".into(),
            hub_url: "https://hub.example.lan".into(),
            last_error: Some("connection refused".into()),
            index: None,
            full_disk_access: None,
        }
    }

    fn verdict(st: &AgentStatus) -> Health {
        health(Some(st), NOW)
    }

    #[test]
    fn no_file_is_unhealthy() {
        let h = health(None, NOW);
        assert!(!h.is_healthy());
        assert!(h.message().contains("no status file"), "{}", h.message());
    }

    #[test]
    fn connected_is_healthy() {
        let h = verdict(&status(ConnState::Connected, 4000, 10));
        assert!(h.is_healthy(), "{h:?}");
        // Connected for a long time still counts, as long as it heartbeats.
        assert!(verdict(&status(ConnState::Connected, 90_000, 59)).is_healthy());
    }

    #[test]
    fn a_stale_file_is_unhealthy_in_any_state() {
        for state in [
            ConnState::Connected,
            ConnState::Starting,
            ConnState::Disconnected,
        ] {
            let h = verdict(&status(state, 200, 181));
            assert!(!h.is_healthy(), "{state:?}: {h:?}");
            assert!(h.message().contains("hung"), "{}", h.message());
            assert!(verdict(&status(state, 200, 179)).is_healthy(), "{state:?}");
        }
        // A clock that ran backwards doesn't make the file stale.
        assert!(verdict(&status(ConnState::Connected, 0, -30)).is_healthy());
    }

    #[test]
    fn connecting_and_reconnecting_have_a_grace_period() {
        for (state, word) in [
            (ConnState::Starting, "connecting"),
            (ConnState::Disconnected, "reconnecting"),
        ] {
            let ok = verdict(&status(state, 300, 5));
            assert!(ok.is_healthy(), "{state:?}: {ok:?}");
            assert!(ok.message().contains(word), "{}", ok.message());
            let bad = verdict(&status(state, 301, 5));
            assert!(!bad.is_healthy(), "{state:?}: {bad:?}");
            assert!(
                bad.message().contains("connection refused"),
                "{}",
                bad.message()
            );
        }
    }

    #[test]
    fn rejected_incompatible_and_stopped_are_unhealthy_at_once() {
        let h = verdict(&status(ConnState::Rejected, 1, 1));
        assert!(!h.is_healthy());
        assert!(h.message().contains("credential rejected"));
        assert!(h.message().contains("keepnet-agent join"));
        let h = verdict(&status(ConnState::Incompatible, 1, 1));
        assert!(!h.is_healthy());
        assert!(h.message().contains("version mismatch"));
        let h = verdict(&status(ConnState::Stopped, 1, 1));
        assert_eq!(h, Health::Unhealthy("the agent stopped".into()));
        // Stopped wins over stale.
        let h = verdict(&status(ConnState::Stopped, 9999, 9999));
        assert_eq!(h, Health::Unhealthy("the agent stopped".into()));
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(human_age(45_000), "45s");
        assert_eq!(human_age(5 * 60_000), "5 min");
        assert_eq!(human_age(3 * 3_600_000), "3 h");
        assert_eq!(human_age(-5), "0s");
    }

    #[test]
    fn status_json_round_trip() {
        let mut st = status(ConnState::Connected, 5, 1);
        st.full_disk_access = Some(false);
        let text = serde_json::to_string(&st).unwrap();
        assert!(text.contains(r#""state":"connected""#), "{text}");
        assert_eq!(serde_json::from_str::<AgentStatus>(&text).unwrap(), st);
        // Optional fields may be missing (an older or newer agent).
        let min = r#"{"state":"stopped","since_ms":1,"updated_ms":2,"pid":3,
            "agent_version":"0.1.0","hub_url":"https://hub.example.lan"}"#;
        let st: AgentStatus = serde_json::from_str(min).unwrap();
        assert_eq!(st.state, ConnState::Stopped);
        assert!(st.last_error.is_none() && st.index.is_none());
    }

    #[test]
    fn status_path_sits_next_to_the_config() {
        assert_eq!(
            status_path(Path::new("/cfg/keepnet/agent.toml")),
            Path::new("/cfg/keepnet/agent-status.json")
        );
        assert_eq!(
            status_path(Path::new("agent.toml")),
            Path::new("agent-status.json")
        );
    }

    #[test]
    fn full_disk_access_probe() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("TCC.db");
        assert_eq!(probe_readable(&file), None, "missing is unknown");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(probe_readable(&file), Some(true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            // Root reads anything.
            let expected = if crate::sysuser::is_elevated() {
                Some(true)
            } else {
                Some(false)
            };
            assert_eq!(probe_readable(&file), expected);
        }
        // Not macOS: no answer.
        if !cfg!(target_os = "macos") {
            assert_eq!(probe_full_disk_access(dir.path()), None);
        }
    }

    #[tokio::test]
    async fn the_reporter_writes_state_changes_and_the_final_stop() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg").join("agent.toml");
        let stop = CancellationToken::new();
        let indexer = Indexer::spawn(&config, Default::default(), stop.child_token());
        let reporter = StatusReporter::spawn_with(
            &config,
            "https://hub.example.lan",
            indexer,
            stop.child_token(),
            Duration::from_millis(40),
        );
        // Written before spawn returns.
        let first = read_status(&config).expect("the starting state is on disk");
        assert_eq!(first.state, ConnState::Starting);
        assert_eq!(first.pid, std::process::id());
        assert!(first.index.is_some());

        reporter.set(ConnState::Connected, None);
        let st = wait_for(&config, |s| s.state == ConnState::Connected).await;
        assert!(st.since_ms >= first.since_ms);

        // The heartbeat rewrites the file without a state change.
        let beat = wait_for(&config, |s| s.updated_ms > st.updated_ms).await;
        assert_eq!(beat.since_ms, st.since_ms);

        // The same state again keeps `since_ms`, and the error follows it.
        reporter.set(ConnState::Disconnected, Some("boom".into()));
        let down = wait_for(&config, |s| s.state == ConnState::Disconnected).await;
        reporter.set(ConnState::Disconnected, Some("still boom".into()));
        let again = wait_for(&config, |s| s.last_error.as_deref() == Some("still boom")).await;
        assert_eq!(again.since_ms, down.since_ms);

        reporter.set_hub_url("https://other.example.lan");
        wait_for(&config, |s| s.hub_url == "https://other.example.lan").await;

        // Cancelling the token ends the task with a Stopped file, and a late
        // `set` can't undo it.
        stop.cancel();
        let end = wait_for(&config, |s| s.state == ConnState::Stopped).await;
        reporter.set(ConnState::Connected, None);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(read_status(&config).unwrap().state, ConnState::Stopped);
        assert!(!health(Some(&end), now_ms()).is_healthy());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&status_path(&config)), 0o600);
        }
        // No temp files left behind (the index state may sit next to it).
        for entry in std::fs::read_dir(config.parent().unwrap()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.contains(".tmp-"), "{name}");
        }
    }

    #[tokio::test]
    async fn finish_on_drop_leaves_a_stopped_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("agent.toml");
        let stop = CancellationToken::new();
        let indexer = Indexer::spawn(&config, Default::default(), stop.child_token());
        let reporter = StatusReporter::spawn(
            &config,
            "https://hub.example.lan",
            indexer,
            stop.child_token(),
        );
        reporter.set(ConnState::Connected, None);
        {
            let _guard = reporter.finish_on_drop();
        }
        // Written synchronously by the guard, no waiting needed.
        assert_eq!(read_status(&config).unwrap().state, ConnState::Stopped);
        stop.cancel();
    }

    async fn wait_for(config: &Path, ok: impl Fn(&AgentStatus) -> bool) -> AgentStatus {
        let found = async {
            loop {
                if let Some(st) = read_status(config).filter(&ok) {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), found)
            .await
            .expect("the status file never reached the expected state")
    }
}
