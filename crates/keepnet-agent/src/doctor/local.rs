//! The checks that look only at this machine: config, permissions, user,
//! read-only paths, the running agent, watch limits, Full Disk Access and
//! start-at-login.

use super::{
    AGENT_STATUS, CONFIG, CONFIG_PERMISSIONS, Check, DoctorOptions, FDA_HOLDER, FULL_DISK_ACCESS,
    INOTIFY, LaunchdFacts, LoadedConfig, NEW_TOKEN, READ_ONLY_PATHS, STARTUP, StartupFacts,
    SystemdFacts, USER, UnitState, join_command, quote_path,
};
use crate::config::AgentConfig;
use crate::launcher::LaunchScheme;
use crate::status::{self, AgentStatus, ConnState, Health};
use std::path::{Path, PathBuf};

/// Detail for checks that can't run without a usable config.
pub(super) const NO_CONFIG: &str = "skipped: no usable config";

fn is_missing(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// `config`: the file loads (with environment overrides) and is valid.
pub(super) fn config(opts: &DoctorOptions) -> LoadedConfig {
    let (id, title) = CONFIG;
    let path = &opts.config_path;
    if is_missing(path) {
        let fix = format!(
            "enroll this machine: {NEW_TOKEN}\n{}",
            join_command(opts, "<hub-url>", "")
        );
        return LoadedConfig {
            check: Check::fail(
                id,
                title,
                format!("no agent config at {}", path.display()),
                fix,
            ),
            config: None,
        };
    }
    match AgentConfig::load(path) {
        Ok(cfg) => LoadedConfig {
            check: Check::ok(
                id,
                title,
                format!(
                    "{} at {} ({})",
                    cfg.node_name,
                    cfg.hub_url.trim_end_matches('/'),
                    path.display()
                ),
            ),
            config: Some(cfg),
        },
        Err(e) => {
            let fix = format!(
                "correct the setting named above in {}, or enroll again: {NEW_TOKEN}\n{}",
                path.display(),
                join_command(opts, "<hub-url>", "")
            );
            LoadedConfig {
                check: Check::fail(id, title, format!("{e:#}"), fix),
                config: None,
            }
        }
    }
}

/// The name of the folder the agent keeps its config in (the default location
/// and the container layout both use it).
const AGENT_DIR: &str = "keepnet";

/// `config_permissions`: the config (it holds the credential) and, when it is
/// in the agent's own folder, that folder are private.
pub(super) fn config_permissions(opts: &DoctorOptions) -> Check {
    let (id, title) = CONFIG_PERMISSIONS;
    let path = &opts.config_path;
    if is_missing(path) {
        return Check::skip(id, title, "skipped: there is no config file");
    }
    let mut targets = vec![path.clone()];
    // The folder is the agent's own (and checked) only when it is the
    // `keepnet` folder the agent creates; a config someone put in their home
    // folder or elsewhere doesn't make that folder the agent's business.
    if let Some(dir) = path
        .parent()
        .filter(|d| d.file_name().is_some_and(|n| n == AGENT_DIR))
    {
        targets.push(dir.to_path_buf());
    }
    let mut problems = Vec::new();
    let mut unreadable = Vec::new();
    for t in &targets {
        match crate::private::check_private(t) {
            Ok(found) => problems.extend(found),
            Err(e) => unreadable.push(format!("cannot check {}: {e}", t.display())),
        }
    }
    if !problems.is_empty() {
        let detail = problems
            .iter()
            .map(|p| p.message.clone())
            .collect::<Vec<_>>()
            .join("; ");
        let fix = problems
            .iter()
            .map(|p| p.fix.clone())
            .collect::<Vec<_>>()
            .join("\n");
        return Check::fail(id, title, detail, fix);
    }
    if !unreadable.is_empty() {
        return Check::warn(
            id,
            title,
            unreadable.join("; "),
            "make sure this user can read the config file and its folder",
        );
    }
    Check::ok(
        id,
        title,
        if targets.len() > 1 {
            "only this user can read the config and its folder"
        } else {
            "only this user can read the config"
        },
    )
}

/// The effective uid of process `pid`, read from `<proc_root>/<pid>/status`.
/// `None` when there is no such process, it isn't a keepnet agent (a recycled
/// pid, or a pid from another container's namespace) or the file can't be
/// read.
fn agent_uid(proc_root: &Path, pid: u32) -> Option<u32> {
    let text = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status")).ok()?;
    let name = text.lines().find_map(|l| l.strip_prefix("Name:"))?.trim();
    if !name.starts_with("keepnet") {
        return None;
    }
    // "Uid:\treal\teffective\tsaved\tfs"
    text.lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// The effective uid of process `pid` on macOS, read from the process table.
/// `None` when there is no such process or it isn't a keepnet agent (its
/// command name doesn't start with `keepnet`); `None` on other systems.
#[cfg(target_os = "macos")]
pub(super) fn agent_uid_macos(pid: u32) -> Option<u32> {
    // SAFETY: an all-zero `proc_bsdinfo` is a valid out-parameter (plain
    // integers and arrays).
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a `proc_bsdinfo` and `size` is its size; the call
    // writes at most `size` bytes and returns how many it wrote.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    let comm: Vec<u8> = info
        .pbi_comm
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    comm.starts_with(b"keepnet").then_some(info.pbi_uid)
}

/// See the macOS version: there is no process table to read elsewhere.
#[cfg(not(target_os = "macos"))]
pub(super) fn agent_uid_macos(_pid: u32) -> Option<u32> {
    None
}

/// What doctor learned about the running agent's own user.
struct AgentUser {
    /// How the agent's user reads in the detail ("root", "uid 1000, an ordinary
    /// user", `NODE-A\alice, medium integrity (not elevated)`).
    who: String,
    /// The agent can read and write everything on this machine.
    powerful: bool,
}

/// The running agent's own user, when the status file shows a running agent
/// and this OS lets doctor read it: the pid's uid on Linux (through `/proc`)
/// and macOS, its process token on Windows. `None` when it isn't running or
/// can't be queried.
fn agent_user(opts: &DoctorOptions, pid: u32) -> Option<AgentUser> {
    match opts.env.os {
        "linux" | "macos" => {
            let uid = if opts.env.os == "linux" {
                agent_uid(&opts.env.proc_root, pid)
            } else {
                (opts.env.process_uid)(pid)
            }?;
            Some(if uid == 0 {
                AgentUser {
                    who: "root".into(),
                    powerful: true,
                }
            } else {
                AgentUser {
                    who: format!("uid {uid}, an ordinary user"),
                    powerful: false,
                }
            })
        }
        "windows" => {
            let u = (opts.env.process_user)(pid)?;
            let powerful = u.elevated || matches!(u.integrity, Some("high" | "system"));
            let level = u
                .integrity
                .map(|i| format!(", {i} integrity"))
                .unwrap_or_default();
            let elevated = if u.elevated {
                "elevated"
            } else {
                "not elevated"
            };
            Some(AgentUser {
                who: format!("{}{level} ({elevated})", u.qualified_name),
                powerful,
            })
        }
        _ => None,
    }
}

/// `user`: an elevated agent gives the hub's operator the whole machine.
///
/// This judges the running agent (the user of the pid in its status file),
/// whichever way the OS lets doctor read it. When the agent's own user is
/// known, doctor's own elevation doesn't matter: doctor is often run from an
/// elevated shell while the agent runs as an ordinary user. Without a readable
/// agent it describes this (doctor) process and says why.
pub(super) fn user(opts: &DoctorOptions, st: Option<&AgentStatus>) -> Check {
    let (id, title) = USER;
    let fix = if opts.env.os == "windows" {
        "run the agent as an ordinary user: run `keepnet-agent install` from a normal \
         (non-elevated) terminal"
    } else {
        "run the agent as an ordinary user: run `keepnet-agent install` as that user, or \
         `sudo keepnet-agent install --system --user <name>` for a system-wide install"
    };
    let power = "this works, but whoever controls the hub can then read and write everything \
                 on this machine";

    let running = st.filter(|s| s.state != ConnState::Stopped);
    if let Some((pid, agent)) = running.and_then(|s| agent_user(opts, s.pid).map(|a| (s.pid, a))) {
        let lead = format!("the running agent (pid {pid}) runs as {}", agent.who);
        return if agent.powerful {
            Check::warn(id, title, format!("{lead}: {power}"), fix)
        } else {
            Check::ok(id, title, lead)
        };
    }

    let name = opts.env.user_name.as_deref();
    let silent_ms = running.map(|s| opts.env.now_ms - s.updated_ms);
    let about = match running {
        None => " (this describes the doctor process; the agent isn't running, so its own user is \
             unknown)"
            .to_string(),
        // A status file the agent stopped rewriting: it crashed or was killed
        // without saying so, and its pid is gone or someone else's.
        Some(_) if silent_ms.is_some_and(|ms| ms > status::STALE_AFTER.as_millis() as i64) => {
            format!(
                " (this describes the doctor process; the agent doesn't seem to be running (its \
                 status file hasn't changed for {}), so its own user is unknown)",
                human_duration(silent_ms.unwrap_or_default())
            )
        }
        Some(s) if opts.env.os == "windows" => {
            // Not knowing must not read as "fine": an elevated agent is the
            // case this check exists for.
            return Check::skip(
                id,
                title,
                format!(
                    "can't tell: the running agent (pid {}) couldn't be queried, for example \
                     because it runs under another account and this terminal isn't elevated; \
                     run doctor from an elevated terminal to check it",
                    s.pid
                ),
            );
        }
        Some(_) => {
            " (this describes the doctor process: the running agent's user couldn't be read)"
                .to_string()
        }
    };
    if opts.env.is_elevated {
        let who = name.unwrap_or("an administrator");
        return Check::warn(
            id,
            title,
            format!("{who} with administrator rights: {power}{about}"),
            fix,
        );
    }
    Check::ok(
        id,
        title,
        match name {
            Some(n) => format!("{n}, an ordinary user{about}"),
            None => format!("an ordinary user{about}"),
        },
    )
}

/// `read_only_paths`: every configured path exists.
pub(super) fn read_only_paths(opts: &DoctorOptions, cfg: Option<&AgentConfig>) -> Check {
    let (id, title) = READ_ONLY_PATHS;
    let Some(cfg) = cfg else {
        return Check::skip(id, title, NO_CONFIG);
    };
    if cfg.read_only_paths.is_empty() {
        return Check::ok(
            id,
            title,
            "none configured: consider marking irreplaceable folders (backups, originals) \
             read-only with `read_only_paths` in the config",
        );
    }
    let missing: Vec<&String> = cfg
        .read_only_paths
        .iter()
        .filter(|p| {
            let native = crate::readonly::to_wire(p)
                .and_then(|w| crate::paths::resolve_current(&w).ok())
                .and_then(|t| match t {
                    crate::paths::Target::Path { native, .. } => Some(native),
                    crate::paths::Target::VirtualRoot => None,
                });
            native.is_some_and(|n| is_missing(&n))
        })
        .collect();
    if missing.is_empty() {
        return Check::ok(
            id,
            title,
            format!(
                "{} protected: {}",
                cfg.read_only_paths.len(),
                list(&cfg.read_only_paths)
            ),
        );
    }
    let detail = missing
        .iter()
        .map(|p| format!("{p} does not exist"))
        .collect::<Vec<_>>()
        .join("; ");
    Check::warn(
        id,
        title,
        format!("{detail}: a typo here protects nothing"),
        format!(
            "correct it in `read_only_paths` in {}",
            quote_path(opts.env.os, &opts.config_path)
        ),
    )
}

fn list(items: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut s = items
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > SHOWN {
        s.push_str(&format!(" and {} more", items.len() - SHOWN));
    }
    s
}

/// "3h 12m", "5m 10s", "42s".
pub(super) fn human_duration(ms: i64) -> String {
    let secs = (ms.max(0) / 1000) as u64;
    let (d, h, m, s) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

/// What to run to find out why the agent isn't running, per OS.
fn not_running_fix(opts: &DoctorOptions) -> String {
    if opts.env.in_container {
        return "check the container: is it running, and what do its logs say (for example \
                `docker logs <container>`)?"
            .into();
    }
    match opts.env.os {
        "macos" => "if it is installed, check the LaunchAgent: \
                    launchctl print gui/$(id -u)/keepnet.agent\n\
                    if not, install it: keepnet-agent install"
            .into(),
        "windows" => "if it is installed, check it: schtasks /Query /TN \"Keepnet Agent\"\n\
                      if not, install it: keepnet-agent install"
            .into(),
        _ => "if it is installed, check it: systemctl --user status keepnet-agent \
              (systemctl status keepnet-agent for a system-wide install)\n\
              if not, install it: keepnet-agent install"
            .into(),
    }
}

/// `agent_status`: what the running agent says about itself.
pub(super) fn agent_status(opts: &DoctorOptions, st: Option<&AgentStatus>) -> Check {
    let (id, title) = AGENT_STATUS;
    let Some(st) = st else {
        return Check::warn(
            id,
            title,
            "the agent doesn't seem to be running (no status file)",
            not_running_fix(opts),
        );
    };
    let now = opts.env.now_ms;
    let age = now - st.updated_ms;
    let mut extra = String::new();
    if let Some(idx) = &st.index {
        for e in &idx.errors {
            extra.push_str(&format!("; index: {e}"));
        }
    }
    let error = st
        .last_error
        .as_deref()
        .map(|e| format!(" (last error: {e})"))
        .unwrap_or_default();
    let fresh = age <= status::STALE_AFTER.as_millis() as i64;
    let rejected_fix = || {
        format!(
            "the node was revoked or re-enrolled: {NEW_TOKEN}\n{}",
            join_command(opts, &st.hub_url, "")
        )
    };
    if fresh {
        match st.state {
            ConnState::Rejected => {
                return Check::fail(
                    id,
                    title,
                    format!("the hub rejected this agent's credential{error}{extra}"),
                    rejected_fix(),
                );
            }
            ConnState::Incompatible => {
                return Check::fail(
                    id,
                    title,
                    format!(
                        "the hub can't work with agent version {}{error}{extra}",
                        st.agent_version
                    ),
                    "update the agent (or the hub) so both run the same release",
                );
            }
            _ => {}
        }
    }
    match status::health(Some(st), now) {
        Health::Healthy(why) => {
            let detail = if st.state == ConnState::Connected {
                format!(
                    "connected for {} (pid {}, version {}){extra}",
                    human_duration(now - st.since_ms),
                    st.pid,
                    st.agent_version
                )
            } else {
                format!("{why}{error}{extra}")
            };
            Check::ok(id, title, detail)
        }
        Health::Unhealthy(why) => {
            let fix = if fresh && st.state != ConnState::Stopped {
                format!(
                    "the agent keeps retrying by itself. If this lasts, run the checks above \
                     again and read its log. If it is installed: {}",
                    log_hint(opts)
                )
            } else {
                format!("restart or reinstall it:\n{}", not_running_fix(opts))
            };
            Check::warn(id, title, format!("{why}{error}{extra}"), fix)
        }
    }
}

fn log_hint(opts: &DoctorOptions) -> &'static str {
    if opts.env.in_container {
        "docker logs <container>"
    } else {
        match opts.env.os {
            "macos" => "see ~/Library/Logs/keepnet-agent.log",
            "windows" => "see the keepnet-agent log file next to the config",
            _ => "journalctl --user -u keepnet-agent -e",
        }
    }
}

/// The most the kernel accepts for `max_user_watches`.
const KERNEL_MAX_WATCHES: u64 = 4_194_304;

/// A value for `fs.inotify.max_user_watches` that covers `needed` folders with
/// room to spare and is higher than the current `limit`; `None` when the limit
/// is already as high as the kernel allows.
fn suggested_watches(needed: u64, limit: u64) -> Option<u64> {
    let wanted = (needed as f64 * 1.25).ceil() as u64;
    let mut n = wanted.max(1).next_power_of_two().max(524_288);
    while n <= limit {
        n = n.saturating_mul(2);
    }
    let n = n.min(KERNEL_MAX_WATCHES);
    (n > limit).then_some(n)
}

/// What the agent's index errors say about why folders have no watch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WatchCause {
    /// The kernel's `max_user_watches` was hit.
    Kernel,
    /// The agent's own `[index] max_watches` cap was hit.
    Cap,
    /// Nothing says which; could be permissions, a network mount, ...
    Unknown,
}

fn watch_cause(st: Option<&AgentStatus>) -> WatchCause {
    let errors = st
        .and_then(|s| s.index.as_ref())
        .map(|i| i.errors.as_slice())
        .unwrap_or_default();
    // The messages come from the agent's index/watch.rs.
    if errors
        .iter()
        .any(|e| e.contains("inotify watch limit reached"))
    {
        WatchCause::Kernel
    } else if errors
        .iter()
        .any(|e| e.contains("watch limit reached (max_watches"))
    {
        WatchCause::Cap
    } else {
        WatchCause::Unknown
    }
}

/// `inotify` (Linux): enough watches for the folders the index needs.
///
/// Folders without a live watch have several causes: the kernel limit, the
/// agent's own `[index] max_watches` cap, and a watch the kernel refused for that
/// folder (network mounts, file systems that can't report changes). Folders this
/// user may not read at all (`/root`, other users' homes) are not counted by the
/// agent: they have nothing to watch. The kernel limit is only
/// suggested when the agent said it hit it, or when the folders the agent knows
/// about don't fit under it.
pub(super) fn inotify(
    opts: &DoctorOptions,
    cfg: Option<&AgentConfig>,
    st: Option<&AgentStatus>,
) -> Check {
    let (id, title) = INOTIFY;
    if opts.env.os != "linux" {
        return Check::skip(id, title, "skipped: only applies to Linux");
    }
    if cfg.is_some_and(|c| !c.index.enabled) {
        return Check::skip(id, title, "skipped: indexing is disabled in the config");
    }
    let limit: Option<u64> = std::fs::read_to_string(&opts.env.inotify_limit_path)
        .ok()
        .and_then(|t| t.trim().parse().ok());
    let Some(limit) = limit else {
        return Check::skip(
            id,
            title,
            format!(
                "skipped: cannot read {}",
                opts.env.inotify_limit_path.display()
            ),
        );
    };
    let counts = st
        .and_then(|s| s.index.as_ref())
        .map(|i| {
            (
                i.watched_dirs,
                i.unwatched_dirs,
                i.watched_dirs + i.unwatched_dirs,
            )
        })
        .filter(|&(_, _, total)| total > 0);
    let cause = watch_cause(st);
    let config_file = quote_path(opts.env.os, &opts.config_path);
    let in_container = |mut fix: String| {
        if opts.env.in_container {
            fix.push_str(
                "\nin a container this limit belongs to the host: run the command on the host",
            );
        }
        fix
    };
    // The sysctl command for `total` folders, or advice when none helps.
    let sysctl = |total: u64| -> String {
        match suggested_watches(total, limit) {
            Some(n) => in_container(format!(
                "echo fs.inotify.max_user_watches={n} | sudo tee /etc/sysctl.d/90-keepnet.conf && \
                 sudo sysctl --system"
            )),
            None => format!(
                "the limit ({limit}) is already as high as the kernel allows: narrow `roots` \
                 under `[index]` in {config_file} to the folders you need"
            ),
        }
    };
    let cap_advice = |total: u64, cap: usize| {
        format!(
            "raise `max_watches` under `[index]` in {config_file} (now {cap}; at least {total} \
             needed)"
        )
    };

    let Some((watched, unwatched, total)) = counts else {
        if limit >= 65_536 {
            return Check::ok(
                id,
                title,
                format!("the limit is {limit} (no folder count from the agent yet)"),
            );
        }
        return Check::warn(
            id,
            title,
            format!(
                "the limit is only {limit}: large folder trees will fall back to scheduled \
                 rescans (the agent hasn't reported how many folders it needs yet)"
            ),
            sysctl(0),
        );
    };

    if unwatched == 0 {
        if total.saturating_mul(10) > limit.saturating_mul(9) {
            return Check::warn(
                id,
                title,
                format!(
                    "{watched} folders are watched, close to the limit of {limit}: new folders \
                     will fall back to scheduled rescans"
                ),
                sysctl(total),
            );
        }
        return Check::ok(
            id,
            title,
            format!("{watched} folders watched; the limit is {limit}"),
        );
    }

    let lead = format!("{unwatched} of {total} folders have no live watch");
    let rescans = "they are covered by scheduled rescans, so changes there show up later";
    match cause {
        WatchCause::Cap => Check::warn(
            id,
            title,
            format!(
                "{lead}: the agent's own cap (`max_watches` under `[index]`) was reached; \
                     {rescans}"
            ),
            match cfg {
                Some(c) => cap_advice(total, c.index.max_watches),
                None => format!(
                    "raise `max_watches` under `[index]` in {config_file} (at least {total} \
                         needed)"
                ),
            },
        ),
        WatchCause::Kernel => {
            let mut fix = sysctl(total);
            if let Some(cfg) = cfg
                && total > cfg.index.max_watches as u64
            {
                fix.push_str(&format!(
                    "\nalso {}",
                    cap_advice(total, cfg.index.max_watches)
                ));
            }
            let shared = if total.saturating_mul(10) <= limit.saturating_mul(9) {
                ", which every program of this user shares, so other programs are using most of it"
            } else {
                ""
            };
            Check::warn(
                id,
                title,
                format!(
                    "{lead}: the kernel's limit of {limit} watches was reached{shared}; {rescans}"
                ),
                fix,
            )
        }
        WatchCause::Unknown if total > limit => {
            let mut fix = sysctl(total);
            if let Some(cfg) = cfg
                && total > cfg.index.max_watches as u64
            {
                fix.push_str(&format!(
                    "\nalso {}",
                    cap_advice(total, cfg.index.max_watches)
                ));
            }
            Check::warn(
                id,
                title,
                format!(
                    "{lead}: the {total} folders don't fit under the kernel's limit of {limit}; \
                     {rescans}"
                ),
                fix,
            )
        }
        WatchCause::Unknown => Check::warn(
            id,
            title,
            format!(
                "{lead}, but not because of the kernel limit ({limit}) or the agent's \
                 `max_watches` cap: more likely network mounts or file systems that can't be \
                 watched (folders this user may not read don't count here); {rescans}"
            ),
            "see the index messages under \"Running agent\" above and the agent's log for the \
             folders affected; check that network mounts and the like are expected to be \
             rescanned rather than watched",
        ),
    }
}

/// `full_disk_access` (macOS).
pub(super) fn full_disk_access(opts: &DoctorOptions, st: Option<&AgentStatus>) -> Check {
    let (id, title) = FULL_DISK_ACCESS;
    if opts.env.os != "macos" {
        return Check::skip(id, title, "skipped: only applies to macOS");
    }
    let agent = st.and_then(|s| s.full_disk_access);
    let here = opts
        .env
        .home
        .as_deref()
        .and_then(status::probe_full_disk_access);
    let launcher = match read_launch_scheme(opts) {
        Some(Some(LaunchScheme::Launcher { launcher, .. })) => Some(launcher),
        _ => None,
    };
    fda_verdict(opts, agent, here, launcher.as_deref())
}

/// The Full Disk Access verdict from what the running agent recorded and what
/// this process can read. `launcher` is the launcher the LaunchAgent runs, when
/// it uses one: the grant belongs to it, so the fix names it, not this binary.
fn fda_verdict(
    opts: &DoctorOptions,
    agent: Option<bool>,
    here: Option<bool>,
    launcher: Option<&str>,
) -> Check {
    let (id, title) = FULL_DISK_ACCESS;
    let exe = match launcher {
        Some(l) => l.to_string(),
        None => opts
            .env
            .current_exe
            .as_ref()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<path of the keepnet-agent binary>".into()),
    };
    let which = if launcher.is_some() {
        "\nthe grant belongs to the launcher (not the agent binary), so it survives agent upgrades"
    } else {
        ""
    };
    let fix = format!(
        "System Settings > Privacy & Security > Full Disk Access > \"+\" > press Cmd+Shift+G and \
         paste {exe} > Open > switch it on{which}\n\
         the running agent notices the grant within about a minute and then indexes the \
         protected folders: no restart needed. To pick it up at once: \
         launchctl kickstart -k gui/$(id -u)/keepnet.agent"
    );
    match (agent, here) {
        (Some(false), _) => Check::fail(
            id,
            title,
            "the running agent has no Full Disk Access: it skips protected folders (Desktop, \
             Documents, Downloads, iCloud Drive, other apps' data, network volumes) without \
             asking, so they aren't indexed, and browsing one answers with a request to grant \
             Full Disk Access",
            fix,
        ),
        (Some(true), _) => Check::ok(id, title, "the running agent has Full Disk Access"),
        (None, Some(true)) => Check::ok(
            id,
            title,
            "this process has Full Disk Access (the agent's own access is only known once it \
             is running; a doctor run from Terminal reflects Terminal's access)",
        ),
        (None, Some(false)) => Check::warn(
            id,
            title,
            "this process has no Full Disk Access (doctor run from Terminal reflects Terminal's \
             access, not the LaunchAgent's; the running agent hasn't reported its own yet)",
            fix,
        ),
        (None, None) => Check::skip(
            id,
            title,
            "skipped: can't tell on this machine (the agent records it once it is running)",
        ),
    }
}

/// Where the LaunchAgent plist is.
fn launch_agent_plist(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", crate::install::LAUNCH_AGENT_LABEL))
}

/// What the LaunchAgent plist runs: `None` when there is no plist, `Some(None)`
/// when it doesn't look like one `keepnet-agent install` wrote.
fn read_launch_scheme(opts: &DoctorOptions) -> Option<Option<LaunchScheme>> {
    let home = opts.env.home.as_deref()?;
    let text = (opts.env.read_text)(&launch_agent_plist(home))?;
    Some(
        crate::launcher::plist_program_arguments(&text)
            .and_then(|args| crate::launcher::parse_scheme(&args)),
    )
}

/// Whether two paths name the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// `fda_holder` (macOS): which program holds the Full Disk Access grant, and
/// that it is the one the running agent runs under.
pub(super) fn fda_holder(opts: &DoctorOptions, st: Option<&AgentStatus>) -> Check {
    let (id, title) = FDA_HOLDER;
    if opts.env.os != "macos" {
        return Check::skip(id, title, "skipped: only applies to macOS");
    }
    let Some(scheme) = read_launch_scheme(opts) else {
        return Check::skip(id, title, "skipped: no LaunchAgent installed");
    };
    let install = "keepnet-agent install";
    let (launcher, agent) = match scheme {
        None => {
            return Check::warn(
                id,
                title,
                "the LaunchAgent's command line isn't one `keepnet-agent install` writes, so \
                 doctor can't tell which program holds Full Disk Access",
                install,
            );
        }
        Some(LaunchScheme::Direct { agent, .. }) => {
            return Check::warn(
                id,
                title,
                format!(
                    "the LaunchAgent runs {agent} directly, so Full Disk Access is tied to that \
                     file and is lost at every upgrade"
                ),
                format!(
                    "run `{install}` to move to the launcher, then grant Full Disk Access once \
                     to the launcher (`keepnet-agent doctor` shows its path)"
                ),
            );
        }
        Some(LaunchScheme::Launcher {
            launcher, agent, ..
        }) => (launcher, agent),
    };
    let launcher_path = Path::new(&launcher);
    let Some(have) = (opts.env.launcher_version)(launcher_path) else {
        return Check::fail(
            id,
            title,
            format!(
                "the launcher {launcher} (which the LaunchAgent runs, and which holds Full Disk \
                 Access) is missing or doesn't answer; the agent {agent} can't start without it"
            ),
            install,
        );
    };

    // Is the running agent under the launcher?
    let running = st.filter(|s| {
        s.state != ConnState::Stopped
            && opts.env.now_ms - s.updated_ms <= status::STALE_AFTER.as_millis() as i64
    });
    let holder = running.and_then(|s| {
        let responsible = (opts.env.responsible_pid)(s.pid)?;
        let path = (opts.env.pid_path)(responsible)?;
        Some((s.pid, responsible, path))
    });
    let under = holder
        .as_ref()
        .map(|(_, _, path)| same_file(path, launcher_path));
    let not_under_note = holder
        .as_ref()
        .filter(|_| under == Some(false))
        .map(|(pid, _, path)| {
            format!(
                "the running agent (pid {pid}) isn't under the launcher: macOS holds {} \
                 responsible for it, so Full Disk Access granted to the launcher doesn't \
                 reach it",
                path.display()
            )
        });

    let want = crate::launcher::LAUNCHER_VERSION;
    if have < want {
        let mut detail = format!(
            "this agent ships launcher version {want}, the installed one is {have}: the next \
             `keepnet-agent install` or `upgrade` replaces it, and Full Disk Access must then \
             be granted again to {launcher}"
        );
        if let Some(note) = not_under_note {
            detail.push_str(&format!("; also, {note}"));
        }
        return Check::warn(
            id,
            title,
            detail,
            format!(
                "nothing is needed now; after the launcher is replaced, add {launcher} under \
                 System Settings > Privacy & Security > Full Disk Access (the old entry can be \
                 removed)"
            ),
        );
    }
    if let Some(note) = not_under_note {
        return Check::warn(
            id,
            title,
            note,
            "restart it under the launcher: launchctl kickstart -k gui/$(id -u)/keepnet.agent",
        );
    }
    match holder {
        Some((pid, responsible, _)) => Check::ok(
            id,
            title,
            format!(
                "the running agent (pid {pid}) runs under the launcher (pid {responsible}), \
                 which holds the grant: {launcher}"
            ),
        ),
        // The agent runs but macOS (or the process table) wouldn't say who is
        // responsible for it, so "the launcher holds the grant" would be a
        // guess about the very thing this check exists to verify.
        None if running.is_some() => Check::warn(
            id,
            title,
            format!(
                "couldn't verify which process holds the running agent's Full Disk Access \
                 grant: macOS didn't say which program it holds responsible for the agent. The \
                 LaunchAgent runs the agent under the launcher ({launcher}), which should hold \
                 the grant"
            ),
            "restart it under the launcher so the grant applies, then run doctor again: \
             launchctl kickstart -k gui/$(id -u)/keepnet.agent",
        ),
        None => Check::ok(
            id,
            title,
            format!(
                "the LaunchAgent runs the agent under the launcher, which holds the grant: \
                 {launcher} (the agent isn't running, so its parentage couldn't be checked)"
            ),
        ),
    }
}

/// Runs a read-only query and returns what it printed. Err: why it couldn't
/// be asked, or that it printed nothing (with the first line of its error).
fn query(program: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run {program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !stdout.is_empty() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let why = stderr.lines().next().unwrap_or("").trim();
    Err(if why.is_empty() {
        format!("{program} printed nothing")
    } else {
        why.to_string()
    })
}

/// Whether a command succeeds.
fn succeeds(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Asks the system how the agent starts by itself (read-only).
fn probe_startup(opts: &DoctorOptions) -> Option<StartupFacts> {
    match opts.env.os {
        "windows" => {
            let mut found = Vec::new();
            if succeeds("schtasks", &["/Query", "/TN", "Keepnet Agent"]) {
                found.push("scheduled task".to_string());
            }
            if succeeds("sc.exe", &["query", "keepnet-agent"]) {
                found.push("service".to_string());
            }
            Some(StartupFacts::Windows(found))
        }
        "linux" => Some(StartupFacts::Systemd(probe_systemd(opts))),
        "macos" => Some(StartupFacts::Launchd(probe_launchd(opts))),
        _ => None,
    }
}

/// Where a Linux user's config folder is: `XDG_CONFIG_HOME` when it is an
/// absolute path, else `~/.config`.
fn user_config_dir(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|h| h.join(".config")))
}

fn probe_systemd(opts: &DoctorOptions) -> SystemdFacts {
    if !Path::new("/run/systemd/system").is_dir() {
        return SystemdFacts {
            no_systemd: true,
            ..SystemdFacts::default()
        };
    }
    let unit = crate::install::UNIT_NAME;
    let system_unit = Path::new("/etc/systemd/system").join(unit).exists();
    let user_unit = user_config_dir(opts.env.home.as_deref())
        .is_some_and(|d| d.join("systemd").join("user").join(unit).exists());
    let state = (system_unit || user_unit).then(|| {
        let scope: &[&str] = if system_unit { &[] } else { &["--user"] };
        let ask = |verb: &str| {
            let mut args: Vec<&str> = scope.to_vec();
            args.extend([verb, unit]);
            query("systemctl", &args)
        };
        let enabled = ask("is-enabled")?;
        let active = ask("is-active")?;
        Ok(UnitState {
            enabled: first_word(&enabled),
            active: first_word(&active),
        })
    });
    let linger = (!system_unit && user_unit)
        .then(|| {
            opts.env
                .user_name
                .as_deref()
                .map(|u| Path::new("/var/lib/systemd/linger").join(u).exists())
        })
        .flatten();
    SystemdFacts {
        system_unit,
        user_unit,
        state,
        linger,
        no_systemd: false,
    }
}

fn first_word(text: &str) -> String {
    text.split_whitespace().next().unwrap_or("").to_string()
}

/// Whose `gui/<uid>` launchd domain holds the agent's LaunchAgent: the user who
/// ran `sudo` when this runs as root under sudo (root has no login session of
/// its own), else the owner of the home folder, else the effective user.
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn launchd_uid(euid: u32, sudo_uid: Option<u32>, home_owner: Option<u32>) -> u32 {
    match sudo_uid {
        Some(uid) if euid == 0 => uid,
        _ => home_owner.unwrap_or(euid),
    }
}

/// [`launchd_uid`] for the real process; `None` where there are no user IDs.
pub(super) fn detect_launchd_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let sudo_uid = std::env::var("SUDO_UID").ok().and_then(|v| v.parse().ok());
        let home_owner = crate::sysuser::home_dir()
            .and_then(|h| std::fs::metadata(h).ok())
            .map(|m| m.uid());
        Some(launchd_uid(crate::sysuser::euid(), sudo_uid, home_owner))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn probe_launchd(opts: &DoctorOptions) -> LaunchdFacts {
    let label = crate::install::LAUNCH_AGENT_LABEL;
    let plist_exists = opts
        .env
        .home
        .as_deref()
        .is_some_and(|h| launch_agent_plist(h).exists());
    #[cfg(unix)]
    let uid = opts.env.launchd_uid.unwrap_or_else(crate::sysuser::euid);
    #[cfg(not(unix))]
    let uid = opts.env.launchd_uid.unwrap_or(0);
    let domain = format!("gui/{uid}");
    LaunchdFacts {
        plist_exists,
        print: query("launchctl", &["print", &format!("{domain}/{label}")]).ok(),
        print_disabled: query("launchctl", &["print-disabled", &domain]).ok(),
    }
}

/// `startup`: the agent starts by itself after a restart or sign-in, on every
/// OS: the Windows scheduled task or service, the systemd unit, the LaunchAgent.
pub(super) fn startup(opts: &DoctorOptions) -> Check {
    let (id, title) = STARTUP;
    if opts.env.in_container {
        return Check::skip(
            id,
            title,
            "skipped: containers start through their runtime's restart policy",
        );
    }
    let Some(facts) = opts.env.startup.clone().or_else(|| probe_startup(opts)) else {
        return Check::skip(id, title, "skipped: not supported on this OS");
    };
    match (opts.env.os, facts) {
        ("windows", StartupFacts::Windows(found)) => windows_startup_verdict(&found),
        ("linux", StartupFacts::Systemd(f)) => systemd_startup_verdict(opts, &f),
        ("macos", StartupFacts::Launchd(f)) => launchd_startup_verdict(&f),
        _ => Check::skip(id, title, "skipped: no startup facts for this OS"),
    }
}

fn windows_startup_verdict(found: &[String]) -> Check {
    let (id, title) = STARTUP;
    if found.is_empty() {
        return Check::warn(
            id,
            title,
            "neither the \"Keepnet Agent\" scheduled task nor the keepnet-agent service is \
             installed: the agent won't start after a restart or sign-in",
            "keepnet-agent install",
        );
    }
    Check::ok(
        id,
        title,
        format!("installed as a {}", found.join(" and a ")),
    )
}

fn systemd_startup_verdict(opts: &DoctorOptions, f: &SystemdFacts) -> Check {
    let (id, title) = STARTUP;
    let unit = crate::install::UNIT_NAME;
    let user_scope = !f.system_unit;
    if f.no_systemd {
        // `keepnet-agent install` writes a systemd unit, so it couldn't fix
        // anything here and a warning would be noise.
        return Check::skip(id, title, "skipped: this system doesn't run systemd");
    }
    if !f.system_unit && !f.user_unit {
        return Check::warn(
            id,
            title,
            format!(
                "the agent isn't installed as a service (no {unit} in /etc/systemd/system or in \
                 the user's systemd folder): it won't start after a restart or log in"
            ),
            "keepnet-agent install",
        );
    }
    let (kind, ctl, sudo, journal) = if user_scope {
        (
            "user unit",
            "systemctl --user",
            "",
            "journalctl --user -u keepnet-agent -e",
        )
    } else {
        (
            "system unit",
            "systemctl",
            "sudo ",
            "journalctl -u keepnet-agent -e",
        )
    };
    let state = match &f.state {
        Some(Ok(state)) => state,
        Some(Err(why)) => {
            let fix = if user_scope {
                "run doctor as the agent's user in a login session: `systemctl --user` needs that \
                 user's session bus, which isn't there under sudo, su or a bare ssh command"
                    .to_string()
            } else {
                "check it yourself: systemctl status keepnet-agent".to_string()
            };
            return Check::warn(
                id,
                title,
                format!("couldn't ask systemd about the {kind} ({unit}): {why}"),
                fix,
            );
        }
        None => {
            return Check::warn(
                id,
                title,
                format!("couldn't ask systemd about the {kind} ({unit})"),
                "check it yourself: systemctl status keepnet-agent",
            );
        }
    };
    let when = if user_scope {
        "after a restart or log in"
    } else {
        "after a restart"
    };
    // Only these come back after a reboot. `enabled-runtime` (enabled in
    // /run) doesn't; `static`, `linked` and the like have no [Install] link
    // that starts the unit by itself.
    let enabled = matches!(
        state.enabled.as_str(),
        "enabled" | "alias" | "indirect" | "generated"
    );
    let active = matches!(state.active.as_str(), "active" | "reloading");
    if !enabled {
        let enable = format!("{sudo}{ctl} enable --now keepnet-agent");
        let fix = if state.enabled == "masked" {
            format!("{sudo}{ctl} unmask keepnet-agent\n{enable}")
        } else {
            enable
        };
        let why = if state.enabled == "enabled-runtime" {
            "enabled-runtime (only until the next reboot)".to_string()
        } else {
            state.enabled.clone()
        };
        return Check::warn(
            id,
            title,
            format!(
                "the {kind} ({unit}) is {why} and {}: the agent won't start {when}",
                state.active
            ),
            fix,
        );
    }
    if !active {
        return Check::warn(
            id,
            title,
            format!(
                "the {kind} ({unit}) is enabled but {}: the agent isn't running",
                state.active
            ),
            format!("{sudo}{ctl} restart keepnet-agent\nwhy it stopped: {journal}"),
        );
    }
    if user_scope && f.linger == Some(false) {
        let who = opts.env.user_name.as_deref().unwrap_or("<user>");
        return Check::warn(
            id,
            title,
            format!(
                "the {kind} ({unit}) is enabled and running, but lingering is off for {who}: the \
                 agent stops when you log out and doesn't start at boot until you log in"
            ),
            format!("sudo loginctl enable-linger {who}"),
        );
    }
    Check::ok(id, title, format!("{kind} enabled and running ({unit})"))
}

/// The value after `key = ` in a `launchctl print` line.
fn launchctl_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        l.trim()
            .strip_prefix(key)
            .and_then(|r| r.trim_start().strip_prefix('='))
            .map(str::trim)
    })
}

/// Whether `launchctl print-disabled` lists the agent as disabled: `"label" =>
/// disabled` (macOS 13 and later) or `=> true` (older).
fn launchd_disabled(print_disabled: &str) -> bool {
    let quoted = format!("\"{}\"", crate::install::LAUNCH_AGENT_LABEL);
    print_disabled.lines().any(|l| {
        let l = l.trim();
        l.starts_with(&quoted)
            && l.split_once("=>")
                .is_some_and(|(_, v)| matches!(v.trim().trim_end_matches(';'), "disabled" | "true"))
    })
}

fn launchd_startup_verdict(f: &LaunchdFacts) -> Check {
    let (id, title) = STARTUP;
    let label = crate::install::LAUNCH_AGENT_LABEL;
    let plist = format!("~/Library/LaunchAgents/{label}.plist");
    if !f.plist_exists {
        return Check::warn(
            id,
            title,
            format!("the LaunchAgent isn't installed (no {plist}): the agent won't start at login"),
            "keepnet-agent install",
        );
    }
    let bootstrap = format!("launchctl bootstrap gui/$(id -u) {plist}");
    if f.print_disabled.as_deref().is_some_and(launchd_disabled) {
        return Check::warn(
            id,
            title,
            format!("the LaunchAgent ({label}) is disabled in launchd: it won't load at login"),
            format!(
                "launchctl enable gui/$(id -u)/{label}\n\
                 then load it: {bootstrap} (or `keepnet-agent install`)"
            ),
        );
    }
    let Some(print) = &f.print else {
        return Check::warn(
            id,
            title,
            format!("the LaunchAgent ({label}) is installed but not loaded: it isn't running"),
            format!("{bootstrap}\nor run `keepnet-agent install`"),
        );
    };
    let pid = launchctl_value(print, "pid").and_then(|p| p.parse::<u32>().ok());
    let running = launchctl_value(print, "state") == Some("running") || pid.is_some();
    if !running {
        let state = launchctl_value(print, "state").unwrap_or("unknown");
        return Check::warn(
            id,
            title,
            format!("the LaunchAgent ({label}) is loaded but not running (state: {state})"),
            format!(
                "see why it stopped: ~/Library/Logs/keepnet-agent.log\n\
                 then start it: launchctl kickstart -k gui/$(id -u)/{label}"
            ),
        );
    }
    Check::ok(
        id,
        title,
        match pid {
            Some(pid) => format!("LaunchAgent {label} loaded and running (pid {pid})"),
            None => format!("LaunchAgent {label} loaded and running"),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::{DoctorEnv, Status};
    use std::time::Duration;

    fn macos() -> DoctorOptions {
        let mut env = DoctorEnv::detect();
        env.os = "macos";
        DoctorOptions {
            config_path: "/x/keepnet/agent.toml".into(),
            timeout: Duration::from_secs(1),
            env,
        }
    }

    #[test]
    fn launchd_domain_follows_sudo_then_the_home_owner() {
        // sudo: root's own domain has no login session.
        assert_eq!(launchd_uid(0, Some(501), Some(0)), 501);
        // Not root: SUDO_UID is a stale leftover, the home owner wins.
        assert_eq!(launchd_uid(502, Some(501), Some(502)), 502);
        assert_eq!(launchd_uid(0, None, Some(501)), 501);
        assert_eq!(launchd_uid(0, None, None), 0);
        assert_eq!(launchd_uid(502, None, None), 502);
    }

    #[test]
    fn full_disk_access_without_the_agents_own_record_follows_this_process() {
        let opts = macos();
        let denied = fda_verdict(&opts, None, Some(false), None);
        assert_eq!(denied.status, Status::Warn, "{denied:?}");
        assert!(denied.detail.contains("Terminal"), "{}", denied.detail);
        assert!(
            denied
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("Full Disk Access"))
        );

        let allowed = fda_verdict(&opts, None, Some(true), None);
        assert_eq!(allowed.status, Status::Ok, "{allowed:?}");
        assert!(allowed.detail.contains("Terminal"), "{}", allowed.detail);

        let fix = denied.fix.as_deref().unwrap();
        assert!(fix.contains("no restart needed"), "{fix}");
        assert!(!fix.contains("then restart"), "{fix}");

        assert_eq!(fda_verdict(&opts, None, None, None).status, Status::Skip);
        // What the agent recorded wins over this process.
        assert_eq!(
            fda_verdict(&opts, Some(false), Some(true), None).status,
            Status::Fail
        );
        assert_eq!(
            fda_verdict(&opts, Some(true), Some(false), None).status,
            Status::Ok
        );
    }
}
