//! Running preview tools as supervised subprocesses.
//!
//! Every converter runs in its own process group with stdin closed, at low
//! CPU priority, optionally under memory, file-size and CPU-time limits, and
//! with a wall-clock timeout. Every child also gets the highest OOM score, so
//! under memory pressure the kernel kills a converter rather than the hub. The whole group is killed when the timeout fires or
//! when the caller's future (or a [`Supervised`] child) is dropped, so a
//! hostile file can't wedge the hub and a client that goes away stops the
//! work. LibreOffice forks a helper, which is why groups are killed, not just
//! the child.

use crate::error::ApiErr;
use keepnet_proto::ErrorCode;
use std::ffi::OsStr;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

/// How much of a failing tool's stderr is kept for logs and errors.
const STDERR_TAIL: usize = 4096;
/// Most stdout `run` collects (tools that write files print little).
const STDOUT_MAX: usize = 16 * 1024 * 1024;

/// Resource limits for one subprocess.
#[derive(Debug, Clone, Default)]
pub struct Limits {
    /// Kill the process group after this long.
    pub timeout: Option<Duration>,
    /// `RLIMIT_AS` in bytes (address space; too strict for tools that map
    /// large regions they never touch, such as ffmpeg with VAAPI or
    /// LibreOffice: use `data_bytes` for those).
    pub memory_bytes: Option<u64>,
    /// `RLIMIT_DATA` in bytes (heap and private anonymous mappings).
    pub data_bytes: Option<u64>,
    /// `RLIMIT_FSIZE` in bytes: the largest file the process may write.
    pub file_bytes: Option<u64>,
    /// `RLIMIT_CPU` in seconds.
    pub cpu_secs: Option<u64>,
    /// Run at nice 10 so the hub and agents stay responsive.
    pub low_priority: bool,
}

impl Limits {
    /// Limits for an image or PDF converter.
    pub fn converter(cfg: &super::PreviewConfig) -> Limits {
        Limits {
            timeout: Some(Duration::from_secs(cfg.timeout_secs.max(1))),
            memory_bytes: Some(cfg.memory_limit_mb.saturating_mul(1024 * 1024)),
            data_bytes: None,
            file_bytes: Some(1024 * 1024 * 1024),
            cpu_secs: Some(cfg.timeout_secs.max(1).saturating_mul(2)),
            low_priority: true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0} is not installed")]
    Missing(String),
    #[error("{tool} timed out after {secs} s")]
    Timeout { tool: String, secs: u64 },
    /// The tool ran and exited with a non-zero status: the file itself is
    /// most likely the problem (worth remembering in the cache).
    #[error("{tool} failed ({status}): {stderr}")]
    Failed {
        tool: String,
        status: String,
        stderr: String,
    },
    /// The tool was killed by a signal (OOM killer, a resource limit,
    /// shutdown): possibly transient, not worth remembering.
    #[error("{tool} was killed ({status}): {stderr}")]
    Killed {
        tool: String,
        status: String,
        stderr: String,
    },
    #[error("{tool}: {source}")]
    Io {
        tool: String,
        #[source]
        source: std::io::Error,
    },
}

impl From<ToolError> for ApiErr {
    fn from(e: ToolError) -> Self {
        match e {
            ToolError::Missing(tool) => ApiErr::new(
                ErrorCode::Unsupported,
                format!("this hub doesn't have {tool}"),
            ),
            ToolError::Timeout { tool, secs } => {
                tracing::warn!("{tool} timed out after {secs} s");
                ApiErr::new(ErrorCode::Timeout, "making the preview took too long")
            }
            e @ ToolError::Failed { .. } => {
                tracing::warn!("preview tool failed: {e}");
                ApiErr::new(ErrorCode::Io, super::FILE_FAILED_MESSAGE)
            }
            e @ (ToolError::Killed { .. } | ToolError::Io { .. }) => {
                tracing::warn!("preview tool interrupted: {e}");
                ApiErr::new(ErrorCode::Io, super::INTERRUPTED_MESSAGE)
            }
        }
    }
}

fn tool_name(cmd: &Command) -> String {
    let program = cmd.as_std().get_program();
    std::path::Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy()
        .into_owned()
}

/// A command with stdin closed, stdout and stderr piped, in its own process
/// group, killed when dropped.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

#[cfg(unix)]
fn apply_limits(cmd: &mut Command, limits: &Limits) {
    let memory = limits.memory_bytes;
    let data = limits.data_bytes;
    let fsize = limits.file_bytes;
    let cpu = limits.cpu_secs;
    let nice = limits.low_priority;
    // SAFETY: the closure runs in the forked child before exec and only
    // calls async-signal-safe functions (setrlimit, setpriority, open, write,
    // close) on memory prepared before the fork.
    unsafe {
        cmd.pre_exec(move || {
            let set = |resource, bytes: u64| {
                let lim = libc::rlimit {
                    rlim_cur: bytes as libc::rlim_t,
                    rlim_max: bytes as libc::rlim_t,
                };
                libc::setrlimit(resource, &lim);
            };
            if let Some(bytes) = memory {
                set(libc::RLIMIT_AS, bytes);
            }
            if let Some(bytes) = data {
                set(libc::RLIMIT_DATA, bytes);
            }
            if let Some(bytes) = fsize {
                set(libc::RLIMIT_FSIZE, bytes);
            }
            #[cfg(target_os = "linux")]
            {
                let path = c"/proc/self/oom_score_adj";
                let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd >= 0 {
                    libc::write(fd, b"1000".as_ptr().cast(), 4);
                    libc::close(fd);
                }
            }
            if let Some(secs) = cpu {
                let lim = libc::rlimit {
                    rlim_cur: secs as libc::rlim_t,
                    rlim_max: secs.saturating_add(5) as libc::rlim_t,
                };
                libc::setrlimit(libc::RLIMIT_CPU, &lim);
            }
            if nice {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn apply_limits(_cmd: &mut Command, _limits: &Limits) {}

/// A running child whose whole process group is killed on drop.
pub struct Supervised {
    child: Child,
    tool: String,
    pgid: Option<i32>,
}

impl Supervised {
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// Kills the process group now (also done on drop).
    pub fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            // SAFETY: plain syscall; a stale group id at worst hits nothing
            // (the group is ours until every member has been reaped).
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Spawns `cmd` under `limits` (the timeout is the caller's business for
/// long-running streams). Dropping the result kills the process group.
pub fn spawn(mut cmd: Command, limits: &Limits) -> Result<Supervised, ToolError> {
    let tool = tool_name(&cmd);
    apply_limits(&mut cmd, limits);
    let child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ToolError::Missing(tool.clone())
        } else {
            ToolError::Io {
                tool: tool.clone(),
                source: e,
            }
        }
    })?;
    let pgid = child.id().map(|id| id as i32);
    Ok(Supervised { child, tool, pgid })
}

/// Runs `cmd` to completion under `limits`, collecting stdout (up to 16 MiB)
/// and the tail of stderr. Completion is the child's exit, not the end of its
/// pipes: a helper it forked may keep them open, so after the exit the pipes
/// get a short grace period and then the group is killed. A non-zero exit is
/// [`ToolError::Failed`], death by a signal [`ToolError::Killed`].
pub async fn run(cmd: Command, limits: &Limits) -> Result<Output, ToolError> {
    use std::sync::{Arc, Mutex};
    let mut sup = spawn(cmd, limits)?;
    let tool = sup.tool.clone();
    let out_buf = Arc::new(Mutex::new(Vec::new()));
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let mut drains = Vec::new();
    if let Some(mut s) = sup.child.stdout.take() {
        let buf = out_buf.clone();
        drains.push(tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            loop {
                match s.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut b = buf.lock().expect("stdout buffer");
                        // Keep reading past the cap so the child never blocks
                        // on a full pipe; just stop storing.
                        if b.len() < STDOUT_MAX {
                            let room = STDOUT_MAX - b.len();
                            b.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
        }));
    }
    if let Some(mut s) = sup.child.stderr.take() {
        let buf = err_buf.clone();
        drains.push(tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            loop {
                match s.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut b = buf.lock().expect("stderr buffer");
                        b.extend_from_slice(&chunk[..n]);
                        if b.len() > STDERR_TAIL * 2 {
                            let cut = b.len() - STDERR_TAIL;
                            b.drain(..cut);
                        }
                    }
                }
            }
        }));
    }
    let status = match limits.timeout {
        Some(t) => match tokio::time::timeout(t, sup.child.wait()).await {
            Ok(r) => r,
            Err(_) => {
                sup.kill();
                for d in &drains {
                    d.abort();
                }
                return Err(ToolError::Timeout {
                    tool,
                    secs: t.as_secs(),
                });
            }
        },
        None => sup.child.wait().await,
    };
    // Give the pipes a moment to deliver what was written before the exit,
    // then kill whatever is left in the group (which closes the pipes).
    let grace = async {
        for d in &mut drains {
            let _ = d.await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(1), grace)
        .await
        .is_err()
    {
        sup.kill();
        for d in &drains {
            d.abort();
        }
    }
    sup.kill();
    let status = status.map_err(|e| ToolError::Io {
        tool: tool.clone(),
        source: e,
    })?;
    let out = std::mem::take(&mut *out_buf.lock().expect("stdout buffer"));
    let err = std::mem::take(&mut *err_buf.lock().expect("stderr buffer"));
    if !status.success() {
        let tail = String::from_utf8_lossy(&err);
        let tail = tail.trim();
        let mut cut = tail.len().saturating_sub(STDERR_TAIL);
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        let stderr = tail[cut..].to_string();
        let status_text = status.to_string();
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if status.signal().is_some() {
                return Err(ToolError::Killed {
                    tool,
                    status: status_text,
                    stderr,
                });
            }
        }
        return Err(ToolError::Failed {
            tool,
            status: status_text,
            stderr,
        });
    }
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}

/// Runs `program args...` and returns the first non-empty line of its
/// output, for version detection. Times out after 15 s.
pub async fn first_line(program: &str, args: &[&str]) -> Result<String, ToolError> {
    let mut cmd = command(program);
    cmd.args(args);
    let out = run(
        cmd,
        &Limits {
            timeout: Some(Duration::from_secs(15)),
            ..Limits::default()
        },
    )
    .await?;
    let text = if out.stdout.iter().any(|b| !b.is_ascii_whitespace()) {
        out.stdout
    } else {
        out.stderr
    };
    Ok(String::from_utf8_lossy(&text)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_and_reports_failures() {
        let out = first_line("sh", &["-c", "echo '  hello'; echo world"])
            .await
            .unwrap();
        assert_eq!(out, "hello");
        let mut cmd = command("sh");
        cmd.args(["-c", "echo oops >&2; exit 3"]);
        match run(cmd, &Limits::default()).await {
            Err(ToolError::Failed { stderr, .. }) => assert_eq!(stderr, "oops"),
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(matches!(
            first_line("keepnet-no-such-tool", &[]).await,
            Err(ToolError::Missing(_))
        ));
    }

    #[tokio::test]
    async fn timeout_kills_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("grandchild-ran");
        let mut cmd = command("sh");
        // A forked helper that would outlive its parent if only the parent
        // were killed.
        cmd.arg("-c").arg(format!(
            "(sleep 1; touch '{}') & sleep 30",
            marker.display()
        ));
        let limits = Limits {
            timeout: Some(Duration::from_millis(200)),
            ..Limits::default()
        };
        let started = std::time::Instant::now();
        assert!(matches!(
            run(cmd, &limits).await,
            Err(ToolError::Timeout { .. })
        ));
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker.exists(), "the forked helper was killed too");
    }

    #[tokio::test]
    async fn a_helper_holding_the_pipes_does_not_turn_success_into_a_timeout() {
        let mut cmd = command("sh");
        // The helper inherits stdout and outlives the main process.
        cmd.args(["-c", "sleep 30 & echo done"]);
        let limits = Limits {
            timeout: Some(Duration::from_secs(10)),
            ..Limits::default()
        };
        let started = std::time::Instant::now();
        let out = run(cmd, &limits).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn death_by_signal_is_killed_not_failed() {
        let mut cmd = command("sh");
        cmd.args(["-c", "kill -KILL $$"]);
        assert!(matches!(
            run(cmd, &Limits::default()).await,
            Err(ToolError::Killed { .. })
        ));
    }

    #[tokio::test]
    async fn file_size_limit_applies() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = command("sh");
        cmd.arg("-c").arg(format!(
            "head -c 200000 /dev/zero > '{}'",
            dir.path().join("big").display()
        ));
        let limits = Limits {
            file_bytes: Some(65536),
            ..Limits::default()
        };
        assert!(run(cmd, &limits).await.is_err());
        let len = std::fs::metadata(dir.path().join("big")).unwrap().len();
        assert!(len <= 65536, "{len}");
    }

    #[tokio::test]
    async fn memory_limit_applies() {
        let mut cmd = command("sh");
        cmd.args(["-c", "ulimit -v"]);
        let out = run(
            cmd,
            &Limits {
                memory_bytes: Some(512 * 1024 * 1024),
                ..Limits::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "524288");
    }
}
