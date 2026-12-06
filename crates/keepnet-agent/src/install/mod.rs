//! `keepnet-agent install` / `uninstall`: set the agent up as a service that
//! starts on its own (systemd, launchd, or a Windows task or service).
//!
//! Planning is pure: [`plan_install`] and [`plan_uninstall`] turn a
//! [`Context`] (everything the machine can tell us) and a request into a
//! [`Plan`] of files to write, files to remove and commands to run. Nothing
//! touches the machine until [`apply`]. That is what makes `--dry-run`
//! exact and lets the tests generate every OS's files on any host.

mod common;
mod linux;
mod macos;
mod win;
#[cfg(windows)]
mod winservice;

use anyhow::{Context as _, Result, bail};
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub use winservice::run_windows_service;

pub use win::{SERVICE_NAME, TASK_NAME};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }
}

/// Another account's login details, for Linux system units that run as a
/// user other than the one running the installer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub uid: u32,
    pub home: PathBuf,
}

/// Everything a plan depends on. [`Context::detect`] reads the real values;
/// tests build one by hand.
#[derive(Debug, Clone)]
pub struct Context {
    pub platform: Platform,
    /// The invoking user's home folder.
    pub home: PathBuf,
    /// The invoking user's login name (Windows: the account name without the
    /// domain).
    pub user: String,
    /// Numeric user ID (Unix).
    pub uid: Option<u32>,
    pub is_elevated: bool,
    /// The user who ran `sudo` (Unix), if any.
    pub sudo_user: Option<String>,
    pub xdg_config_home: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Windows).
    pub local_app_data: Option<PathBuf>,
    /// `%APPDATA%` (Windows).
    pub app_data: Option<PathBuf>,
    /// The domain of the invoking account (Windows), read from the process
    /// token's SID: the computer name for a local account. Never taken from
    /// `%USERDOMAIN%`, which a remote shell can set to anything (OpenSSH sets it
    /// to `WORKGROUP`).
    pub user_domain: Option<String>,
    /// Whether a path exists. Plans use it for the config file, the binary
    /// and the systemd linger marker.
    pub exists: fn(&Path) -> bool,
    /// Looks up another account by name (Unix; `None` when there is none).
    pub lookup_user: fn(&str) -> Option<UserInfo>,
    /// The numeric owner of a file (Unix; `None` when it doesn't exist or the
    /// platform has no such thing). Plans use it to catch a config file that
    /// the account the service runs as can't read.
    pub file_owner: fn(&Path) -> Option<u32>,
    /// Whether the Windows service `keepnet-agent` already exists (`sc.exe
    /// create` fails on an existing one, so a reinstall reconfigures it).
    pub service_installed: bool,
}

fn real_exists(p: &Path) -> bool {
    // A path this user may not look at (a Windows service's config folder
    // after the hand-off, for example) still exists.
    p.try_exists().unwrap_or(true)
}

fn no_lookup(_: &str) -> Option<UserInfo> {
    None
}

fn no_owner(_: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn unix_file_owner(p: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| m.uid())
}

/// True when `sc.exe query keepnet-agent` finds the service.
#[cfg(windows)]
fn windows_service_installed() -> bool {
    std::process::Command::new("sc.exe")
        .args(["query", SERVICE_NAME])
        .stdin(std::process::Stdio::null())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

impl Context {
    /// A context for `platform` with nothing special: not elevated, no
    /// optional values, the real file system, and no other accounts.
    pub fn new(platform: Platform, home: impl Into<PathBuf>, user: impl Into<String>) -> Self {
        Context {
            platform,
            home: home.into(),
            user: user.into(),
            uid: None,
            is_elevated: false,
            sudo_user: None,
            xdg_config_home: None,
            local_app_data: None,
            app_data: None,
            user_domain: None,
            exists: real_exists,
            lookup_user: no_lookup,
            file_owner: no_owner,
            service_installed: false,
        }
    }

    pub fn detect() -> Result<Self> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let abs_env = |k: &str| env(k).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = crate::sysuser::home_dir()
            .context("cannot find your home folder (is HOME or USERPROFILE set?)")?;
        // Windows: who this process is comes from its token, never from the
        // environment (`%USERNAME%` and `%USERDOMAIN%` are whatever the
        // launching shell says), and a failure is an error, not a guess.
        #[cfg(windows)]
        let account = crate::sysuser::current_account().context(
            "cannot tell which Windows account this is: reading the account of this process \
             failed",
        )?;
        #[cfg(windows)]
        let user = account.name.clone();
        #[cfg(not(windows))]
        let user = crate::sysuser::user_name()
            .or_else(|| env("USER"))
            .or_else(|| env("LOGNAME"))
            .context("cannot tell which user this is")?;
        let mut ctx = Context::new(Platform::current(), home, user);
        ctx.is_elevated = crate::sysuser::is_elevated();
        #[cfg(unix)]
        {
            // SAFETY: geteuid has no preconditions and cannot fail.
            ctx.uid = Some(unsafe { libc::geteuid() });
            ctx.sudo_user = env("SUDO_USER").filter(|u| u != "root");
            ctx.xdg_config_home = abs_env("XDG_CONFIG_HOME");
            ctx.lookup_user = unix_lookup_user;
            ctx.file_owner = unix_file_owner;
        }
        #[cfg(windows)]
        {
            ctx.local_app_data = abs_env("LOCALAPPDATA");
            ctx.app_data = abs_env("APPDATA");
            ctx.user_domain = account.domain;
            ctx.service_installed = windows_service_installed();
        }
        #[cfg(not(any(unix, windows)))]
        let _ = abs_env;
        Ok(ctx)
    }
}

#[cfg(unix)]
fn unix_lookup_user(name: &str) -> Option<UserInfo> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStringExt;
    let cname = CString::new(name).ok()?;
    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: zeroed passwd is a valid out-parameter for getpwnam_r.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: all pointers are valid for the duration of the call and the
        // buffer length is passed alongside.
        let rc = unsafe {
            libc::getpwnam_r(
                cname.as_ptr(),
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < (1 << 20) {
            let doubled = buf.len() * 2;
            buf.resize(doubled, 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        // SAFETY: on success pw_dir points to a NUL-terminated string in buf.
        let home = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes().to_vec();
        return Some(UserInfo {
            uid: pwd.pw_uid,
            home: PathBuf::from(std::ffi::OsString::from_vec(home)),
        });
    }
}

#[derive(Debug, Clone, Default)]
pub struct InstallRequest {
    pub binary: PathBuf,
    /// `None`: the target user's default config location.
    pub config_path: Option<PathBuf>,
    pub system: bool,
    pub user: Option<String>,
    pub service: bool,
    pub service_account: Option<String>,
    pub allow_root: bool,
    pub start: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UninstallRequest {
    pub system: bool,
    pub user: Option<String>,
    pub service: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileEncoding {
    #[default]
    Utf8,
    /// UTF-16 little-endian with a byte order mark (Windows task XML).
    Utf16LeBom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: PathBuf,
    pub contents: String,
    /// Unix permission bits; `None` leaves the default.
    pub mode: Option<u32>,
    pub encoding: FileEncoding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub ignore_failure: bool,
}

impl PlannedCommand {
    pub(crate) fn new(program: &str, args: &[&str]) -> Self {
        PlannedCommand {
            program: program.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            ignore_failure: false,
        }
    }

    pub(crate) fn ignoring_failure(mut self) -> Self {
        self.ignore_failure = true;
        self
    }
}

/// What an install or uninstall does. [`apply`] runs it in this order:
/// `before` commands, `files`, `remove`, `commands`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub summary: String,
    pub files: Vec<PlannedFile>,
    pub remove: Vec<PathBuf>,
    /// Commands that run before any file changes (stopping a service before
    /// its definition is removed).
    pub before: Vec<PlannedCommand>,
    pub commands: Vec<PlannedCommand>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    /// Problems that make a real run fail (for example, no config file yet).
    /// A dry run shows them as warnings; [`apply`] refuses to run.
    pub blockers: Vec<String>,
}

pub fn plan_install(ctx: &Context, req: &InstallRequest) -> Result<Plan> {
    let binary = common::platform_path(ctx.platform, &req.binary)?;
    if !common::is_abs(ctx.platform, &binary) {
        bail!("the agent binary path must be absolute: {binary}");
    }
    let config = match &req.config_path {
        Some(c) => {
            let c = common::platform_path(ctx.platform, c)?;
            if !common::is_abs(ctx.platform, &c) {
                bail!("the config path must be absolute: {c}");
            }
            Some(c)
        }
        None => None,
    };
    if req.service && ctx.platform != Platform::Windows {
        bail!("--service installs a Windows service; use it on Windows only");
    }
    if req.service_account.is_some() && !req.service {
        bail!("--service-account only applies to --service");
    }
    if req.user.is_some() && ctx.platform != Platform::Linux {
        bail!("--user only applies to a Linux system unit (--system)");
    }
    if req.system {
        match ctx.platform {
            Platform::Linux => {}
            Platform::MacOs => bail!(
                "--system is Linux only. On macOS the agent runs as a LaunchAgent in your login \
                 session, which is also what lets it use your Full Disk Access grant; system \
                 daemons aren't supported"
            ),
            Platform::Windows => bail!(
                "--system is Linux only. On Windows use --service (needs Administrator) for a \
                 Windows service, or no flag for a startup task"
            ),
        }
    }
    let mut plan = match ctx.platform {
        Platform::Linux => linux::plan_install(ctx, req, &binary, config.as_deref())?,
        Platform::MacOs => macos::plan_install(ctx, req, &binary, config.as_deref())?,
        Platform::Windows => win::plan_install(ctx, req, &binary, config.as_deref())?,
    };
    if common::looks_temporary(&binary) {
        plan.warnings.push(format!(
            "The binary is in a temporary-looking place ({binary}) and the service will point \
             there. If that file is deleted or moved, the agent stops starting. Move it \
             somewhere permanent and install from there."
        ));
    }
    if !(ctx.exists)(&req.binary) {
        plan.blockers
            .push(format!("the agent binary {binary} doesn't exist"));
    }
    Ok(plan)
}

pub fn plan_uninstall(ctx: &Context, req: &UninstallRequest) -> Result<Plan> {
    if req.service && ctx.platform != Platform::Windows {
        bail!("--service removes a Windows service; use it on Windows only");
    }
    if req.user.is_some() && ctx.platform != Platform::Linux {
        bail!("--user only applies to a Linux system unit (--system)");
    }
    if req.system {
        match ctx.platform {
            Platform::Linux => {}
            Platform::MacOs => bail!("--system is Linux only; macOS installs a LaunchAgent"),
            Platform::Windows => bail!("--system is Linux only; use --service on Windows"),
        }
    }
    match ctx.platform {
        Platform::Linux => linux::plan_uninstall(ctx, req),
        Platform::MacOs => macos::plan_uninstall(ctx, req),
        Platform::Windows => win::plan_uninstall(ctx, req),
    }
}

/// Carries out a plan: runs `before` commands, writes files, removes files,
/// then runs `commands`. Stops at the first failing command unless it is
/// marked `ignore_failure`.
pub fn apply(plan: &Plan) -> Result<()> {
    if let Some(blocker) = plan.blockers.first() {
        bail!("{blocker}");
    }
    for cmd in &plan.before {
        run_command(cmd)?;
    }
    for file in &plan.files {
        write_file(file)?;
    }
    for path in &plan.remove {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot remove {}", path.display())),
        }
    }
    for cmd in &plan.commands {
        run_command(cmd)?;
    }
    Ok(())
}

fn write_file(file: &PlannedFile) -> Result<()> {
    if let Some(dir) = file.path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let bytes: Vec<u8> = match file.encoding {
        FileEncoding::Utf8 => file.contents.clone().into_bytes(),
        FileEncoding::Utf16LeBom => {
            let mut out = vec![0xFF, 0xFE];
            for unit in file.contents.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(mode) = file.mode {
            options.mode(mode);
        }
    }
    let mut f = options
        .open(&file.path)
        .with_context(|| format!("cannot write {}", file.path.display()))?;
    std::io::Write::write_all(&mut f, &bytes)
        .with_context(|| format!("cannot write {}", file.path.display()))?;
    #[cfg(unix)]
    if let Some(mode) = file.mode {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file.path, std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("cannot set the mode of {}", file.path.display()))?;
    }
    Ok(())
}

fn run_command(cmd: &PlannedCommand) -> Result<()> {
    let line = command_line(cmd);
    let output = match std::process::Command::new(&cmd.program)
        .args(&cmd.args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(o) => o,
        Err(_) if cmd.ignore_failure => return Ok(()),
        Err(e) => bail!("cannot run `{line}`: {e}"),
    };
    if output.status.success() || cmd.ignore_failure {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        stderr.trim().to_string()
    };
    if detail.is_empty() {
        bail!("`{line}` failed ({})", output.status);
    }
    bail!("`{line}` failed ({}): {detail}", output.status)
}

fn is_windows_program(program: &str) -> bool {
    program.eq_ignore_ascii_case("schtasks") || program.to_ascii_lowercase().ends_with(".exe")
}

/// A command line quoted so it can be pasted into a shell: single quotes for
/// the Unix tools, double quotes for the Windows ones.
fn command_line(cmd: &PlannedCommand) -> String {
    let windows = is_windows_program(&cmd.program);
    let mut parts = vec![cmd.program.clone()];
    parts.extend(cmd.args.iter().map(|a| quote_arg(a, windows)));
    parts.join(" ")
}

fn quote_arg(arg: &str, windows: bool) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@%\\".contains(c));
    if plain {
        arg.to_string()
    } else if windows {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// Says exactly what was done (or, for a dry run, would be done).
pub fn render(plan: &Plan, dry_run: bool) -> String {
    let mut out = String::new();
    if dry_run {
        out.push_str("Dry run: nothing was changed.\n");
        out.push_str(&format!("Without --dry-run: {}\n", plan.summary));
    } else {
        out.push_str(&plan.summary);
        out.push('\n');
    }
    out.push('\n');
    let (ran, would_run) = ("Ran", "Would run");
    let run_verb = if dry_run { would_run } else { ran };
    for cmd in &plan.before {
        out.push_str(&format!("{run_verb} {}\n", command_line(cmd)));
    }
    for file in &plan.files {
        if dry_run {
            out.push_str(&format!("Would write {}:\n", file.path.display()));
            for line in file.contents.lines() {
                if line.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str("    ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
        } else {
            out.push_str(&format!("Wrote {}\n", file.path.display()));
        }
    }
    for path in &plan.remove {
        let verb = if dry_run { "Would remove" } else { "Removed" };
        out.push_str(&format!("{verb} {}\n", path.display()));
    }
    for cmd in &plan.commands {
        out.push_str(&format!("{run_verb} {}\n", command_line(cmd)));
    }
    if !plan.notes.is_empty() {
        out.push('\n');
        for note in &plan.notes {
            out.push_str(note);
            out.push('\n');
        }
    }
    let mut problems: Vec<String> = plan
        .warnings
        .iter()
        .map(|w| format!("Warning: {w}"))
        .collect();
    if dry_run {
        problems.extend(
            plan.blockers
                .iter()
                .map(|b| format!("Warning: a real run would stop here: {b}")),
        );
    }
    if !problems.is_empty() {
        out.push('\n');
        for p in problems {
            out.push_str(&p);
            out.push('\n');
        }
    }
    out
}

/// Message used by every planner when the config file is missing.
pub(crate) fn enroll_first(config: &str, explicit: bool, as_user: Option<&str>) -> String {
    let flag = if explicit {
        format!(" --config {}", quote_arg(config, false))
    } else {
        String::new()
    };
    let who = match as_user {
        Some(u) => format!(" (run it as {u})"),
        None => String::new(),
    };
    format!(
        "enroll first: keepnet-agent join <hub-url> --token <token>{flag}{who}; the config file {config} doesn't exist yet"
    )
}
