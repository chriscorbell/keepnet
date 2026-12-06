//! The macOS launcher (`keepnet-agent launch --agent <agent> -- run ...`)
//! against the real binary: it runs the agent as its child, passes stop
//! signals on, and returns the agent's exit code. It is plain Unix process
//! handling, so it runs on Linux too; the parts that need macOS (the process
//! TCC holds responsible, `launchd`, code signatures) run only there, and
//! the `launchd` one only when CI sets `KEEPNET_TEST_LAUNCHD=1`.
#![cfg(unix)]

mod support;

use keepnet_agent::JoinOptions;
use keepnet_agent::launcher::{LAUNCHER_VERSION, installed_launcher_version};
use keepnet_agent::status::{AgentStatus, ConnState, read_status};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use support::{FakeHub, JOIN_TOKEN, Sandbox, within};

const AGENT: &str = env!("CARGO_BIN_EXE_keepnet-agent");

/// Runs `f` (a spawn or `output()` of a binary this test copied), trying
/// again for up to 3 s while it fails with "text file busy". Another test
/// thread's `fork` can briefly hold the copy's write descriptor, and `exec`
/// refuses a file that is open for writing anywhere.
fn retry_busy<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let started = Instant::now();
    loop {
        match f() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < Duration::from_secs(3) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// `cmd.output()`, tried again while the binary is busy.
fn output(cmd: &mut Command) -> std::process::Output {
    retry_busy(|| cmd.output()).unwrap()
}

/// Starts `cmd` in a process group of its own (so the launcher, the agent
/// under it and any helper shell can be killed together) and tries again while
/// the binary is busy.
fn spawn_group(cmd: &mut Command) -> KillOnDrop {
    cmd.process_group(0);
    KillOnDrop(retry_busy(|| cmd.spawn()).unwrap())
}

/// Kills (and reaps) the process on drop, and everything in its process group
/// (the agent, a `while true` shell), so a failed test leaves nothing behind.
/// Made with [`spawn_group`].
struct KillOnDrop(Child);

impl KillOnDrop {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    /// Waits up to `secs` for the process to exit.
    async fn exit_within(&mut self, secs: u64) -> std::process::ExitStatus {
        within(secs, "the process to exit", async {
            loop {
                if let Some(status) = self.0.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // The group's id is the leader's pid (`process_group(0)`).
        // SAFETY: kill has no preconditions; a group that is gone gets ESRCH.
        unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Kills a process by pid on drop (the agent under a launcher that a failed
/// test never got to stop).
struct KillPidOnDrop(u32);

impl Drop for KillPidOnDrop {
    fn drop(&mut self) {
        // SAFETY: kill has no preconditions.
        unsafe { libc::kill(self.0 as libc::pid_t, libc::SIGKILL) };
    }
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill has no preconditions; signal 0 only checks.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn signal(pid: u32, sig: libc::c_int) {
    // SAFETY: kill has no preconditions.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, sig) }, 0);
}

/// The parent of `pid`, from `ps` (the same on Linux and macOS).
fn parent_of(pid: u32) -> u32 {
    let out = Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("no parent for {pid}: {out:?}"))
}

/// A hub, a joined config, and a copy of the built binary as the agent and as
/// the launcher, as `install` sets them up (two files, one build).
struct Rig {
    hub: FakeHub,
    /// Keeps the temp dir alive (the launchd test also reads its path).
    #[allow(dead_code)]
    sb: Sandbox,
    config: PathBuf,
    agent: PathBuf,
    launcher: PathBuf,
}

impl Rig {
    async fn new() -> Self {
        let hub = FakeHub::start().await;
        let sb = Sandbox::new();
        let config = sb.config_path();
        let opts = JoinOptions {
            allow_insecure_http: true,
            ca_cert: None,
        };
        keepnet_agent::join(&hub.url(), JOIN_TOKEN, &config, opts)
            .await
            .unwrap();
        let bin = sb.dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let agent = bin.join("keepnet-agent");
        let launcher = bin.join("keepnet-agent-launcher");
        std::fs::copy(AGENT, &agent).unwrap();
        std::fs::copy(AGENT, &launcher).unwrap();
        Self {
            hub,
            sb,
            config,
            agent,
            launcher,
        }
    }

    /// `launcher launch --agent <agent> -- run --config <config>`.
    fn spawn_launcher(&self) -> KillOnDrop {
        spawn_group(
            Command::new(&self.launcher)
                .arg("launch")
                .arg("--agent")
                .arg(&self.agent)
                .args(["--", "run", "--config"])
                .arg(&self.config)
                .env("RUST_LOG", "warn")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
    }

    async fn connected(&self) -> AgentStatus {
        within(20, "the agent to connect", async {
            loop {
                if let Some(st) =
                    read_status(&self.config).filter(|s| s.state == ConnState::Connected)
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
    }
}

/// Runs `launcher launch --agent /bin/sh -- <script> <args>` (a shell script
/// as the "agent", so exit codes and signals are exact). The script is passed
/// to `sh` instead of being executed, which avoids "text file busy" races
/// with other test threads (the launcher copy itself is started with a retry).
fn spawn_script(dir: &Path, script: &str, args: &[&Path]) -> KillOnDrop {
    let path = dir.join("agent.sh");
    std::fs::write(&path, script).unwrap();
    let launcher = dir.join("keepnet-agent-launcher");
    if !launcher.exists() {
        std::fs::copy(AGENT, &launcher).unwrap();
    }
    spawn_group(
        Command::new(&launcher)
            .args(["launch", "--agent", "/bin/sh", "--"])
            .arg(&path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
}

fn wait_for_file(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn the_agent_runs_as_the_launchers_child_and_stops_with_it() {
    let rig = Rig::new().await;
    let mut launcher = rig.spawn_launcher();
    let _conn = rig.hub.accept().await;
    let status = rig.connected().await;

    let child = status.pid;
    let _child_guard = KillPidOnDrop(child);
    assert_ne!(
        child,
        launcher.pid(),
        "the launcher must not exec the agent"
    );
    assert_eq!(parent_of(child), launcher.pid());

    // TCC counts the child's file access against the process launchd started,
    // so the responsible process of the child is the one of the launcher.
    #[cfg(target_os = "macos")]
    {
        use keepnet_agent::launcher::{pid_path, responsible_pid};
        let of_launcher = responsible_pid(launcher.pid()).expect("responsible pid of the launcher");
        assert_eq!(responsible_pid(child), Some(of_launcher));
        assert_eq!(
            pid_path(launcher.pid()).unwrap().canonicalize().unwrap(),
            rig.launcher.canonicalize().unwrap()
        );
    }

    // A stop signal for the launcher reaches the agent, which shuts down
    // gracefully; the launcher then exits with the agent's code.
    signal(launcher.pid(), libc::SIGTERM);
    let exit = launcher.exit_within(20).await;
    let code = std::os::unix::process::ExitStatusExt::signal(&exit);
    assert_eq!(code, None, "the launcher was killed by a signal: {exit:?}");
    assert!(
        matches!(exit.code(), Some(0) | Some(143)),
        "unexpected exit {exit:?}"
    );
    assert!(!pid_alive(child), "the agent outlived the launcher");
}

#[test]
fn the_launchers_exit_code_is_the_agents() {
    let dir = tempfile::tempdir().unwrap();
    let mut seven = spawn_script(dir.path(), "exit \"$1\"\n", &[Path::new("7")]);
    let status = wait_for_exit(&mut seven);
    assert_eq!(status.code(), Some(7), "{status:?}");

    // An agent a signal ended: 128 + the signal number.
    let mut killed = spawn_script(dir.path(), "kill -9 $$\n", &[]);
    let status = wait_for_exit(&mut killed);
    assert_eq!(status.code(), Some(128 + 9), "{status:?}");
}

/// `exit_within` without a runtime.
fn wait_for_exit(p: &mut KillOnDrop) -> std::process::ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = p.0.try_wait().unwrap() {
            return status;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no exit in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn sigterm_sigint_and_sighup_reach_the_agent() {
    // The "agent" traps each signal, records which one it got and exits with
    // a code of its own for it.
    const SCRIPT: &str = r#"marker="$1"
trap 'echo TERM > "$marker"; exit 3' TERM
trap 'echo INT > "$marker"; exit 4' INT
trap 'echo HUP > "$marker"; exit 5' HUP
echo ready > "$marker.ready"
while true; do sleep 0.1; done
"#;
    for (sig, name, code) in [
        (libc::SIGTERM, "TERM", 3),
        (libc::SIGINT, "INT", 4),
        (libc::SIGHUP, "HUP", 5),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let mut launcher = spawn_script(dir.path(), SCRIPT, &[&marker]);
        wait_for_file(&dir.path().join("marker.ready"));
        signal(launcher.pid(), sig);
        let status = wait_for_exit(&mut launcher);
        assert_eq!(status.code(), Some(code), "{name}: {status:?}");
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), name);
    }
}

#[test]
fn a_missing_agent_is_reported_and_not_retried_in_a_tight_loop() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = dir.path().join("keepnet-agent-launcher");
    std::fs::copy(AGENT, &launcher).unwrap();
    let missing = dir.path().join("gone").join("keepnet-agent");
    let started = Instant::now();
    let out = output(
        Command::new(&launcher)
            .args(["launch", "--agent"])
            .arg(&missing)
            .args(["--", "run"])
            .stdin(Stdio::null()),
    );
    assert!(!out.status.success(), "{out:?}");
    // launchd restarts the launcher when it exits; it waits first.
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "returned after {:?}",
        started.elapsed()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(missing.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("keepnet-agent install"), "{stderr}");
}

#[test]
fn the_launcher_reports_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = dir.path().join("keepnet-agent-launcher");
    std::fs::copy(AGENT, &launcher).unwrap();
    let out = output(Command::new(&launcher).arg("launcher-version"));
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        LAUNCHER_VERSION.to_string()
    );
    assert_eq!(
        installed_launcher_version(&launcher),
        Some(LAUNCHER_VERSION)
    );
    assert_eq!(
        installed_launcher_version(&dir.path().join("missing")),
        None
    );
}

// ---- macOS ---------------------------------------------------------------

/// The real thing: a LaunchAgent (with a label of its own, in the user's GUI
/// domain) runs the launcher, and the agent under it is held responsible
/// by the launcher, which launchd started. Needs a logged-in GUI session, so
/// only CI turns it on.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn under_launchd_the_launcher_is_the_responsible_process() {
    use keepnet_agent::launcher::{pid_path, responsible_pid};

    if std::env::var("KEEPNET_TEST_LAUNCHD").as_deref() != Ok("1") {
        eprintln!("skipped: set KEEPNET_TEST_LAUNCHD=1 to run it");
        return;
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let domain = format!("gui/{uid}");
    let label = format!("keepnet.test.launcher.{}", std::process::id());
    assert_ne!(label, "keepnet.agent");

    struct Bootout(String);
    impl Drop for Bootout {
        fn drop(&mut self) {
            let _ = Command::new("launchctl")
                .args(["bootout", &self.0])
                .output();
        }
    }

    let rig = Rig::new().await;
    let log = rig.sb.dir.path().join("launchd.log");
    let plist = rig.sb.dir.path().join(format!("{label}.plist"));
    let arg = |p: &Path| format!("        <string>{}</string>\n", p.display());
    std::fs::write(
        &plist,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{launcher}        <string>launch</string>
        <string>--agent</string>
{agent}        <string>--</string>
        <string>run</string>
        <string>--config</string>
{config}    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>RUST_LOG</key>
        <string>warn</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
            launcher = arg(&rig.launcher),
            agent = arg(&rig.agent),
            config = arg(&rig.config),
            log = log.display(),
        ),
    )
    .unwrap();

    let _bootout = Bootout(format!("{domain}/{label}"));
    let boot = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&plist)
        .output()
        .unwrap();
    // KEEPNET_TEST_LAUNCHD is set only where this must run (CI), so a failed
    // bootstrap fails the test instead of passing it unproven.
    assert!(
        boot.status.success(),
        "launchctl bootstrap {domain} failed (no GUI session on this machine?): {}",
        String::from_utf8_lossy(&boot.stderr)
    );

    let _conn = rig.hub.accept().await;
    let status = rig.connected().await;
    let child = status.pid;
    let _child_guard = KillPidOnDrop(child);
    let launcher_pid = parent_of(child);
    assert_ne!(launcher_pid, child);
    assert_eq!(
        pid_path(launcher_pid).unwrap().canonicalize().unwrap(),
        rig.launcher.canonicalize().unwrap(),
        "launchd should have started the launcher"
    );
    assert_eq!(responsible_pid(launcher_pid), Some(launcher_pid));
    assert_eq!(
        responsible_pid(child),
        Some(launcher_pid),
        "the agent's file access must count against the launcher"
    );

    let out = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{label}")])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    within(20, "the agent to stop with the job", async {
        while pid_alive(child) || pid_alive(launcher_pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

/// What the Full Disk Access grant hangs on is the launcher's code
/// signature. A new agent build (a different code hash) installed with
/// `upgrade`/`install` must leave the launcher file, and so its hash, alone.
#[cfg(target_os = "macos")]
#[test]
fn the_launcher_signature_stays_the_same_across_an_agent_rebuild() {
    use keepnet_agent::launcher::{LaunchScheme, parse_scheme, plist_program_arguments};

    if Command::new("codesign").arg("-h").output().is_err() {
        eprintln!("skipped: codesign is not available");
        return;
    }
    fn cdhash(path: &Path) -> String {
        let out = Command::new("codesign")
            .args(["-dvvv"])
            .arg(path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        text.lines()
            .find_map(|l| l.strip_prefix("CDHash="))
            .unwrap_or_else(|| panic!("no CDHash for {}: {text}", path.display()))
            .to_string()
    }
    fn install(binary: &Path, home: &Path) -> String {
        let out = output(
            Command::new(binary)
                .args(["install", "--no-start"])
                .env("HOME", home)
                .env_remove("KEEPNET_AGENT_CONFIG")
                .stdin(Stdio::null()),
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "install failed: {text}");
        text
    }

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let support = home
        .join("Library")
        .join("Application Support")
        .join("keepnet");
    std::fs::create_dir_all(&support).unwrap();
    // `install` only checks that the config file exists.
    std::fs::write(support.join("agent.toml"), "# placeholder\n").unwrap();
    let launcher = support.join("keepnet-agent-launcher");
    let plist = home
        .join("Library")
        .join("LaunchAgents")
        .join("keepnet.agent.plist");

    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    for dir in [&a, &b] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::copy(AGENT, dir.join("keepnet-agent")).unwrap();
    }
    let (a, b) = (a.join("keepnet-agent"), b.join("keepnet-agent"));

    install(&a, &home);
    let first = cdhash(&launcher);
    assert_eq!(
        first,
        cdhash(&a),
        "the launcher is a copy of the first build"
    );

    // A "rebuild": the same program with another code signature.
    let sign = Command::new("codesign")
        .args(["-f", "-s", "-", "-i", "keepnet.test.rebuild"])
        .arg(&b)
        .output()
        .unwrap();
    assert!(sign.status.success(), "{sign:?}");
    assert_ne!(cdhash(&b), cdhash(&a), "the rebuild must differ");

    let text = install(&b, &home);
    assert_eq!(cdhash(&launcher), first, "the launcher was replaced");
    assert!(!text.contains("was replaced"), "{text}");
    let args = plist_program_arguments(&std::fs::read_to_string(&plist).unwrap()).unwrap();
    match parse_scheme(&args) {
        Some(LaunchScheme::Launcher {
            launcher: l, agent, ..
        }) => {
            assert_eq!(
                PathBuf::from(l).canonicalize().unwrap(),
                launcher.canonicalize().unwrap()
            );
            assert_eq!(
                PathBuf::from(agent).canonicalize().unwrap(),
                b.canonicalize().unwrap()
            );
        }
        other => panic!("the plist doesn't run the launcher: {other:?}"),
    }
}
