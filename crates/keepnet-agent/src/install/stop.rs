//! Stopping running agents before `install`, `upgrade` or `uninstall`
//! replaces or unregisters anything.
//!
//! Ending a service or a scheduled task doesn't always end the agent: the
//! Windows startup task runs the agent under `conhost.exe`, so ending the
//! task kills only conhost, and `sc.exe stop` returns before the service has
//! stopped. Replacing the binary of an agent that still runs would fail (the
//! running `.exe` is locked) or leave the old one running beside the new one.
//! So the plan names the agents to stop, and [`stop_agents`] stops them and
//! waits until they are gone.
//!
//! An agent is stopped when it is the process named in the agent's status file
//! (and its program is a keepnet agent, so a recycled pid is left alone), or
//! when its program file is one of the named binaries. This process is never
//! stopped.

use anyhow::{Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often to look again while waiting for the grace period to pass.
const GRACE_POLL: Duration = Duration::from_millis(100);

/// Which running agents to stop, and how long to wait for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopAgents {
    /// The agent's status file (`agent-status.json` next to its config). The
    /// pid it names is stopped when that process is still a keepnet agent.
    pub status_file: Option<PathBuf>,
    /// Every process whose executable is one of these files is stopped.
    pub binaries: Vec<PathBuf>,
    /// How long to wait for them to exit on their own before terminating them
    /// (zero: terminate at once). A Windows service that was asked to stop
    /// (`sc.exe stop` returns at once) needs this: killing its process
    /// instead makes the Service Control Manager run the service's failure
    /// actions, which restart it.
    pub grace: Duration,
    /// How long to wait, after terminating them, for them all to exit before
    /// failing.
    pub timeout: Duration,
}

impl StopAgents {
    /// What `render` prints after "Stopped"/"Would stop".
    pub fn describe(&self) -> String {
        let mut what = Vec::new();
        if let Some(s) = &self.status_file {
            what.push(format!("the agent named in {}", s.display()));
        }
        for b in &self.binaries {
            what.push(format!("every running {}", b.display()));
        }
        if what.is_empty() {
            "nothing".to_string()
        } else {
            what.join(", and ")
        }
    }
}

/// Stops every process `spec` names except this one: waits up to `spec.grace`
/// for them to exit by themselves, terminates the ones left (SIGTERM, then
/// SIGKILL after half the timeout; `TerminateProcess` on Windows), and waits up
/// to `spec.timeout` for them to be gone. Returns the pids it terminated. Fails
/// when one is still running at the end, or can't be stopped (another user's
/// process), or when the running processes can't be listed.
pub fn stop_agents(spec: &StopAgents) -> Result<Vec<u32>> {
    let matcher = Matcher::new(spec);
    if matcher.status_pid.is_none() && matcher.binaries.is_empty() {
        return Ok(Vec::new());
    }
    sys::prepare();
    if !spec.grace.is_zero() {
        let until = Instant::now() + spec.grace;
        while sys::any_running(&matcher).map_err(list_failed)? {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(GRACE_POLL));
        }
    }
    let outcome = sys::stop(&matcher, spec.timeout).map_err(list_failed)?;
    if outcome.problems.is_empty() {
        return Ok(outcome.stopped);
    }
    bail!(
        "couldn't stop every running Keepnet agent: {}. Stop {} by hand (Task Manager or `kill`), then try again",
        outcome.problems.join("; "),
        if outcome.problems.len() == 1 {
            "it"
        } else {
            "them"
        }
    )
}

fn list_failed(why: String) -> anyhow::Error {
    anyhow!("couldn't list running processes: {why}")
}

/// What `sys::stop` did.
struct Outcome {
    stopped: Vec<u32>,
    /// One line per process that is still running or couldn't be stopped.
    problems: Vec<String>,
}

/// Decides which processes `spec` names.
struct Matcher {
    /// This process: never stopped.
    own_pid: u32,
    /// The pid the status file names, if it names one.
    status_pid: Option<u32>,
    /// The binaries, as the OS reports a running program's path (each
    /// spelling the OS might use: as given, and resolved).
    binaries: Vec<String>,
    /// The file names of the binaries as given.
    wanted_names: Vec<String>,
}

impl Matcher {
    fn new(spec: &StopAgents) -> Self {
        let status_pid = spec.status_file.as_deref().and_then(read_status_pid);
        let binaries = spec.binaries.iter().flat_map(|b| sys::resolve(b)).collect();
        let wanted_names = spec
            .binaries
            .iter()
            .filter_map(|b| Some(b.to_str()?.rsplit(['\\', '/']).next()?.to_string()))
            .collect();
        Self {
            own_pid: std::process::id(),
            status_pid,
            binaries,
            wanted_names,
        }
    }

    /// Whether a process running the program at `path` is one of the named
    /// binaries.
    fn runs_binary(&self, path: &str) -> bool {
        let is = |p: &str| self.binaries.iter().any(|b| sys::same_program(p, b));
        is(path) || sys::alt_spelling(path).is_some_and(|alt| is(&alt))
    }

    fn is_status_pid(&self, pid: u32) -> bool {
        self.status_pid == Some(pid)
    }

    /// Whether the program at `path` (or the bare program name) is an agent
    /// the status file's pid may be: see [`is_agent_program`].
    fn is_agent_program(&self, path: &str) -> bool {
        is_agent_program(path, &self.wanted_names)
    }
}

/// The pid in a status file; `None` when the file is missing or unreadable.
fn read_status_pid(file: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(file).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    u32::try_from(value.get("pid")?.as_u64()?).ok()
}

/// Whether a program path (either slash style) or bare name is a keepnet
/// agent: its file name starts with `keepnet-agent` (which includes the macOS
/// launcher and a binary moved aside), ignoring case, or is one of the
/// `wanted` file names. A recycled pid usually belongs to some other program,
/// and this tells them apart; `keepnet-hub` and the like are never agents.
fn is_agent_program(path: &str, wanted: &[String]) -> bool {
    let path = strip_deleted(path);
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    file.get(..13)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("keepnet-agent"))
        || wanted.iter().any(|w| same_file_name(file, w))
}

/// Whether the file name `running` is `wanted` (Windows: any case, and moved
/// aside by an upgrade).
fn same_file_name(running: &str, wanted: &str) -> bool {
    if cfg!(windows) {
        same_program_windows(running, wanted)
    } else {
        running == wanted
    }
}

/// A path's canonical form; for a file that is gone (replaced, moved aside or
/// deleted) the canonical form of its folder plus its name.
#[cfg(any(unix, windows))]
fn canonical_or_parent(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok().or_else(|| {
        let dir = std::fs::canonicalize(path.parent()?).ok()?;
        Some(dir.join(path.file_name()?))
    })
}

/// Windows spelling of a program path for comparing: no `\\?\` prefix,
/// backslashes, lower case.
fn normalize_windows(path: &str) -> String {
    super::common::strip_verbatim(path)
        .replace('/', "\\")
        .to_lowercase()
}

/// Whether the program at `running` (as Windows reports a process's path) is
/// the binary `binary`, or that binary moved aside by an earlier upgrade
/// (`<binary>.old`, `<binary>.old-<number>`): an agent that outlived an
/// upgrade runs from there.
fn same_program_windows(running: &str, binary: &str) -> bool {
    let (running, binary) = (normalize_windows(running), normalize_windows(binary));
    if running == binary {
        return true;
    }
    match running.strip_prefix(&binary) {
        Some(".old") => true,
        Some(rest) => rest
            .strip_prefix(".old-")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

/// Linux reports a program replaced or deleted since it started as
/// `<path> (deleted)`: the path it was started from.
fn strip_deleted(path: &str) -> &str {
    path.strip_suffix(" (deleted)").unwrap_or(path)
}

#[cfg(unix)]
mod sys {
    use super::{Matcher, Outcome};
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// How often to look again while waiting for processes to exit.
    const POLL: Duration = Duration::from_millis(25);

    /// Nothing to set up on Unix.
    pub(super) fn prepare() {}

    /// The binary's spellings as the OS reports a running program: symlinks
    /// resolved. A file that is gone (replaced or deleted) is resolved through
    /// its folder.
    pub(super) fn resolve(binary: &Path) -> Vec<String> {
        let resolved = super::canonical_or_parent(binary).unwrap_or_else(|| binary.to_path_buf());
        vec![resolved.to_string_lossy().into_owned()]
    }

    pub(super) fn same_program(running: &str, binary: &str) -> bool {
        super::strip_deleted(running) == binary
    }

    /// Unix reports one spelling of a running program's path.
    pub(super) fn alt_spelling(_running: &str) -> Option<String> {
        None
    }

    /// A running process that one of the rules names.
    struct Found {
        pid: u32,
        path: String,
    }

    fn find(m: &Matcher) -> Result<Vec<Found>, String> {
        let mut found = Vec::new();
        for (pid, path) in list()? {
            if pid == 0 || pid > i32::MAX as u32 || pid == m.own_pid {
                continue;
            }
            let matches = match &path {
                Some(p) => m.runs_binary(p) || (m.is_status_pid(pid) && m.is_agent_program(p)),
                // The program's path can't be read (another user's process):
                // only the status file's pid can be judged, by its name.
                None => {
                    m.is_status_pid(pid) && name_of(pid).is_some_and(|n| m.is_agent_program(&n))
                }
            };
            // An exited process nobody has collected yet still has a pid (and,
            // on macOS, may still report its path): nothing left to stop.
            if matches && !is_zombie(pid) {
                found.push(Found {
                    pid,
                    path: path.unwrap_or_else(|| "program unknown".to_string()),
                });
            }
        }
        Ok(found)
    }

    pub(super) fn any_running(m: &Matcher) -> Result<bool, String> {
        Ok(!find(m)?.is_empty())
    }

    enum Signal {
        Sent,
        Gone,
        Denied(String),
    }

    fn signal(pid: u32, sig: libc::c_int) -> Signal {
        // SAFETY: kill takes plain integers; `pid` is checked to be a positive
        // i32 (never 0 or negative, which would signal a whole group).
        if unsafe { libc::kill(pid as libc::pid_t, sig) } == 0 {
            return Signal::Sent;
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ESRCH) => Signal::Gone,
            _ => Signal::Denied(err.to_string()),
        }
    }

    /// SIGTERM, then SIGKILL for what is still running after half the
    /// timeout; polls until nothing is left.
    pub(super) fn stop(m: &Matcher, timeout: Duration) -> Result<Outcome, String> {
        let start = Instant::now();
        let mut stopped: Vec<u32> = Vec::new();
        let mut denied: HashMap<u32, String> = HashMap::new();
        let mut termed: HashMap<u32, Instant> = HashMap::new();
        let mut killed: Vec<u32> = Vec::new();
        loop {
            let found = find(m)?;
            let mut running = Vec::new();
            for f in found {
                if denied.contains_key(&f.pid) {
                    running.push(f);
                    continue;
                }
                let now = Instant::now();
                match termed.get(&f.pid) {
                    None => match signal(f.pid, libc::SIGTERM) {
                        Signal::Sent => {
                            termed.insert(f.pid, now);
                            stopped.push(f.pid);
                        }
                        Signal::Gone => {}
                        Signal::Denied(why) => {
                            denied.insert(
                                f.pid,
                                format!("pid {} ({}) can't be stopped: {why}", f.pid, f.path),
                            );
                        }
                    },
                    Some(at)
                        if now.duration_since(*at) >= timeout / 2 && !killed.contains(&f.pid) =>
                    {
                        killed.push(f.pid);
                        if let Signal::Denied(why) = signal(f.pid, libc::SIGKILL) {
                            denied.insert(
                                f.pid,
                                format!("pid {} ({}) can't be stopped: {why}", f.pid, f.path),
                            );
                        }
                    }
                    Some(_) => {}
                }
                running.push(f);
            }
            if running.is_empty() {
                break;
            }
            if start.elapsed() >= timeout {
                let mut problems: Vec<String> = running
                    .iter()
                    .map(|f| {
                        denied.get(&f.pid).cloned().unwrap_or_else(|| {
                            format!(
                                "pid {} ({}) was still running after {} s",
                                f.pid,
                                f.path,
                                timeout.as_secs()
                            )
                        })
                    })
                    .collect();
                problems.sort();
                return Ok(Outcome { stopped, problems });
            }
            // Everything left is out of our reach: don't wait for it.
            if running.iter().all(|f| denied.contains_key(&f.pid)) {
                let mut problems: Vec<String> = denied.into_values().collect();
                problems.sort();
                return Ok(Outcome { stopped, problems });
            }
            std::thread::sleep(POLL);
        }
        Ok(Outcome {
            stopped,
            problems: Vec::new(),
        })
    }

    // ---- Linux ----------------------------------------------------------

    /// Every process and its program's path (`None` when unreadable).
    #[cfg(target_os = "linux")]
    fn list() -> Result<Vec<(u32, Option<String>)>, String> {
        let dir = std::fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))?;
        Ok(dir
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .map(|pid| {
                let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned());
                (pid, exe)
            })
            .collect())
    }

    /// The process's short name (the first 15 characters of its program).
    #[cfg(target_os = "linux")]
    fn name_of(pid: u32) -> Option<String> {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(name.trim_end().to_string())
    }

    /// Exited but not yet collected by its parent.
    #[cfg(target_os = "linux")]
    fn is_zombie(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("State:"))
                    .map(|st| st.trim_start().starts_with('Z'))
            })
            .unwrap_or(false)
    }

    // ---- macOS ----------------------------------------------------------

    #[cfg(target_os = "macos")]
    fn list() -> Result<Vec<(u32, Option<String>)>, String> {
        // SAFETY: with a null buffer, proc_listallpids only reports how many
        // pids there are.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Err(format!(
                "proc_listallpids: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut pids = vec![0 as libc::c_int; n as usize + 64];
        let bytes = (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
        // SAFETY: `pids` holds `bytes` writable bytes.
        let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if got <= 0 {
            return Err(format!(
                "proc_listallpids: {}",
                std::io::Error::last_os_error()
            ));
        }
        pids.truncate(got as usize);
        Ok(pids
            .into_iter()
            .filter(|p| *p > 0)
            .map(|pid| (pid as u32, pid_path(pid)))
            .collect())
    }

    #[cfg(target_os = "macos")]
    fn pid_path(pid: libc::c_int) -> Option<String> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` holds the length passed.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    #[cfg(target_os = "macos")]
    fn name_of(pid: u32) -> Option<String> {
        let mut buf = vec![0u8; 256];
        // SAFETY: `buf` holds the length passed.
        let n = unsafe { libc::proc_name(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    #[cfg(target_os = "macos")]
    fn is_zombie(pid: u32) -> bool {
        // SAFETY: an all-zero proc_bsdinfo is a valid value to be filled in.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is `size` writable bytes.
        let n = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        n == size && info.pbi_status == libc::SZOMB
    }

    // ---- Other Unix (not a supported agent platform; stops nothing) -------

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn list() -> Result<Vec<(u32, Option<String>)>, String> {
        Ok(Vec::new())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn name_of(_pid: u32) -> Option<String> {
        None
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn is_zombie(_pid: u32) -> bool {
        false
    }
}

#[cfg(windows)]
mod sys {
    use super::{Matcher, Outcome, normalize_windows, same_program_windows};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_BAD_LENGTH, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, LUID, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_DEBUG_NAME,
        SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject,
    };

    /// How many times to look for agents again after stopping some (one
    /// might have been started in between by whatever supervises it).
    const ROUNDS: usize = 5;

    /// A kernel handle, closed when dropped.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is valid (a `Handle` is only built from a
            // successful open), owned by this value and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        // SAFETY: plain integers; a null result means the open failed.
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Handle(h))
    }

    /// Turns on SeDebugPrivilege for this process, which lets an elevated
    /// administrator open (and so terminate or wait for) processes of other
    /// accounts, such as a service's. Without the right (not elevated) or on
    /// any failure nothing changes.
    pub(super) fn prepare() {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the current-process pseudo handle needs no closing; `token`
        // receives a handle that `Handle` closes.
        let opened = unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )
        };
        if opened == 0 || token.is_null() {
            return;
        }
        let token = Handle(token);
        let mut luid = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        // SAFETY: `SE_DEBUG_NAME` is a constant null-terminated string and
        // `luid` is writable.
        if unsafe { LookupPrivilegeValueW(std::ptr::null(), SE_DEBUG_NAME, &mut luid) } == 0 {
            return;
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: `token` was opened with TOKEN_ADJUST_PRIVILEGES and
        // `privileges` is one valid entry; the result is deliberately ignored.
        unsafe {
            AdjustTokenPrivileges(
                token.0,
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
    }

    /// The path of the program a process runs, as Windows reports it.
    fn image_path(h: &Handle) -> Option<String> {
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` writable UTF-16 units, which is the
        // length passed; `h` is a valid process handle.
        if unsafe { QueryFullProcessImageNameW(h.0, 0, buf.as_mut_ptr(), &mut len) } == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// The spellings of a binary's path to match against: as given, and
    /// resolved (8.3 short names, junctions, symlinks and `subst` drives make
    /// the path Windows reports for a running program differ from the one the
    /// definition holds). A file that is gone is resolved through its folder.
    pub(super) fn resolve(binary: &Path) -> Vec<String> {
        let mut out = vec![binary.to_string_lossy().into_owned()];
        if let Some(alt) = super::canonical_or_parent(binary) {
            let alt = super::super::common::strip_verbatim(&alt.to_string_lossy());
            if normalize_windows(&alt) != normalize_windows(&out[0]) {
                out.push(alt);
            }
        }
        out
    }

    pub(super) fn same_program(running: &str, binary: &str) -> bool {
        same_program_windows(running, binary)
    }

    /// A running program's path, resolved the same way (a different spelling
    /// of the same file); `None` when it resolves to nothing new.
    pub(super) fn alt_spelling(running: &str) -> Option<String> {
        let alt = super::canonical_or_parent(Path::new(running))?;
        let alt = super::super::common::strip_verbatim(&alt.to_string_lossy());
        (normalize_windows(&alt) != normalize_windows(running)).then_some(alt)
    }

    /// Every process: pid and the file name of its program.
    fn processes() -> Result<Vec<(u32, String)>, String> {
        let mut snap = INVALID_HANDLE_VALUE;
        for _ in 0..3 {
            // SAFETY: a snapshot of the processes; the result is checked below.
            snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snap != INVALID_HANDLE_VALUE && !snap.is_null() {
                break;
            }
            // SAFETY: reads the thread's last error.
            // The documented advice for this error is to try again.
            if unsafe { GetLastError() } != ERROR_BAD_LENGTH {
                break;
            }
        }
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Err(format!(
                "CreateToolhelp32Snapshot: {}",
                std::io::Error::last_os_error()
            ));
        }
        let snap = Handle(snap);
        let mut out = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `entry` is a PROCESSENTRY32W with dwSize set, `snap` a valid
        // snapshot.
        let mut ok = unsafe { Process32FirstW(snap.0, &mut entry) } != 0;
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            out.push((
                entry.th32ProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..len]),
            ));
            // SAFETY: as above.
            ok = unsafe { Process32NextW(snap.0, &mut entry) } != 0;
        }
        Ok(out)
    }

    /// What this process was allowed to do with a process it found.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Access {
        /// Terminate it, wait for it and read its path.
        Terminate,
        /// Wait for it and read its path, but not terminate it (another
        /// account's process, opened without the debug privilege).
        Wait,
        /// Read its path only (or not even that: no handle).
        Read,
    }

    /// A running process that one of the rules names.
    struct Found {
        pid: u32,
        path: String,
        handle: Option<Handle>,
        access: Access,
    }

    fn find(m: &Matcher) -> Result<Vec<Found>, String> {
        let wanted: Vec<String> = m.wanted_names.iter().map(|n| n.to_lowercase()).collect();
        let mut found = Vec::new();
        for (pid, name) in processes()? {
            if pid == 0 || pid == m.own_pid {
                continue;
            }
            // Cheap filter first: opening every process is slow and mostly
            // refused. A program moved aside by an upgrade keeps its name and
            // gains a suffix (`x.exe.old`).
            let lower = name.to_lowercase();
            if !lower.starts_with("keepnet") && !wanted.iter().any(|w| lower.starts_with(w)) {
                continue;
            }
            let (handle, access) = if let Some(h) = open(
                pid,
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
            ) {
                (Some(h), Access::Terminate)
            } else if let Some(h) =
                open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)
            {
                (Some(h), Access::Wait)
            } else {
                // Access denied: the path can still be readable.
                (open(pid, PROCESS_QUERY_LIMITED_INFORMATION), Access::Read)
            };
            let path = handle.as_ref().and_then(image_path);
            let by_path = path.as_deref().is_some_and(|p| m.runs_binary(p));
            // The status file's pid is an agent when the program it runs is
            // (the snapshot's name when its path can't be read).
            let by_status =
                m.is_status_pid(pid) && m.is_agent_program(path.as_deref().unwrap_or(&name));
            if !by_path && !by_status {
                continue;
            }
            // Exited, but still listed for a moment.
            if access != Access::Read && handle.as_ref().is_some_and(|h| exited(h, Duration::ZERO))
            {
                continue;
            }
            found.push(Found {
                pid,
                path: path.unwrap_or(name),
                handle,
                access,
            });
        }
        Ok(found)
    }

    pub(super) fn any_running(m: &Matcher) -> Result<bool, String> {
        Ok(!find(m)?.is_empty())
    }

    fn exited(h: &Handle, wait: Duration) -> bool {
        let ms = wait.as_millis().min(u32::MAX as u128 - 1) as u32;
        // SAFETY: `h` is a valid handle opened with SYNCHRONIZE.
        let r = unsafe { WaitForSingleObject(h.0, ms) };
        r == WAIT_OBJECT_0
    }

    /// `TerminateProcess` on the handle, then waits on that same handle, so a
    /// recycled pid can never be hit. A process that can't be terminated (the
    /// service runs as another account) is waited for instead: it may be
    /// stopping on its own.
    pub(super) fn stop(m: &Matcher, timeout: Duration) -> Result<Outcome, String> {
        let deadline = Instant::now() + timeout;
        let mut stopped = BTreeSet::new();
        // Why a pid couldn't be stopped; only shown for what is still there.
        let mut why: BTreeMap<u32, String> = BTreeMap::new();
        for _ in 0..ROUNDS {
            let mut progressed = false;
            for f in find(m)? {
                let denied = |waited: bool| {
                    format!(
                        "pid {} ({}) can't be stopped: access denied{} (it belongs to another account; run this as Administrator, or stop it from that account)",
                        f.pid,
                        f.path,
                        if waited {
                            format!(", and it was still running after {} s", timeout.as_secs())
                        } else {
                            String::new()
                        }
                    )
                };
                let Some(h) = &f.handle else {
                    why.insert(f.pid, denied(false));
                    continue;
                };
                match f.access {
                    Access::Read => {
                        why.insert(f.pid, denied(false));
                        continue;
                    }
                    Access::Wait => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if exited(h, left) {
                            stopped.insert(f.pid);
                            progressed = true;
                        } else {
                            why.insert(f.pid, denied(true));
                        }
                        continue;
                    }
                    Access::Terminate => {}
                }
                // SAFETY: `h` is a valid handle opened with PROCESS_TERMINATE.
                if unsafe { TerminateProcess(h.0, 1) } == 0 {
                    // SAFETY: reads the thread's last error.
                    let err = unsafe { GetLastError() };
                    // A process that is already exiting refuses with access
                    // denied too; the wait tells.
                    if !exited(h, Duration::from_millis(500)) {
                        let reason = if err == ERROR_ACCESS_DENIED {
                            "access denied".to_string()
                        } else {
                            std::io::Error::from_raw_os_error(err as i32).to_string()
                        };
                        why.insert(
                            f.pid,
                            format!("pid {} ({}) can't be stopped: {reason}", f.pid, f.path),
                        );
                        continue;
                    }
                }
                progressed = true;
                let left = deadline.saturating_duration_since(Instant::now());
                if exited(h, left) {
                    stopped.insert(f.pid);
                } else {
                    why.insert(
                        f.pid,
                        format!(
                            "pid {} ({}) was still running after {} s",
                            f.pid,
                            f.path,
                            timeout.as_secs()
                        ),
                    );
                }
            }
            if !progressed || Instant::now() >= deadline {
                break;
            }
        }
        let problems = find(m)?
            .into_iter()
            .map(|f| {
                why.remove(&f.pid)
                    .unwrap_or_else(|| format!("pid {} ({}) is still running", f.pid, f.path))
            })
            .collect();
        Ok(Outcome {
            stopped: stopped.into_iter().collect(),
            problems,
        })
    }
}

#[cfg(not(any(unix, windows)))]
mod sys {
    use super::{Matcher, Outcome};
    use std::path::Path;
    use std::time::Duration;

    pub(super) fn prepare() {}

    pub(super) fn resolve(binary: &Path) -> Vec<String> {
        vec![binary.to_string_lossy().into_owned()]
    }

    pub(super) fn same_program(_running: &str, _binary: &str) -> bool {
        false
    }

    pub(super) fn alt_spelling(_running: &str) -> Option<String> {
        None
    }

    pub(super) fn any_running(_m: &Matcher) -> Result<bool, String> {
        Ok(false)
    }

    pub(super) fn stop(_m: &Matcher, _timeout: Duration) -> Result<Outcome, String> {
        Ok(Outcome {
            stopped: Vec::new(),
            problems: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_compare_without_case_slashes_or_verbatim_prefix() {
        let bin = r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent.exe";
        assert!(same_program_windows(bin, bin));
        assert!(same_program_windows(
            r"\\?\c:\users\ALICE\appdata\local\keepnet\KEEPNET-AGENT.EXE",
            bin
        ));
        assert!(same_program_windows(
            "C:/Users/alice/AppData/Local/keepnet/keepnet-agent.exe",
            bin
        ));
        assert!(same_program_windows(
            r"\\?\UNC\server\tools\keepnet-agent.exe",
            r"\\server\tools\keepnet-agent.exe"
        ));
        assert!(!same_program_windows(
            r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent2.exe",
            bin
        ));
        assert!(!same_program_windows(
            r"C:\Users\bob\AppData\Local\keepnet\keepnet-agent.exe",
            bin
        ));
        assert!(!same_program_windows("", bin));
    }

    #[test]
    fn windows_programs_moved_aside_by_an_upgrade_still_match() {
        let bin = r"C:\Program Files\Keepnet\keepnet-agent.exe";
        assert!(same_program_windows(&format!("{bin}.old"), bin));
        assert!(same_program_windows(&format!("{bin}.old-4242"), bin));
        assert!(same_program_windows(
            &format!("{}.OLD", bin.to_uppercase()),
            bin
        ));
        assert!(!same_program_windows(&format!("{bin}.old-"), bin));
        assert!(!same_program_windows(&format!("{bin}.old-x1"), bin));
        assert!(!same_program_windows(&format!("{bin}.bak"), bin));
        assert!(!same_program_windows(&format!("{bin}.older"), bin));
    }

    #[test]
    fn keepnet_agents_are_told_from_other_programs() {
        let none: &[String] = &[];
        assert!(is_agent_program(r"C:\Users\alice\keepnet-agent.exe", none));
        assert!(is_agent_program("/usr/local/bin/Keepnet-Agent", none));
        assert!(is_agent_program("keepnet-agent-launcher", none));
        assert!(is_agent_program(
            "/opt/keepnet/keepnet-agent (deleted)",
            none
        ));
        // Other keepnet programs and other programs are no agents.
        assert!(!is_agent_program("/usr/local/bin/keepnet-hub", none));
        assert!(!is_agent_program(r"C:\keepnet\keepnet-hub.exe", none));
        assert!(!is_agent_program("keepnet.exe", none));
        assert!(!is_agent_program(r"C:\Windows\System32\svchost.exe", none));
        assert!(!is_agent_program(r"C:\keepnet\notepad.exe", none));
        assert!(!is_agent_program("/bin/sleep", none));
        assert!(!is_agent_program("keepnet-agen", none));
        assert!(!is_agent_program("", none));
        assert!(!is_agent_program("keepn\u{e9}t-agent.exe", none));
        // A binary named in the plan is one whatever it is called.
        let wanted = vec!["renamed-agent".to_string()];
        assert!(is_agent_program("/srv/renamed-agent", &wanted));
        assert!(!is_agent_program("/srv/renamed-agent2", &wanted));
        assert!(!is_agent_program("/srv/other", &wanted));
    }

    #[test]
    fn linux_deleted_programs_report_the_path_they_started_from() {
        assert_eq!(
            strip_deleted("/opt/keepnet/keepnet-agent (deleted)"),
            "/opt/keepnet/keepnet-agent"
        );
        assert_eq!(
            strip_deleted("/opt/keepnet/keepnet-agent"),
            "/opt/keepnet/keepnet-agent"
        );
    }

    #[test]
    fn the_status_file_names_a_pid() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("agent-status.json");
        assert_eq!(read_status_pid(&f), None);
        std::fs::write(&f, r#"{"state":"connected","pid":4242,"hub_url":"x"}"#).unwrap();
        assert_eq!(read_status_pid(&f), Some(4242));
        std::fs::write(&f, "not json").unwrap();
        assert_eq!(read_status_pid(&f), None);
        std::fs::write(&f, r#"{"pid":-1}"#).unwrap();
        assert_eq!(read_status_pid(&f), None);
        std::fs::write(&f, r#"{"state":"stopped"}"#).unwrap();
        assert_eq!(read_status_pid(&f), None);
    }

    #[test]
    fn nothing_named_stops_nothing() {
        let spec = StopAgents {
            status_file: None,
            binaries: Vec::new(),
            grace: Duration::ZERO,
            timeout: Duration::from_secs(1),
        };
        assert_eq!(stop_agents(&spec).unwrap(), Vec::<u32>::new());
        assert_eq!(spec.describe(), "nothing");
        // A binary nothing runs, and a status file that is missing.
        let dir = tempfile::tempdir().unwrap();
        let spec = StopAgents {
            status_file: Some(dir.path().join("agent-status.json")),
            binaries: vec![dir.path().join("keepnet-agent")],
            grace: Duration::ZERO,
            timeout: Duration::from_secs(1),
        };
        assert_eq!(stop_agents(&spec).unwrap(), Vec::<u32>::new());
        assert!(spec.describe().contains("every running"));
    }

    #[test]
    fn this_process_is_never_stopped() {
        let me = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let status = dir.path().join("agent-status.json");
        std::fs::write(&status, format!(r#"{{"pid":{}}}"#, std::process::id())).unwrap();
        let spec = StopAgents {
            status_file: Some(status),
            binaries: vec![me],
            grace: Duration::ZERO,
            timeout: Duration::from_secs(1),
        };
        assert_eq!(stop_agents(&spec).unwrap(), Vec::<u32>::new());
    }
}
