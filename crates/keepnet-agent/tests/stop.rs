//! `install::stop_agents` against real agent processes: copies of the built
//! agent binary run from two folders, and only the ones the spec names are
//! stopped. Runs on Linux, macOS and Windows.

use keepnet_agent::AgentConfig;
use keepnet_agent::install::{StopAgents, stop_agents};
use keepnet_agent::status::{STATUS_FILE, status_path};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_keepnet-agent");
const TIMEOUT: Duration = Duration::from_secs(20);

/// A child process that is killed (and collected) when it goes out of scope,
/// so a failing test leaves nothing running.
struct Proc(Child);

impl Proc {
    fn id(&self) -> u32 {
        self.0.id()
    }

    /// Whether it is still running (an exited child is collected as a side
    /// effect).
    fn alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts a command, retrying while the file is "busy": another test thread
/// that forked while this file was still open for writing briefly holds it.
fn spawn(cmd: &mut Command) -> Proc {
    let mut tries = 0;
    loop {
        match cmd.spawn() {
            Ok(child) => return Proc(child),
            Err(e) if e.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => panic!("cannot start {:?}: {e}", cmd.get_program()),
        }
    }
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "keepnet-agent.exe"
    } else {
        "keepnet-agent"
    }
}

/// A folder holding its own copy of the agent binary: the copy's path.
fn install_copy(dir: &Path) -> PathBuf {
    let bin = dir.join(exe_name());
    std::fs::copy(AGENT, &bin).unwrap();
    bin
}

/// An enrolled config for a hub nobody listens at: the agent keeps retrying
/// for as long as it runs.
fn config_in(dir: &Path) -> PathBuf {
    let path = dir.join("agent.toml");
    AgentConfig {
        hub_url: "http://127.0.0.1:9".into(),
        node_id: "node-1".into(),
        node_name: "node-a".into(),
        credential: "kac_node-1.secret-one".into(),
        allow_insecure_http: true,
        ca_cert: None,
        read_only_paths: Vec::new(),
        trash_roots: Vec::new(),
        trash_roots_only: false,
        index: Default::default(),
        start_path: None,
        places: Vec::new(),
        default_places: true,
    }
    .save(&path)
    .unwrap();
    path
}

/// Runs the agent at `bin` with a config of its own and waits until it has
/// started (it has written its status file).
fn start_agent(bin: &Path, dir: &Path) -> Proc {
    let config = config_in(dir);
    let mut child = spawn(
        Command::new(bin)
            .arg("run")
            .arg("--config")
            .arg(&config)
            .env("RUST_LOG", "warn")
            .env_remove("KEEPNET_AGENT_CONFIG")
            .env_remove("KEEPNET_HUB_URL")
            .env_remove("KEEPNET_JOIN_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    let status = status_path(&config);
    let started = Instant::now();
    loop {
        let written = std::fs::read_to_string(&status)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["pid"].as_u64());
        if written == Some(u64::from(child.id())) {
            return child;
        }
        assert!(child.alive(), "the agent exited before it started");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the agent didn't write {} in time",
            status.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A long-running program that isn't a keepnet one.
fn start_other_program() -> Proc {
    if cfg!(windows) {
        spawn(
            Command::new("ping")
                .args(["-n", "120", "127.0.0.1"])
                .stdout(Stdio::null()),
        )
    } else {
        spawn(Command::new("sleep").arg("120"))
    }
}

/// A status file naming `pid`, in a folder of its own: never in a running
/// agent's config folder, where the agent rewrites the file on every
/// heartbeat. Keep the returned folder alive for as long as the file is used.
fn status_naming(pid: u32) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(STATUS_FILE);
    std::fs::write(&file, format!(r#"{{"state":"connected","pid":{pid}}}"#)).unwrap();
    (dir, file)
}

fn spec(status: Option<&Path>, binaries: &[&Path]) -> StopAgents {
    StopAgents {
        status_file: status.map(Path::to_path_buf),
        binaries: binaries.iter().map(|b| b.to_path_buf()).collect(),
        grace: Duration::ZERO,
        timeout: TIMEOUT,
    }
}

/// Waits for a stopped child to be gone; `stop_agents` already did, so this
/// is only slack for the child to be collected.
fn gone(p: &mut Proc) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if !p.alive() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn every_process_running_a_named_binary_is_stopped_and_others_are_not() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (second_a, second_b) = (dir_a.path().join("second"), dir_b.path().join("second"));
    std::fs::create_dir_all(&second_a).unwrap();
    std::fs::create_dir_all(&second_b).unwrap();
    let bin_a = install_copy(dir_a.path());
    let bin_b = install_copy(dir_b.path());

    // Two agents run from A (one with its own config in another folder), two
    // from B.
    let mut a1 = start_agent(&bin_a, dir_a.path());
    let mut a2 = start_agent(&bin_a, &second_a);
    let mut b1 = start_agent(&bin_b, dir_b.path());
    let mut b2 = start_agent(&bin_b, &second_b);
    // The status file names one of A's agents too.
    let (_status_dir, status) = status_naming(a1.id());

    let started = Instant::now();
    let mut stopped = stop_agents(&spec(Some(&status), &[&bin_a])).unwrap();
    assert!(started.elapsed() < TIMEOUT, "took {:?}", started.elapsed());
    stopped.sort_unstable();
    let mut want = vec![a1.id(), a2.id()];
    want.sort_unstable();
    assert_eq!(stopped, want);
    assert!(gone(&mut a1), "the agent the status file names is running");
    assert!(gone(&mut a2), "an agent running the binary is running");
    assert!(b1.alive() && b2.alive(), "the other binary's agents ran on");

    // Nothing is left to stop, and the other binary is still left alone.
    assert_eq!(
        stop_agents(&spec(Some(&status), &[&bin_a])).unwrap(),
        Vec::<u32>::new()
    );
    assert!(b1.alive() && b2.alive());

    // Now B's.
    let mut stopped = stop_agents(&spec(None, &[&bin_b])).unwrap();
    stopped.sort_unstable();
    let mut want = vec![b1.id(), b2.id()];
    want.sort_unstable();
    assert_eq!(stopped, want);
    assert!(gone(&mut b1) && gone(&mut b2));
}

#[test]
fn the_process_the_status_file_names_is_stopped_when_it_is_a_keepnet_program() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let bin_a = install_copy(dir_a.path());
    let bin_b = install_copy(dir_b.path());
    let mut a = start_agent(&bin_a, dir_a.path());
    let mut b = start_agent(&bin_b, dir_b.path());
    let (_status_dir, status) = status_naming(b.id());

    // No binary named: only the pid in the status file goes.
    let stopped = stop_agents(&spec(Some(&status), &[])).unwrap();
    assert_eq!(stopped, [b.id()]);
    assert!(gone(&mut b));
    assert!(a.alive());

    // A pid that is gone now (the status file is stale) is no error.
    assert!(stop_agents(&spec(Some(&status), &[])).unwrap().is_empty());
    assert!(a.alive());
}

#[test]
fn a_status_file_naming_another_program_stops_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let bin = install_copy(dir.path());
    let mut other = start_other_program();
    let mut agent = start_agent(&bin, dir.path());

    // A recycled pid: the file names a program that isn't a keepnet one.
    let (_status_dir, status) = status_naming(other.id());
    assert!(stop_agents(&spec(Some(&status), &[])).unwrap().is_empty());
    assert!(other.alive(), "a program that isn't keepnet's was stopped");
    assert!(agent.alive());

    // Neither this process, nor a pid that doesn't exist, nor garbage.
    for pid in [std::process::id(), u32::MAX - 1, 0] {
        let (_status_dir, status) = status_naming(pid);
        assert!(stop_agents(&spec(Some(&status), &[])).unwrap().is_empty());
    }
    let junk = tempfile::tempdir().unwrap();
    let garbage = junk.path().join(STATUS_FILE);
    std::fs::write(&garbage, "not json").unwrap();
    assert!(stop_agents(&spec(Some(&garbage), &[])).unwrap().is_empty());
    assert!(
        stop_agents(&spec(Some(&junk.path().join("missing.json")), &[]))
            .unwrap()
            .is_empty()
    );
    assert!(other.alive() && agent.alive());

    // This test's own binary is never stopped even when it is named.
    let me = std::env::current_exe().unwrap();
    assert!(stop_agents(&spec(None, &[&me])).unwrap().is_empty());
}

/// Touches the marker, then waits forever without starting another process: a
/// read from a FIFO it holds open itself. (A `sleep` loop forks, and a forked
/// child runs the copied shell until it execs `sleep`, so a stop could catch it
/// as a second match.)
#[cfg(target_os = "linux")]
const BLOCK: &str = r#"mkfifo "$1.fifo"; exec 3<>"$1.fifo"; : > "$1"; read -r _ <&3"#;

/// Starts a copy of the shell, named `name` in `dir`, that runs `script` (with
/// `$1` set to a marker file) and waits until the script has touched the marker,
/// so a test knows it has got as far as the script's first lines.
#[cfg(target_os = "linux")]
fn start_shell(dir: &Path, name: &str, script: &str) -> (Proc, PathBuf) {
    let shell = dir.join(name);
    std::fs::copy("/bin/sh", &shell).unwrap();
    let marker = dir.join("marker");
    let proc = spawn(
        Command::new(&shell)
            .args(["-c", script, "sh"])
            .arg(&marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    let started = Instant::now();
    while !marker.exists() {
        assert!(started.elapsed() < Duration::from_secs(20), "no marker");
        std::thread::sleep(Duration::from_millis(10));
    }
    (proc, shell)
}

/// A program that ignores SIGTERM is killed after half the timeout.
#[cfg(target_os = "linux")]
#[test]
fn a_program_that_ignores_sigterm_is_killed_after_half_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    // The marker is touched after the trap is installed.
    let (mut stubborn, shell) = start_shell(
        dir.path(),
        "keepnet-sh",
        &format!(r#"trap '' TERM; {BLOCK}"#),
    );

    let started = Instant::now();
    let stopped = stop_agents(&StopAgents {
        status_file: None,
        binaries: vec![shell],
        grace: Duration::ZERO,
        timeout: Duration::from_secs(6),
    })
    .unwrap();
    assert_eq!(stopped, [stubborn.id()]);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(3) && took < Duration::from_secs(6),
        "{took:?}"
    );
    assert!(gone(&mut stubborn));
}

/// A program that exits within the grace period is left to do so: nothing is
/// terminated.
#[cfg(target_os = "linux")]
#[test]
fn a_program_that_exits_within_the_grace_period_is_not_terminated() {
    let dir = tempfile::tempdir().unwrap();
    let (mut leaving, shell) = start_shell(dir.path(), "keepnet-sh", r#": > "$1"; sleep 1; true"#);

    let started = Instant::now();
    let stopped = stop_agents(&StopAgents {
        status_file: None,
        binaries: vec![shell],
        grace: Duration::from_secs(15),
        timeout: Duration::from_secs(6),
    })
    .unwrap();
    assert!(stopped.is_empty(), "{stopped:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(gone(&mut leaving));
}

/// One that is still running when the grace period is over is terminated.
#[cfg(target_os = "linux")]
#[test]
fn a_program_still_running_after_the_grace_period_is_terminated() {
    let dir = tempfile::tempdir().unwrap();
    let (mut staying, shell) = start_shell(dir.path(), "keepnet-sh", BLOCK);

    let started = Instant::now();
    let stopped = stop_agents(&StopAgents {
        status_file: None,
        binaries: vec![shell],
        grace: Duration::from_secs(2),
        timeout: Duration::from_secs(6),
    })
    .unwrap();
    assert_eq!(stopped, [staying.id()]);
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert!(gone(&mut staying));
}

/// The status file's pid is only stopped when its program is an agent:
/// `keepnet-hub` (or any other keepnet program) is left alone.
#[cfg(target_os = "linux")]
#[test]
fn a_status_file_naming_the_hub_stops_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, _shell) = start_shell(
        dir.path(),
        "keepnet-hub",
        r#": > "$1"; while :; do sleep 0.2; done"#,
    );
    let (_status_dir, status) = status_naming(hub.id());
    assert!(stop_agents(&spec(Some(&status), &[])).unwrap().is_empty());
    assert!(hub.alive());
}

/// Windows: a binary named through a junction (like 8.3 short names, symlinks
/// and `subst` drives) is found by the path Windows reports for the process.
#[cfg(windows)]
#[test]
fn a_binary_named_through_a_junction_is_found() {
    let (real, links) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let bin = install_copy(real.path());
    let mut agent = start_agent(&bin, real.path());
    let junction = links.path().join("link");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(real.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("skipped: no junction could be made");
        return;
    }
    let via = junction.join(exe_name());
    let stopped = stop_agents(&spec(None, &[&via])).unwrap();
    assert_eq!(stopped, [agent.id()]);
    assert!(gone(&mut agent));
}

/// Windows: a running program can be moved aside and replaced, which is how
/// `upgrade` replaces the binary of an agent it can't stop. Set
/// KEEPNET_TEST_WINDOWS_TASK=1 (CI does). It registers nothing.
#[cfg(windows)]
#[test]
fn a_running_binary_is_replaced_by_moving_it_aside() {
    use keepnet_agent::install::{PlannedCopy, copy_binary};
    if std::env::var_os("KEEPNET_TEST_WINDOWS_TASK").is_none() {
        eprintln!("skipped: KEEPNET_TEST_WINDOWS_TASK is not set");
        return;
    }
    let (installed, downloads) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let to = install_copy(installed.path());
    let from = downloads.path().join(exe_name());
    // A different file, so the replacement is visible.
    let mut bytes = std::fs::read(AGENT).unwrap();
    bytes.extend_from_slice(b"new version");
    std::fs::write(&from, &bytes).unwrap();
    let mut old = start_agent(&to, installed.path());

    // Overwriting a running program fails; the move-aside copy works.
    assert!(std::fs::copy(&from, &to).is_err());
    let copy = PlannedCopy {
        from: from.clone(),
        to: to.clone(),
        mode: None,
    };
    copy_binary(&copy).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bytes);
    assert!(old.alive(), "the old agent ran on");
    let aside = PathBuf::from(format!("{}.old", to.display()));
    assert!(aside.exists());
    // Files an earlier upgrade left behind are cleaned up by the next one.
    let leftover = PathBuf::from(format!("{}.old-4242", to.display()));
    std::fs::write(&leftover, b"left behind").unwrap();

    // The old agent now runs from `.old`, and stopping the installed binary
    // stops it too; then the next upgrade can delete the file.
    let stopped = stop_agents(&spec(None, &[&to])).unwrap();
    assert_eq!(stopped, [old.id()]);
    assert!(gone(&mut old));
    copy_binary(&copy).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bytes);
    assert!(!leftover.exists(), "the leftover was not deleted");
}
