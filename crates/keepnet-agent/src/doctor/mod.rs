//! `keepnet-agent doctor`: checks the agent's setup and says how to fix what
//! is wrong. Every problem comes with a concrete fix (a command to run or a
//! setting to change).
//!
//! The checks run in a fixed order with stable ids (they appear in `--json`
//! output and in the docs). The network checks build on each other: once one
//! fails, the rest are skipped, because they would only repeat its symptom.
//!
//! Doctor only reads: it never writes the config, never changes the system
//! and never registers with the hub (the hub counts a connection only after
//! the agent's hello, which doctor never sends).

mod local;
mod net;
mod render;

use crate::config::AgentConfig;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use render::render_text;

/// What doctor needs to know about the machine. [`DoctorEnv::detect`] fills it
/// in from the real system; tests build it by hand.
#[derive(Debug, Clone)]
pub struct DoctorEnv {
    /// `std::env::consts::OS` (`linux`, `macos`, `windows`).
    pub os: &'static str,
    pub is_elevated: bool,
    /// The user doctor runs as.
    pub user_name: Option<String>,
    pub home: Option<PathBuf>,
    /// File holding the inotify watch limit (Linux).
    pub inotify_limit_path: PathBuf,
    /// Now, in milliseconds since the Unix epoch.
    pub now_ms: i64,
    /// True inside a container (Docker, Podman, Kubernetes).
    pub in_container: bool,
    /// This executable, for the Full Disk Access instructions.
    pub current_exe: Option<PathBuf>,
    /// Windows: which startup mechanisms exist (`"scheduled task"`,
    /// `"service"`). `None` asks the system when the check runs.
    pub windows_startup: Option<Vec<String>>,
    /// Linux: where `/proc` is, to read the running agent's user from.
    pub proc_root: PathBuf,
    /// Windows: who the running agent (this pid) is, read from its process
    /// token. The real probe is [`crate::sysuser::process_user`]; tests on
    /// other systems inject a fake one.
    pub process_user: fn(u32) -> Option<crate::sysuser::ProcessUser>,
    /// macOS: the effective uid of the running agent (this pid), `None` when it
    /// can't be read or isn't a keepnet process. The real probe reads the
    /// process table.
    pub process_uid: fn(u32) -> Option<u32>,
}

impl DoctorEnv {
    pub fn detect() -> Self {
        DoctorEnv {
            os: std::env::consts::OS,
            is_elevated: crate::sysuser::is_elevated(),
            user_name: crate::sysuser::user_name(),
            home: crate::sysuser::home_dir(),
            inotify_limit_path: PathBuf::from("/proc/sys/fs/inotify/max_user_watches"),
            now_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
            in_container: detect_container(),
            current_exe: std::env::current_exe().ok(),
            windows_startup: None,
            proc_root: PathBuf::from("/proc"),
            process_user: crate::sysuser::process_user,
            process_uid: local::agent_uid_macos,
        }
    }
}

/// True inside Docker, Podman or Kubernetes.
fn detect_container() -> bool {
    if Path::new("/.dockerenv").exists()
        || Path::new("/run/.containerenv").exists()
        || std::env::var("KUBERNETES_SERVICE_HOST").is_ok_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    cfg!(target_os = "linux")
        && std::fs::read_to_string("/proc/1/cgroup")
            .is_ok_and(|text| cgroup_mentions_container(&text))
}

/// Whether the text of `/proc/1/cgroup` shows a container runtime.
fn cgroup_mentions_container(text: &str) -> bool {
    ["docker", "kubepods", "containerd"]
        .iter()
        .any(|name| text.contains(name))
}

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub config_path: PathBuf,
    /// Time limit for each network step.
    pub timeout: Duration,
    pub env: DoctorEnv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Warn,
    Fail,
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl Check {
    pub(crate) fn new(
        id: &str,
        title: &str,
        status: Status,
        detail: impl Into<String>,
        fix: Option<String>,
    ) -> Self {
        Check {
            id: id.into(),
            title: title.into(),
            status,
            detail: detail.into(),
            fix,
        }
    }

    pub(crate) fn ok(id: &str, title: &str, detail: impl Into<String>) -> Self {
        Self::new(id, title, Status::Ok, detail, None)
    }

    pub(crate) fn warn(
        id: &str,
        title: &str,
        detail: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self::new(id, title, Status::Warn, detail, Some(fix.into()))
    }

    pub(crate) fn fail(
        id: &str,
        title: &str,
        detail: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self::new(id, title, Status::Fail, detail, Some(fix.into()))
    }

    pub(crate) fn skip(id: &str, title: &str, why: impl Into<String>) -> Self {
        Self::new(id, title, Status::Skip, why, None)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub agent_version: String,
    pub config_path: String,
    pub checks: Vec<Check>,
}

impl Report {
    /// True when any check failed (warnings don't count).
    pub fn failed(&self) -> bool {
        self.checks.iter().any(|c| c.status == Status::Fail)
    }

    /// The check with this id.
    pub fn check(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }
}

// Check ids and titles.
pub(crate) const CONFIG: (&str, &str) = ("config", "Agent config");
pub(crate) const CONFIG_PERMISSIONS: (&str, &str) = ("config_permissions", "Config permissions");
pub(crate) const USER: (&str, &str) = ("user", "Running as");
pub(crate) const READ_ONLY_PATHS: (&str, &str) = ("read_only_paths", "Read-only paths");
pub(crate) const HUB_DNS: (&str, &str) = ("hub_dns", "Hub address");
pub(crate) const HUB_TCP: (&str, &str) = ("hub_tcp", "Hub connection");
pub(crate) const HUB_TLS: (&str, &str) = ("hub_tls", "Hub TLS certificate");
pub(crate) const HUB_AUTH: (&str, &str) = ("hub_auth", "Hub credential");
pub(crate) const AGENT_STATUS: (&str, &str) = ("agent_status", "Running agent");
pub(crate) const INOTIFY: (&str, &str) = ("inotify", "File watch limit");
pub(crate) const FULL_DISK_ACCESS: (&str, &str) = ("full_disk_access", "Full Disk Access");
pub(crate) const WINDOWS_STARTUP: (&str, &str) = ("windows_startup", "Start at login");

/// Runs every check. Never fails: a problem is a [`Check`] with a status.
pub async fn run(opts: &DoctorOptions) -> Report {
    let mut checks = Vec::new();
    let config = local::config(opts);
    checks.push(config.check);
    let cfg = config.config.as_ref();

    let status = crate::status::read_status(&opts.config_path);
    checks.push(local::config_permissions(opts));
    checks.push(local::user(opts, status.as_ref()));
    checks.push(local::read_only_paths(opts, cfg));
    checks.extend(net::checks(opts, cfg).await);
    checks.push(local::agent_status(opts, status.as_ref()));
    checks.push(local::inotify(opts, cfg, status.as_ref()));
    checks.push(local::full_disk_access(opts, status.as_ref()));
    checks.push(local::windows_startup(opts));

    Report {
        agent_version: keepnet_proto::VERSION.into(),
        config_path: opts.config_path.display().to_string(),
        checks,
    }
}

/// `'path'` on Unix, `"path"` on Windows: a path ready to paste into a command.
pub(crate) fn quote_path(os: &str, p: &Path) -> String {
    let s = p.display().to_string();
    if os == "windows" {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The `keepnet-agent join` command that re-enrolls this machine, with
/// `--config` when the config isn't in the default place.
pub(crate) fn join_command(opts: &DoctorOptions, hub_url: &str, extra: &str) -> String {
    let config = if opts.config_path == crate::config::default_config_path() {
        String::new()
    } else {
        format!("--config {} ", quote_path(opts.env.os, &opts.config_path))
    };
    let extra = if extra.is_empty() {
        String::new()
    } else {
        format!(" {extra}")
    };
    format!("keepnet-agent {config}join {hub_url} --token <token>{extra}")
}

/// How to get a new join token (the first half of every re-enroll fix).
pub(crate) const NEW_TOKEN: &str = "create a join token in the hub (Admin > Add a node), then run";

/// The result of loading the config.
pub(crate) struct LoadedConfig {
    pub check: Check,
    pub config: Option<AgentConfig>,
}

#[cfg(test)]
mod tests {
    use super::cgroup_mentions_container;

    #[test]
    fn container_runtimes_show_in_the_cgroup() {
        assert!(cgroup_mentions_container("12:cpu:/docker/4f2a\n"));
        assert!(cgroup_mentions_container("0::/kubepods/burstable/pod1\n"));
        assert!(cgroup_mentions_container(
            "1:name=systemd:/system.slice/containerd.service\n"
        ));
        assert!(!cgroup_mentions_container("0::/init.scope\n"));
        assert!(!cgroup_mentions_container(
            "0::/user.slice/user-1000.slice\n"
        ));
        assert!(!cgroup_mentions_container(""));
    }
}
