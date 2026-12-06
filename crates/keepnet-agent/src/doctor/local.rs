//! The checks that look only at this machine: config, permissions, user,
//! read-only paths, the running agent, watch limits, Full Disk Access and
//! start-at-login.

use super::{
    AGENT_STATUS, CONFIG, CONFIG_PERMISSIONS, Check, DoctorOptions, FULL_DISK_ACCESS, INOTIFY,
    LoadedConfig, NEW_TOKEN, READ_ONLY_PATHS, USER, WINDOWS_STARTUP, join_command, quote_path,
};
use crate::config::AgentConfig;
use crate::status::{self, AgentStatus, ConnState, Health};
use std::path::Path;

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

/// `config_permissions`: the config (it holds the credential) and its folder are private.
pub(super) fn config_permissions(opts: &DoctorOptions) -> Check {
    let (id, title) = CONFIG_PERMISSIONS;
    let path = &opts.config_path;
    if is_missing(path) {
        return Check::skip(id, title, "skipped: there is no config file");
    }
    let mut targets = vec![path.clone()];
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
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
        "only this user can read the config and its folder",
    )
}

/// `user`: an elevated agent gives the hub's operator the whole machine.
pub(super) fn user(opts: &DoctorOptions) -> Check {
    let (id, title) = USER;
    let name = opts.env.user_name.as_deref();
    if opts.env.is_elevated {
        let who = name.unwrap_or("an administrator");
        let fix = if opts.env.os == "windows" {
            "run the agent as an ordinary user: run `keepnet-agent install` from a normal \
             (non-elevated) terminal"
        } else {
            "run the agent as an ordinary user: run `keepnet-agent install` as that user, or \
             `sudo keepnet-agent install --system --user <name>` for a system-wide service"
        };
        return Check::warn(
            id,
            title,
            format!(
                "{who} with administrator rights: this works, but whoever controls the hub can \
                 then read and write everything on this machine"
            ),
            fix,
        );
    }
    Check::ok(
        id,
        title,
        match name {
            Some(n) => format!("{n}, an ordinary user"),
            None => "an ordinary user".to_string(),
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
            let fix = if fresh {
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

/// The smallest power of two that is at least 1.25 x `needed`, and at least
/// 524288.
fn suggested_watches(needed: u64) -> u64 {
    let wanted = (needed as f64 * 1.25).ceil() as u64;
    wanted.max(1).next_power_of_two().max(524_288)
}

/// `inotify` (Linux): enough watches for the folders the index needs.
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
    let needed = st
        .and_then(|s| s.index.as_ref())
        .map(|i| {
            (
                i.watched_dirs,
                i.unwatched_dirs,
                i.watched_dirs + i.unwatched_dirs,
            )
        })
        .filter(|&(_, _, total)| total > 0);

    let detail = match needed {
        Some((watched, unwatched, total)) => {
            if unwatched > 0 {
                format!(
                    "{unwatched} of {total} folders have no live watch (limit {limit}): they \
                     are covered by scheduled rescans, so changes there show up later"
                )
            } else if total.saturating_mul(10) > limit.saturating_mul(9) {
                format!(
                    "{watched} folders are watched, close to the limit of {limit}: new \
                     folders will fall back to scheduled rescans"
                )
            } else {
                return Check::ok(
                    id,
                    title,
                    format!("{watched} folders watched; the limit is {limit}"),
                );
            }
        }
        None if limit >= 65_536 => {
            return Check::ok(
                id,
                title,
                format!("the limit is {limit} (no folder count from the agent yet)"),
            );
        }
        None => format!(
            "the limit is only {limit}: large folder trees will fall back to scheduled \
             rescans (the agent hasn't reported how many folders it needs yet)"
        ),
    };

    let total = needed.map(|n| n.2).unwrap_or(0);
    let n = suggested_watches(total);
    let mut fix = format!(
        "echo fs.inotify.max_user_watches={n} | sudo tee /etc/sysctl.d/90-keepnet.conf && \
         sudo sysctl --system"
    );
    if let Some(cfg) = cfg
        && total > cfg.index.max_watches as u64
    {
        fix.push_str(&format!(
            "\nalso raise `max_watches` under `[index]` in {} (now {}; at least {total} needed)",
            quote_path(opts.env.os, &opts.config_path),
            cfg.index.max_watches
        ));
    }
    if opts.env.in_container {
        fix.push_str(
            "\nin a container this limit belongs to the host: run the command on the host",
        );
    }
    Check::warn(id, title, detail, fix)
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
    let exe = opts
        .env
        .current_exe
        .as_ref()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<path of the keepnet-agent binary>".into());
    let fix = format!(
        "System Settings > Privacy & Security > Full Disk Access > \"+\" > press Cmd+Shift+G and \
         paste {exe} > Open > switch it on\n\
         then restart the agent: launchctl kickstart -k gui/$(id -u)/keepnet.agent"
    );
    match (agent, here) {
        (Some(false), _) => Check::fail(
            id,
            title,
            "the running agent has no Full Disk Access: it can't list or read protected folders \
             (Desktop, Documents, Downloads, other apps' data)",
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

/// Asks Windows which startup mechanisms are installed.
fn probe_windows_startup() -> Vec<String> {
    let succeeds = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let mut found = Vec::new();
    if succeeds("schtasks", &["/Query", "/TN", "Keepnet Agent"]) {
        found.push("scheduled task".to_string());
    }
    if succeeds("sc.exe", &["query", "keepnet-agent"]) {
        found.push("service".to_string());
    }
    found
}

/// `windows_startup` (Windows): the agent starts by itself.
pub(super) fn windows_startup(opts: &DoctorOptions) -> Check {
    let (id, title) = WINDOWS_STARTUP;
    if opts.env.os != "windows" {
        return Check::skip(id, title, "skipped: only applies to Windows");
    }
    let found = opts
        .env
        .windows_startup
        .clone()
        .unwrap_or_else(probe_windows_startup);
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
