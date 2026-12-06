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
    /// What the "Start at login" check found about how the agent starts by
    /// itself. `None` asks the system when the check runs (read-only queries to
    /// `systemctl`, `launchctl`, `schtasks` and `sc.exe`); tests inject facts.
    pub startup: Option<StartupFacts>,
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
    /// macOS: reads the LaunchAgent plist (`install::read_text_file`).
    pub read_text: fn(&Path) -> Option<String>,
    /// macOS: the version of the launcher installed at a path
    /// ([`crate::launcher::installed_launcher_version`]).
    pub launcher_version: fn(&Path) -> Option<u32>,
    /// macOS: the pid of the process TCC holds responsible for a pid
    /// ([`crate::launcher::responsible_pid`]).
    pub responsible_pid: fn(u32) -> Option<u32>,
    /// macOS: the executable path of a pid ([`crate::launcher::pid_path`]).
    pub pid_path: fn(u32) -> Option<PathBuf>,
    /// macOS: whose `gui/<uid>` launchd domain the agent's LaunchAgent lives
    /// in. `None` asks about the effective user ID.
    /// [`DoctorEnv::detect`] fills in the user who ran `sudo`, if any, so
    /// `sudo keepnet-agent doctor` doesn't ask about root's domain.
    pub launchd_uid: Option<u32>,
}

/// How the agent starts by itself, as one OS tells it. The pure verdicts in
/// `local.rs` judge these facts, so tests on any system can inject them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupFacts {
    /// Windows: which startup mechanisms exist (`"scheduled task"`,
    /// `"service"`).
    Windows(Vec<String>),
    Systemd(SystemdFacts),
    Launchd(LaunchdFacts),
}

/// Linux: what systemd says about the agent's unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemdFacts {
    /// `/etc/systemd/system/keepnet-agent.service` exists.
    pub system_unit: bool,
    /// The user unit (`~/.config/systemd/user/keepnet-agent.service`, or under
    /// `XDG_CONFIG_HOME`) exists.
    pub user_unit: bool,
    /// What `systemctl [--user] is-enabled` and `is-active` said about the unit
    /// doctor looks at (the system unit when it exists, else the user unit);
    /// `Err` is why systemd couldn't be asked. `None` when neither unit exists.
    pub state: Option<Result<UnitState, String>>,
    /// `/var/lib/systemd/linger/<user>` exists (the user's services survive
    /// logout). Only asked for a user unit.
    pub linger: Option<bool>,
    /// This system doesn't run systemd (no `/run/systemd/system`), so no unit
    /// could start the agent and the check has nothing to say.
    pub no_systemd: bool,
}

/// The first line `systemctl is-enabled` and `systemctl is-active` print
/// (`enabled`, `disabled`, `masked`, ...; `active`, `inactive`, `failed`,
/// `activating`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitState {
    pub enabled: String,
    pub active: String,
}

/// macOS: what launchd says about the agent's LaunchAgent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchdFacts {
    /// `~/Library/LaunchAgents/keepnet.agent.plist` exists.
    pub plist_exists: bool,
    /// The output of `launchctl print gui/<uid>/keepnet.agent`; `None` when the
    /// command failed (the job isn't loaded).
    pub print: Option<String>,
    /// The output of `launchctl print-disabled gui/<uid>`; `None` when the
    /// command failed.
    pub print_disabled: Option<String>,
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
            startup: None,
            proc_root: PathBuf::from("/proc"),
            process_user: crate::sysuser::process_user,
            process_uid: local::agent_uid_macos,
            read_text: crate::install::read_text_file,
            launcher_version: crate::launcher::installed_launcher_version,
            responsible_pid: crate::launcher::responsible_pid,
            pid_path: crate::launcher::pid_path,
            launchd_uid: local::detect_launchd_uid(),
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
pub(crate) const FDA_HOLDER: (&str, &str) = ("fda_holder", "Full Disk Access holder");
pub(crate) const STARTUP: (&str, &str) = ("startup", "Start at login");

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
    checks.push(local::fda_holder(opts, status.as_ref()));
    checks.push(local::startup(opts));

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
