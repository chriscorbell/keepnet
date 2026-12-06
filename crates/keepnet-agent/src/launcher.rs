//! macOS: the launcher that holds the Full Disk Access grant.
//!
//! The binary is ad-hoc signed, so macOS (TCC) ties a Full Disk Access grant
//! to the exact file contents, and replacing the agent binary on an upgrade
//! would lose it. So the LaunchAgent runs a launcher instead: a copy of the
//! agent binary, made once by `install` at [`launcher_path`], that runs the
//! real agent as its child with `keepnet-agent-launcher launch --agent <agent>
//! -- run --config <config>`. TCC holds the process launchd started (the
//! launcher) responsible for what its children do, so the grant belongs to
//! the launcher and survives agent upgrades. `install` replaces the launcher
//! only when [`LAUNCHER_VERSION`] changes, and then the grant has to be given
//! again (`install` and `doctor` say so).
//!
//! The launcher's command line (`launch --agent <path> -- <args>...` and
//! `launcher-version`) is a contract: an old launcher keeps running new
//! agents, so it must never change incompatibly.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The launcher's own version. Bump it only when the launcher's behavior must
/// change: every bump replaces the launcher on the next `install`, and the
/// owner has to grant Full Disk Access again.
pub const LAUNCHER_VERSION: u32 = 1;

/// The launcher's file name (what System Settings shows in the Full Disk
/// Access list).
pub const LAUNCHER_FILE: &str = "keepnet-agent-launcher";

/// Where `install` puts the launcher:
/// `~/Library/Application Support/keepnet/keepnet-agent-launcher`.
pub fn launcher_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("keepnet")
        .join(LAUNCHER_FILE)
}

/// How long `<launcher> launcher-version` may take before it counts as not
/// answering. Generous on purpose: the first start of a freshly written binary
/// can wait for macOS to check it, and a `None` here makes `install` replace
/// the launcher and so loses the Full Disk Access grant.
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);

/// The version of the launcher at `path`, asked with `<path>
/// launcher-version` (time-limited). `None` when the file is missing, isn't a
/// launcher, or doesn't answer. A spawn that fails because the file is busy
/// ("text file busy") or the system is out of processes is tried once more.
pub fn installed_launcher_version(path: &Path) -> Option<u32> {
    // Nothing to ask when there is no file; don't even try to spawn.
    std::fs::metadata(path).ok()?;
    let spawn = || {
        Command::new(path)
            .arg("launcher-version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    };
    let mut child = match spawn() {
        Ok(child) => child,
        Err(e) if is_transient_spawn_error(&e) => {
            std::thread::sleep(Duration::from_millis(500));
            spawn().ok()?
        }
        Err(_) => return None,
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < VERSION_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    out.trim().parse().ok()
}

/// Errors a retry cures: the file is still open for writing somewhere
/// (`ETXTBSY`) or there are no processes to spare (`EAGAIN`).
fn is_transient_spawn_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::ExecutableFileBusy | std::io::ErrorKind::WouldBlock
    )
}

/// The `launch` subcommand: runs `agent` with `args` as a child process (never
/// `exec`: the launcher must stay the process TCC holds responsible), passes
/// SIGTERM, SIGINT and SIGHUP on to it, and returns its exit code (128 +
/// signal number when a signal ended it).
///
/// The launcher opens nothing itself: it only spawns the agent, so it never
/// touches a place macOS protects.
#[cfg(unix)]
pub fn launch(agent: &Path, args: &[OsString]) -> anyhow::Result<i32> {
    use std::os::unix::process::ExitStatusExt;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// How long to wait after failing to start the agent, so launchd's
    /// `KeepAlive` doesn't restart the launcher in a tight loop.
    const FAILED_START_PAUSE: Duration = Duration::from_secs(5);

    /// The child's pid once it is known (0 before).
    static CHILD: AtomicI32 = AtomicI32::new(0);
    /// The last signal caught, kept so a signal that arrives before the child
    /// exists is passed on as soon as it does.
    static CAUGHT: AtomicI32 = AtomicI32::new(0);

    /// Async-signal-safe: atomics and `kill` only.
    extern "C" fn forward(sig: libc::c_int) {
        CAUGHT.store(sig, Ordering::SeqCst);
        let pid = CHILD.load(Ordering::SeqCst);
        if pid > 0 {
            // SAFETY: kill has no preconditions; a stale pid only gets ESRCH.
            unsafe { libc::kill(pid, sig) };
        }
    }

    // Handlers first, so a signal during startup is never lost to the default
    // action (which would end the launcher and orphan the agent).
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: `sa` is fully initialized before sigaction reads it, and
        // `forward` is async-signal-safe.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = forward as extern "C" fn(libc::c_int) as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }

    let mut child = match Command::new(agent).args(args).spawn() {
        Ok(child) => child,
        Err(e) => {
            let msg = format!(
                "cannot start the Keepnet agent at {}: {e}. Run `keepnet-agent install` \
                 again, or put the agent binary back at that path.",
                agent.display()
            );
            eprintln!("error: {msg}");
            // launchd restarts a program that exits; don't let that spin. Sleep
            // in slices, so a stop signal still ends the launcher at once.
            let until = Instant::now() + FAILED_START_PAUSE;
            while Instant::now() < until && CAUGHT.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            anyhow::bail!("{msg}");
        }
    };
    CHILD.store(child.id() as libc::pid_t, Ordering::SeqCst);
    // A signal that came in before the pid was stored.
    let early = CAUGHT.load(Ordering::SeqCst);
    if early != 0 {
        // SAFETY: as above.
        unsafe { libc::kill(child.id() as libc::pid_t, early) };
    }
    let waited = child.wait();
    // Reaped: the pid may be reused from here on, so a late signal must not
    // be forwarded to it.
    CHILD.store(0, Ordering::SeqCst);
    let status = waited?;
    Ok(match (status.code(), status.signal()) {
        (Some(code), _) => code,
        (None, Some(sig)) => 128 + sig,
        (None, None) => 1,
    })
}

/// The launcher exists for macOS; elsewhere `launch` only explains that.
#[cfg(not(unix))]
pub fn launch(agent: &Path, args: &[OsString]) -> anyhow::Result<i32> {
    let _ = (agent, args);
    anyhow::bail!("the launcher is macOS-only")
}

/// macOS: the pid of the process TCC holds responsible for `pid` (for an agent
/// under the launcher, the launcher's pid). `None` elsewhere or when unknown.
#[cfg(target_os = "macos")]
pub fn responsible_pid(pid: u32) -> Option<u32> {
    use std::ffi::CString;
    let name = CString::new("responsibility_get_pid_responsible_for_pid").ok()?;
    // SAFETY: dlsym with a valid C string; RTLD_DEFAULT searches every loaded
    // image. The function is private libSystem API, so it is looked up at
    // run time and never linked: a macOS without it gives None.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: the symbol has the signature `pid_t f(pid_t)`.
    let f: extern "C" fn(libc::pid_t) -> libc::pid_t = unsafe { std::mem::transmute(sym) };
    let responsible = f(libc::pid_t::try_from(pid).ok()?);
    u32::try_from(responsible).ok().filter(|p| *p > 0)
}

#[cfg(not(target_os = "macos"))]
pub fn responsible_pid(pid: u32) -> Option<u32> {
    let _ = pid;
    None
}

/// macOS: the executable path of process `pid`. `None` elsewhere or when
/// unknown.
#[cfg(target_os = "macos")]
pub fn pid_path(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for the size passed.
    let n = unsafe {
        libc::proc_pidpath(
            libc::c_int::try_from(pid).ok()?,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(PathBuf::from(OsString::from_vec(buf)))
}

#[cfg(not(target_os = "macos"))]
pub fn pid_path(pid: u32) -> Option<PathBuf> {
    let _ = pid;
    None
}

/// What a LaunchAgent plist's `ProgramArguments` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchScheme {
    /// `<launcher> launch --agent <agent> -- run --config <config>`.
    Launcher {
        launcher: String,
        agent: String,
        config: Option<String>,
    },
    /// The agent directly (installs from before the launcher):
    /// `<agent> run --config <config>`.
    Direct {
        agent: String,
        config: Option<String>,
    },
}

impl LaunchScheme {
    pub fn agent(&self) -> &str {
        match self {
            LaunchScheme::Launcher { agent, .. } | LaunchScheme::Direct { agent, .. } => agent,
        }
    }

    pub fn config(&self) -> Option<&str> {
        match self {
            LaunchScheme::Launcher { config, .. } | LaunchScheme::Direct { config, .. } => {
                config.as_deref()
            }
        }
    }
}

/// The `ProgramArguments` strings of a LaunchAgent plist (XML entities
/// decoded). `None` when the plist has none.
pub fn plist_program_arguments(plist: &str) -> Option<Vec<String>> {
    let start = plist.find("<key>ProgramArguments</key>")?;
    let rest = &plist[start..];
    let open = rest.find("<array>")?;
    let close = rest[open..].find("</array>")? + open;
    let body = &rest[open + "<array>".len()..close];
    let mut out = Vec::new();
    let mut s = body;
    while let Some(i) = s.find("<string>") {
        let after = &s[i + "<string>".len()..];
        let end = after.find("</string>")?;
        out.push(xml_unescape(&after[..end]));
        s = &after[end + "</string>".len()..];
    }
    Some(out)
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Which scheme `ProgramArguments` follows. `None` when it is neither.
pub fn parse_scheme(args: &[String]) -> Option<LaunchScheme> {
    let config_after = |rest: &[String]| {
        rest.iter()
            .position(|a| a == "--config")
            .and_then(|i| rest.get(i + 1).cloned())
    };
    match args {
        [launcher, launch, flag, agent, dashes, rest @ ..]
            if launch == "launch" && flag == "--agent" && dashes == "--" =>
        {
            Some(LaunchScheme::Launcher {
                launcher: launcher.clone(),
                agent: agent.clone(),
                config: config_after(rest),
            })
        }
        [agent, run, rest @ ..] if run == "run" => Some(LaunchScheme::Direct {
            agent: agent.clone(),
            config: config_after(rest),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes_from_plists() {
        let launcher = r#"<plist><dict><key>Label</key><string>keepnet.agent</string>
<key>ProgramArguments</key>
<array>
        <string>/Users/a/Library/Application Support/keepnet/keepnet-agent-launcher</string>
        <string>launch</string>
        <string>--agent</string>
        <string>/Users/a/.local/bin/keepnet-agent</string>
        <string>--</string>
        <string>run</string>
        <string>--config</string>
        <string>/Users/a/R&amp;D/agent.toml</string>
</array></dict></plist>"#;
        let args = plist_program_arguments(launcher).unwrap();
        assert_eq!(args.len(), 8);
        assert_eq!(
            parse_scheme(&args),
            Some(LaunchScheme::Launcher {
                launcher: "/Users/a/Library/Application Support/keepnet/keepnet-agent-launcher"
                    .into(),
                agent: "/Users/a/.local/bin/keepnet-agent".into(),
                config: Some("/Users/a/R&D/agent.toml".into()),
            })
        );
        let direct = r#"<key>ProgramArguments</key><array><string>/b/keepnet-agent</string>
<string>run</string><string>--config</string><string>/c.toml</string></array>"#;
        let args = plist_program_arguments(direct).unwrap();
        let scheme = parse_scheme(&args).unwrap();
        assert_eq!(scheme.agent(), "/b/keepnet-agent");
        assert_eq!(scheme.config(), Some("/c.toml"));
        assert_eq!(plist_program_arguments("<plist/>"), None);
        assert_eq!(parse_scheme(&["x".into()]), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_is_its_own_responsible_process_here() {
        let me = std::process::id();
        assert!(responsible_pid(me).is_some());
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert_eq!(pid_path(me).unwrap().canonicalize().unwrap(), exe);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn responsibility_is_a_macos_idea() {
        assert_eq!(responsible_pid(std::process::id()), None);
        assert_eq!(pid_path(std::process::id()), None);
    }

    #[test]
    fn a_missing_launcher_has_no_version() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(installed_launcher_version(&dir.path().join("nope")), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_version_comes_from_the_launcher_itself() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        assert_eq!(installed_launcher_version(&script("v3", "echo 3")), Some(3));
        assert_eq!(installed_launcher_version(&script("junk", "echo hi")), None);
        assert_eq!(
            installed_launcher_version(&script("fails", "echo 2; exit 1")),
            None
        );
    }
}
