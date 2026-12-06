//! Windows: a per-user startup task by default, or a Windows service with
//! `--service` (needs Administrator and the account the service runs as).

use super::common::{join, parent, platform_path, win_quote, xml_escape};
use super::{
    Context, FileEncoding, InstallRequest, Plan, PlannedCommand, PlannedCopy, PlannedFile,
    Platform, StopAgents, UninstallRequest, UpgradeRequest, enroll_first, same_path,
};
use crate::status::STATUS_FILE;
use anyhow::{Result, bail};
use std::path::PathBuf;
use std::time::Duration;

pub const TASK_NAME: &str = "Keepnet Agent";
pub const SERVICE_NAME: &str = "keepnet-agent";
const CONHOST: &str = "%SystemRoot%\\System32\\conhost.exe";
/// How long to wait for running agents to exit, after they were terminated,
/// before failing.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a service that was asked to stop (`sc.exe stop` returns at once)
/// gets to exit on its own before its process is terminated: killing it while
/// the Service Control Manager still thinks it runs makes the manager restart
/// it (the service's failure actions).
const SERVICE_STOP_GRACE: Duration = Duration::from_secs(20);

fn local_app_data(ctx: &Context) -> Result<String> {
    match &ctx.local_app_data {
        Some(p) => platform_path(Platform::Windows, p),
        None => Ok(join(
            Platform::Windows,
            &platform_path(Platform::Windows, &ctx.home)?,
            &["AppData", "Local"],
        )),
    }
}

fn app_data(ctx: &Context) -> Result<String> {
    match &ctx.app_data {
        Some(p) => platform_path(Platform::Windows, p),
        None => Ok(join(
            Platform::Windows,
            &platform_path(Platform::Windows, &ctx.home)?,
            &["AppData", "Roaming"],
        )),
    }
}

fn task_xml_path(ctx: &Context) -> Result<String> {
    Ok(join(
        Platform::Windows,
        &local_app_data(ctx)?,
        &["keepnet", "keepnet-agent-task.xml"],
    ))
}

/// The default config file, `%APPDATA%\\keepnet\\agent.toml`.
fn default_config(ctx: &Context) -> Result<String> {
    Ok(join(
        Platform::Windows,
        &app_data(ctx)?,
        &["keepnet", "agent.toml"],
    ))
}

/// The binary and config an existing install runs, read from its definition.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Existing {
    binary: String,
    config: Option<String>,
}

/// The existing startup task's binary and config: the task XML an earlier
/// `install` wrote. `None` when there is none or it isn't one of ours.
fn existing_task(ctx: &Context) -> Option<Existing> {
    let xml_path = task_xml_path(ctx).ok()?;
    let xml = (ctx.read_text)(std::path::Path::new(&xml_path))?;
    parse_task_xml(&xml)
}

/// The existing Windows service's binary and config, from its command line.
fn existing_service(ctx: &Context) -> Option<Existing> {
    parse_service_command_line(ctx.service_command_line.as_deref()?)
}

/// The binary and config in a task XML's `<Arguments>`:
/// `--headless "<binary>" run --config "<config>" --log-file "<log>"`.
fn parse_task_xml(xml: &str) -> Option<Existing> {
    let start = xml.find("<Arguments>")? + "<Arguments>".len();
    let end = start + xml[start..].find("</Arguments>")?;
    let args = split_command_line(&xml_unescape(&xml[start..end]));
    let run = args.iter().position(|a| a == "run")?;
    let binary = args.get(run.checked_sub(1)?)?.clone();
    if binary.starts_with("--") {
        return None;
    }
    Some(Existing {
        binary,
        config: arg_after(&args, "--config"),
    })
}

/// The binary and config in a service's command line:
/// `"<binary>" service --config "<config>" --log-file "<log>"`.
fn parse_service_command_line(line: &str) -> Option<Existing> {
    let args = split_command_line(line);
    let binary = args.first()?.clone();
    if binary.is_empty() {
        return None;
    }
    Some(Existing {
        binary,
        config: arg_after(&args, "--config"),
    })
}

fn arg_after(args: &[String], flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    args.get(i + 1).cloned()
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Splits a Windows command line into arguments the way `CommandLineToArgvW`
/// does: whitespace separates, double quotes group, a backslash run before a
/// quote halves (an odd run makes the quote literal), other backslashes are
/// literal.
fn split_command_line(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut backslashes = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    backslashes += 1;
                }
                in_arg = true;
                if chars.peek() == Some(&'"') {
                    cur.extend(std::iter::repeat_n('\\', backslashes / 2));
                    if backslashes % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', backslashes));
                }
            }
            '"' => {
                in_arg = true;
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if in_arg {
                    args.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            c => {
                in_arg = true;
                cur.push(c);
            }
        }
    }
    if in_arg {
        args.push(cur);
    }
    args
}

/// What to stop before `binaries` or their config's agent are replaced or
/// unregistered: the agent named in the status file next to `config`, and
/// every process running one of `binaries` (each listed once). `grace` is how
/// long to wait for them to exit on their own first (see [`StopAgents::grace`]).
fn stop_step(config: Option<&str>, binaries: &[&str], grace: Duration) -> StopAgents {
    let mut list: Vec<PathBuf> = Vec::new();
    for b in binaries {
        if !list
            .iter()
            .any(|x| same_path(Platform::Windows, &x.to_string_lossy(), b))
        {
            list.push(PathBuf::from(b));
        }
    }
    StopAgents {
        status_file: config.map(|c| {
            PathBuf::from(join(
                Platform::Windows,
                &parent(Platform::Windows, c),
                &[STATUS_FILE],
            ))
        }),
        binaries: list,
        grace,
        timeout: STOP_TIMEOUT,
    }
}

/// `DOMAIN\user`, as Task Scheduler wants it: the domain and name of the
/// account's token (`Context::detect`), which for a local account is the
/// computer name. Environment variables play no part: over SSH `%USERDOMAIN%`
/// is `WORKGROUP`, which `schtasks` can't map to a SID.
fn task_user_id(ctx: &Context) -> String {
    match &ctx.user_domain {
        Some(d) => format!("{d}\\{}", ctx.user),
        None => ctx.user.clone(),
    }
}

pub(crate) fn task_xml(user_id: &str, binary: &str, config: &str, log: &str) -> Result<String> {
    let user_id = xml_escape(user_id);
    let arguments = xml_escape(&format!(
        "--headless {} run --config {} --log-file {}",
        win_quote(binary)?,
        win_quote(config)?,
        win_quote(log)?
    ));
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Serves this machine's files to a Keepnet hub.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user_id}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_id}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{conhost}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        conhost = xml_escape(CONHOST)
    ))
}

pub(crate) fn plan_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    if req.service {
        service_install(ctx, req, binary, config)
    } else {
        if req.service_account.is_some() {
            bail!("--service-account only applies to --service");
        }
        task_install(ctx, req, binary, config)
    }
}

fn task_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    let config_path = match config {
        Some(c) => c.to_string(),
        None => join(
            Platform::Windows,
            &app_data(ctx)?,
            &["keepnet", "agent.toml"],
        ),
    };
    let log = join(
        Platform::Windows,
        &local_app_data(ctx)?,
        &["keepnet", "agent.log"],
    );
    let xml_path = task_xml_path(ctx)?;
    let mut plan = Plan {
        summary: format!(
            "Installed the Keepnet agent as the startup task \"{TASK_NAME}\" running as {}.",
            ctx.user
        ),
        files: vec![PlannedFile {
            path: PathBuf::from(&xml_path),
            contents: task_xml(&task_user_id(ctx), binary, &config_path, &log)?,
            mode: None,
            encoding: FileEncoding::Utf16LeBom,
        }],
        ..Plan::default()
    };
    // Stop a running copy so an upgrade starts the new binary. Ending the task
    // goes first: killing the agent before it would make the task's restart
    // policy start it again. It ends only conhost, though (the task runs the
    // agent under it), so the agent is stopped by name below, whichever binary
    // the existing task runs.
    plan.before
        .push(PlannedCommand::new("schtasks", &["/End", "/TN", TASK_NAME]).ignoring_failure());
    let mut binaries = vec![binary];
    let existing = existing_task(ctx);
    if let Some(e) = &existing {
        binaries.push(&e.binary);
    }
    plan.stop = Some(stop_step(Some(&config_path), &binaries, Duration::ZERO));
    plan.commands.push(PlannedCommand::new(
        "schtasks",
        &["/Create", "/TN", TASK_NAME, "/XML", &xml_path, "/F"],
    ));
    if req.start {
        plan.commands
            .push(PlannedCommand::new("schtasks", &["/Run", "/TN", TASK_NAME]));
    } else {
        plan.notes
            .push("Not started: it starts at your next sign-in.".to_string());
    }
    plan.notes.push(format!(
        "The agent starts when {} signs in, with no console window. Log: {log}",
        ctx.user
    ));
    if ctx.is_elevated {
        plan.warnings.push(
            "You are running as Administrator, but the task runs with standard rights (the \
             account's normal, non-elevated token), so the agent can't read files that only \
             administrators can. That is deliberate."
                .to_string(),
        );
    }
    if !(ctx.exists)(std::path::Path::new(&config_path)) {
        plan.blockers
            .push(enroll_first(&config_path, req.config_path.is_some(), None));
    }
    Ok(plan)
}

/// Accounts the service must not run as unless `--allow-root` is given: they
/// can read and write everything on the machine.
fn privileged_account(account: &str) -> bool {
    let a = account.trim().to_lowercase();
    let name = match a.split_once('@') {
        Some((user, _)) => user,
        None => a.rsplit('\\').next().unwrap_or(&a),
    };
    a == "localsystem"
        || a.starts_with("nt authority\\")
        || name == "administrator"
        || name == "system"
}

fn service_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    if !ctx.is_elevated {
        bail!(
            "--service needs Administrator: run this from an elevated terminal (Run as \
             administrator), or leave out --service for a startup task that needs no elevation"
        );
    }
    let Some(account) = req
        .service_account
        .as_deref()
        .filter(|a| !a.trim().is_empty())
    else {
        bail!(
            "--service needs --service-account <account>, the account the agent runs as, for \
             example --service-account .\\alice (never LocalSystem)"
        );
    };
    if account.contains('"') {
        bail!("{account:?} is not a valid account name");
    }
    if privileged_account(account) && !req.allow_root {
        bail!(
            "refusing to run the agent as {account}: the hub could then read and write every \
             file on this machine. Use a normal account such as .\\alice, or add --allow-root \
             if you really mean it"
        );
    }
    let Some(config_path) = config else {
        bail!(
            "--service needs --config <path>: the account's own profile folder can't be looked \
             up from here, so the config file's location must be explicit, for example \
             --config C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.toml"
        );
    };
    let config_dir = parent(Platform::Windows, config_path);
    let dir_name = config_dir.rsplit(['\\', '/']).next().unwrap_or_default();
    // The whole folder is handed to the service account (recursively), so it
    // must be the agent's own: never a profile, a drive root or a share.
    if !dir_name.eq_ignore_ascii_case("keepnet") {
        bail!(
            "the config file {config_path} must be in a folder named keepnet that holds only \
             the agent's files, for example \
             C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.toml: the service account is \
             given that whole folder"
        );
    }
    let log = join(Platform::Windows, &config_dir, &["agent.log"]);
    let bin_path = format!(
        "{} service --config {} --log-file {}",
        win_quote(binary)?,
        win_quote(config_path)?,
        win_quote(&log)?
    );
    let mut plan = Plan::default();
    // `sc.exe stop` returns before the service has stopped, so wait for the
    // agents themselves: the new binary's, and the existing service's.
    let mut binaries = vec![binary];
    let existing = existing_service(ctx);
    if let Some(e) = &existing {
        binaries.push(&e.binary);
    }
    // An existing service was asked to stop above and gets time to do so; a
    // fresh install has no service to wait for.
    let grace = if ctx.service_installed {
        SERVICE_STOP_GRACE
    } else {
        Duration::ZERO
    };
    plan.stop = Some(stop_step(Some(config_path), &binaries, grace));
    // `sc.exe create` fails with error 1073 on an existing service, so a
    // reinstall reconfigures it instead (and stops it first so the new binary
    // and config apply when it is started again).
    let verb = if ctx.service_installed {
        plan.summary = format!(
            "Updated the Keepnet agent's existing Windows service \"{SERVICE_NAME}\" to run as {account}."
        );
        plan.before
            .push(PlannedCommand::new("sc.exe", &["stop", SERVICE_NAME]).ignoring_failure());
        "config"
    } else {
        plan.summary = format!(
            "Installed the Keepnet agent as the Windows service \"{SERVICE_NAME}\" running as {account}."
        );
        "create"
    };

    // The config folder was made private to whoever ran `join`. Give the
    // service account full control so the service can read its config and
    // write its status and log, and keep the Administrators group (by SID, so
    // it works in every language) so an elevated reinstall can still reach
    // it. Then take the installing user off it, so it stays private to the
    // service account (what doctor checks, run as that account; it accepts
    // SYSTEM and Administrators). The removal comes second: the
    // Administrators entry keeps the elevated installer able to walk the tree.
    let grantee = icacls_account(account);
    plan.commands.push(PlannedCommand::new(
        "icacls.exe",
        &[
            &config_dir,
            "/grant:r",
            &format!("{grantee}:(OI)(CI)F"),
            &format!("{ADMINISTRATORS_SID}:(OI)(CI)F"),
            "/T",
        ],
    ));
    let installer = task_user_id(ctx);
    let same_account = same_account(ctx, account);
    if !same_account {
        plan.commands.push(PlannedCommand::new(
            "icacls.exe",
            &[&config_dir, "/remove:g", &installer, "/T"],
        ));
    }

    plan.commands.push(PlannedCommand::new(
        "sc.exe",
        &[
            verb,
            SERVICE_NAME,
            "binPath=",
            &bin_path,
            "start=",
            "auto",
            "obj=",
            account,
            "DisplayName=",
            "Keepnet Agent",
        ],
    ));
    plan.commands.push(PlannedCommand::new(
        "sc.exe",
        &[
            "description",
            SERVICE_NAME,
            "Serves this machine's files to a Keepnet hub.",
        ],
    ));
    plan.commands.push(PlannedCommand::new(
        "sc.exe",
        &[
            "failure",
            SERVICE_NAME,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/5000/restart/60000",
        ],
    ));
    let access = if same_account {
        format!("{grantee} and the Administrators group have full control of it.")
    } else {
        format!(
            "{grantee} and the Administrators group have full control of it, and {installer} \
             was removed from its access list, so it stays private to {grantee}."
        )
    };
    plan.notes.push(format!(
        "The service is {} not started: Windows needs the account's password first. \
         Open services.msc, double-click Keepnet Agent, choose the Log On tab, and enter the \
         password for {account} (the password is never put on a command line). Then start it \
         from there or with: sc.exe start {SERVICE_NAME}\n\
         The right to log on as a service is granted when you set the password in services.msc.\n\
         The config folder {config_dir} (the config file {config_path} and the log {log}) was \
         handed to the service account with icacls: {access} Run `keepnet-agent doctor` as that \
         account too, not as yourself, for example: runas /user:{account} \"\\\"{binary}\\\" \
         doctor --config \\\"{config_path}\\\"\"\n\
         Log: {log}",
        if ctx.service_installed {
            "updated and stopped, and is"
        } else {
            "created but"
        }
    ));
    if ctx.service_installed {
        plan.notes.push(
            "`sc.exe config` with obj= clears the stored password, so enter the password again \
             in services.msc before starting the service."
                .to_string(),
        );
    }
    if privileged_account(account) {
        plan.warnings.push(format!(
            "The agent will run as {account}. The hub can then read and write everything on \
             this machine."
        ));
    }
    if !(ctx.exists)(std::path::Path::new(config_path)) {
        plan.blockers.push(enroll_first(config_path, true, None));
    }
    Ok(plan)
}

/// The built-in Administrators group, as `icacls` takes a SID.
const ADMINISTRATORS_SID: &str = "*S-1-5-32-544";

/// The account name as `icacls` wants it: the service manager's `LocalSystem`
/// and `NT AUTHORITY\NetworkService` spellings aren't account names.
fn icacls_account(account: &str) -> String {
    let a = account.trim();
    match a.to_lowercase().as_str() {
        "localsystem" => "SYSTEM".to_string(),
        "nt authority\\networkservice" => "NT AUTHORITY\\NETWORK SERVICE".to_string(),
        "nt authority\\localservice" => "NT AUTHORITY\\LOCAL SERVICE".to_string(),
        _ => a.to_string(),
    }
}

/// Whether `account` is the account running the installer (so there is
/// nobody to remove from the config folder's access list).
fn same_account(ctx: &Context, account: &str) -> bool {
    let a = account.trim().to_lowercase();
    let (domain, name) = match a.rsplit_once('\\') {
        Some((d, n)) => (Some(d), n),
        None => (None, a.as_str()),
    };
    if name != ctx.user.to_lowercase() {
        return false;
    }
    match domain {
        None | Some(".") => true,
        Some(d) => ctx
            .user_domain
            .as_deref()
            .is_some_and(|ud| ud.to_lowercase() == d),
    }
}

pub(crate) fn plan_uninstall(ctx: &Context, req: &UninstallRequest) -> Result<Plan> {
    if req.service {
        if !ctx.is_elevated {
            bail!("--service needs Administrator: run this from an elevated terminal");
        }
        let mut plan = Plan {
            summary: format!("Removed the Keepnet agent's Windows service \"{SERVICE_NAME}\"."),
            ..Plan::default()
        };
        plan.before
            .push(PlannedCommand::new("sc.exe", &["stop", SERVICE_NAME]).ignoring_failure());
        // `sc.exe stop` returns before the service has stopped.
        if let Some(e) = existing_service(ctx) {
            plan.stop = Some(stop_step(
                e.config.as_deref(),
                &[&e.binary],
                SERVICE_STOP_GRACE,
            ));
        }
        plan.commands
            .push(PlannedCommand::new("sc.exe", &["delete", SERVICE_NAME]));
        plan.notes.push(
            "The config file and the log stay where you put them. Delete them by hand for a full \
             cleanup."
                .to_string(),
        );
        return Ok(plan);
    }
    let xml_path = task_xml_path(ctx)?;
    let mut plan = Plan {
        summary: format!("Removed the Keepnet agent's startup task \"{TASK_NAME}\"."),
        remove: vec![PathBuf::from(xml_path)],
        ..Plan::default()
    };
    plan.before
        .push(PlannedCommand::new("schtasks", &["/End", "/TN", TASK_NAME]).ignoring_failure());
    plan.before.push(
        PlannedCommand::new("schtasks", &["/Delete", "/TN", TASK_NAME, "/F"]).ignoring_failure(),
    );
    // Ending the task ended only conhost; stop the agent itself.
    let existing = existing_task(ctx);
    let config = match existing.as_ref().and_then(|e| e.config.clone()) {
        Some(c) => c,
        None => default_config(ctx)?,
    };
    let binaries: Vec<&str> = existing.iter().map(|e| e.binary.as_str()).collect();
    plan.stop = Some(stop_step(Some(&config), &binaries, Duration::ZERO));
    plan.notes.push(format!(
        "The config file stays: {config}. (If you enrolled with another --config path, that \
         file stays too.) The log {} stays too. To remove the agent's config and data as well, \
         delete the folder {}.",
        join(
            Platform::Windows,
            &local_app_data(ctx)?,
            &["keepnet", "agent.log"]
        ),
        parent(Platform::Windows, &config)
    ));
    Ok(plan)
}

/// `keepnet-agent upgrade` (see [`super::plan_upgrade`]): puts this binary where
/// the existing install's binary is and runs it again, keeping the config.
///
/// Both steps matter. The agents are stopped first (and waited for), so no old
/// agent keeps running beside the new one; and the binary is copied by moving
/// the old file aside and writing the new one in its place (`copy_binary`), so
/// a straggler that still has the file mapped (a process another account owns,
/// which can't be stopped from here) can't block the replacement. The aside
/// files (`<binary>.old`) are removed by the next upgrade.
pub(crate) fn plan_upgrade(ctx: &Context, req: &UpgradeRequest, binary: &str) -> Result<Plan> {
    if req.service {
        service_upgrade(ctx, req, binary)
    } else {
        task_upgrade(ctx, req, binary)
    }
}

/// The copy that puts `binary` at `installed`, unless it is that file.
fn copy_to(binary: &str, installed: &str) -> Vec<PlannedCopy> {
    if same_path(Platform::Windows, binary, installed) {
        return Vec::new();
    }
    vec![PlannedCopy {
        from: PathBuf::from(binary),
        to: PathBuf::from(installed),
        mode: None,
    }]
}

/// A definition that names a binary that isn't there (or a path that was
/// misread from it) must not make `upgrade` create a stray file at that path.
fn installed_binary_blocker(ctx: &Context, plan: &mut Plan, installed: &str, what: &str) {
    if !(ctx.exists)(std::path::Path::new(installed)) {
        plan.blockers.push(format!(
            "the installed binary {installed} named by the {what} is missing, so the existing \
             install can't be upgraded in place: run `keepnet-agent install` from the binary \
             you want to run"
        ));
    }
}

fn task_upgrade(ctx: &Context, req: &UpgradeRequest, binary: &str) -> Result<Plan> {
    let Some(existing) = existing_task(ctx) else {
        bail!(
            "no startup task from `keepnet-agent install` was found (looked for {}): run \
             `keepnet-agent install` first, or `keepnet-agent upgrade --service` for a Windows \
             service",
            task_xml_path(ctx)?
        );
    };
    let installed = platform_path(Platform::Windows, std::path::Path::new(&existing.binary))?;
    let config = match existing.config {
        Some(c) => c,
        None => default_config(ctx)?,
    };
    // The task is registered again as `install` would, with the installed
    // binary and config, so a task from an older release picks up changes too.
    let install = InstallRequest {
        binary: PathBuf::from(&installed),
        start: req.start,
        config_path: Some(PathBuf::from(&config)),
        ..InstallRequest::default()
    };
    let mut plan = task_install(ctx, &install, &installed, Some(&config))?;
    plan.copies = copy_to(binary, &installed);
    installed_binary_blocker(ctx, &mut plan, &installed, "startup task");
    plan.summary =
        format!("Upgraded the Keepnet agent at {installed} (startup task \"{TASK_NAME}\").");
    plan.notes.insert(
        0,
        if plan.copies.is_empty() {
            format!(
                "This is the installed binary ({installed}), so nothing was copied. The running \
                 agent was stopped and the task registered again, with the config {config} unchanged."
            )
        } else {
            format!(
                "The running agent was stopped, {binary} was copied over {installed} (the old file \
                 stays beside it as {installed}.old until the next upgrade), and the task was \
                 registered again, with the config {config} unchanged."
            )
        },
    );
    Ok(plan)
}

fn service_upgrade(ctx: &Context, req: &UpgradeRequest, binary: &str) -> Result<Plan> {
    if !ctx.is_elevated {
        bail!(
            "--service needs Administrator: run this from an elevated terminal (Run as \
             administrator), or leave out --service to upgrade the startup task"
        );
    }
    let Some(existing) = existing_service(ctx) else {
        bail!(
            "no Windows service \"{SERVICE_NAME}\" from `keepnet-agent install --service` was \
             found: run `keepnet-agent install --service` first, or leave out --service to \
             upgrade the startup task"
        );
    };
    let installed = platform_path(Platform::Windows, std::path::Path::new(&existing.binary))?;
    let mut plan = Plan {
        summary: format!(
            "Upgraded the Keepnet agent at {installed} (Windows service \"{SERVICE_NAME}\")."
        ),
        ..Plan::default()
    };
    // `sc.exe stop` returns before the service has stopped, so the agents are
    // stopped by name too (and waited for) before the binary is replaced.
    plan.before
        .push(PlannedCommand::new("sc.exe", &["stop", SERVICE_NAME]).ignoring_failure());
    plan.stop = Some(stop_step(
        existing.config.as_deref(),
        &[&installed],
        SERVICE_STOP_GRACE,
    ));
    plan.copies = copy_to(binary, &installed);
    installed_binary_blocker(ctx, &mut plan, &installed, "service");
    // Only the binary changes: the service's account, password and command
    // line stay as they are (`sc.exe config` would clear the stored password).
    if req.start {
        // Error 1056 ("already running") isn't a failure: the service manager
        // can have started the service again by itself (its failure actions)
        // between the stop and here.
        plan.commands
            .push(PlannedCommand::new("sc.exe", &["start", SERVICE_NAME]).ignoring_failure());
        plan.notes.push(format!(
            "A failure to start the service is not reported here (it may be running already): \
             check with `sc.exe query {SERVICE_NAME}`."
        ));
    } else {
        plan.notes.push(format!(
            "Not started: start it with `sc.exe start {SERVICE_NAME}`."
        ));
    }
    plan.notes.insert(
        0,
        if plan.copies.is_empty() {
            format!(
                "This is the installed binary ({installed}), so nothing was copied. The service \
                 was stopped and its account, password and settings stay as they were."
            )
        } else {
            format!(
                "The service was stopped, {binary} was copied over {installed} (the old file \
                 stays beside it as {installed}.old until the next upgrade), and the service's \
                 account, password and settings stay as they were."
            )
        },
    );
    Ok(plan)
}

/// The existing service's command line (its `lpBinaryPathName`), read from
/// the Service Control Manager; `None` when there is no service or it can't be
/// read. The API gives UTF-16 text, which `sc.exe qc` would turn into OEM
/// code-page text.
#[cfg(windows)]
pub(crate) fn query_service_command_line() -> Option<String> {
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
        QueryServiceConfigW, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_QUERY_CONFIG,
    };

    /// A service or manager handle, closed when dropped.
    struct Sc(SC_HANDLE);
    impl Drop for Sc {
        fn drop(&mut self) {
            // SAFETY: the handle came from a successful open and is closed once.
            unsafe { CloseServiceHandle(self.0) };
        }
    }

    let name: Vec<u16> = SERVICE_NAME.encode_utf16().chain(Some(0)).collect();
    // SAFETY: null machine and database names mean the local, active database.
    let manager = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return None;
    }
    let manager = Sc(manager);
    // SAFETY: `manager` is open and `name` is null-terminated.
    let service = unsafe { OpenServiceW(manager.0, name.as_ptr(), SERVICE_QUERY_CONFIG) };
    if service.is_null() {
        return None;
    }
    let service = Sc(service);
    // The first call only reports how many bytes the configuration needs (it
    // fails with ERROR_INSUFFICIENT_BUFFER).
    let mut needed = 0u32;
    // SAFETY: a zero-length buffer is allowed for the size query.
    unsafe { QueryServiceConfigW(service.0, std::ptr::null_mut(), 0, &mut needed) };
    // Eight-byte units keep the buffer aligned for QUERY_SERVICE_CONFIGW.
    if needed == 0 || needed > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let bytes = buf.len() * 8;
    // SAFETY: `buf` holds `bytes` writable bytes, at least what was asked for.
    let read = unsafe {
        QueryServiceConfigW(
            service.0,
            buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>(),
            bytes as u32,
            &mut needed,
        )
    };
    if read == 0 {
        return None;
    }
    // SAFETY: a successful call filled `buf` with a QUERY_SERVICE_CONFIGW whose
    // string pointers point into the same buffer.
    let config = unsafe { &*(buf.as_ptr().cast::<QUERY_SERVICE_CONFIGW>()) };
    let start = config.lpBinaryPathName;
    if start.is_null() {
        return None;
    }
    let base = buf.as_ptr() as usize;
    let end = base + bytes;
    let mut text = Vec::new();
    let mut at = start as usize;
    while at + 2 <= end && at >= base {
        // SAFETY: `at` is inside `buf` (checked above) and 2-byte aligned (the
        // string starts at a UTF-16 boundary).
        let unit = unsafe { (at as *const u16).read_unaligned() };
        if unit == 0 {
            break;
        }
        text.push(unit);
        at += 2;
    }
    let line = String::from_utf16_lossy(&text);
    (!line.trim().is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_split_like_windows_does() {
        assert_eq!(
            split_command_line(
                r#""C:\Program Files\x.exe" service --config "C:\Users\a b\agent.toml" --log-file "C:\l.log""#
            ),
            [
                r"C:\Program Files\x.exe",
                "service",
                "--config",
                r"C:\Users\a b\agent.toml",
                "--log-file",
                r"C:\l.log"
            ]
        );
        assert_eq!(split_command_line(r"a\b  c"), [r"a\b", "c"]);
        // A backslash run before a quote halves; an odd run quotes the quote.
        assert_eq!(split_command_line(r#""C:\dir\\" x"#), [r"C:\dir\", "x"]);
        assert_eq!(split_command_line(r#""C:\dir\" x"#), [r#"C:\dir" x"#]);
        assert_eq!(split_command_line(r#"a\\"b c" d"#), [r"a\b c", "d"]);
        assert_eq!(split_command_line(r#"a\"b c"#), [r#"a"b"#, "c"]);
        assert_eq!(split_command_line(r#""" x"#), ["", "x"]);
        assert!(split_command_line("   ").is_empty());
    }

    #[test]
    fn a_service_command_line_gives_the_binary_and_config() {
        let e = parse_service_command_line(
            r#""C:\Program Files\Keepnet\keepnet-agent.exe" service --config "C:\Users\alice\AppData\Roaming\keepnet\agent.toml" --log-file "C:\Users\alice\AppData\Roaming\keepnet\agent.log""#,
        )
        .unwrap();
        assert_eq!(e.binary, r"C:\Program Files\Keepnet\keepnet-agent.exe");
        assert_eq!(
            e.config.as_deref(),
            Some(r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml")
        );
        let bare = parse_service_command_line(r"C:\k\keepnet-agent.exe service").unwrap();
        assert_eq!(bare.binary, r"C:\k\keepnet-agent.exe");
        assert_eq!(bare.config, None);
        assert_eq!(parse_service_command_line("  "), None);
    }

    #[test]
    fn a_task_xml_gives_the_binary_and_config() {
        let xml = task_xml(
            r"EXAMPLE-PC\alice",
            r"C:\Program Files\Keepnet & Co\keepnet-agent.exe",
            r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml",
            r"C:\Users\alice\AppData\Local\keepnet\agent.log",
        )
        .unwrap();
        let e = parse_task_xml(&xml).unwrap();
        assert_eq!(e.binary, r"C:\Program Files\Keepnet & Co\keepnet-agent.exe");
        assert_eq!(
            e.config.as_deref(),
            Some(r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml")
        );
        assert_eq!(parse_task_xml("<Task/>"), None);
        assert_eq!(parse_task_xml("<Arguments>--headless</Arguments>"), None);
    }

    #[test]
    fn stop_steps_list_each_binary_once() {
        let s = stop_step(
            Some(r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml"),
            &[
                r"C:\k\keepnet-agent.exe",
                r"c:/K/keepnet-agent.EXE",
                r"D:\other.exe",
            ],
            Duration::from_secs(3),
        );
        assert_eq!(
            s.binaries,
            [
                PathBuf::from(r"C:\k\keepnet-agent.exe"),
                PathBuf::from(r"D:\other.exe")
            ]
        );
        assert_eq!(
            s.status_file,
            Some(PathBuf::from(
                r"C:\Users\alice\AppData\Roaming\keepnet\agent-status.json"
            ))
        );
        assert_eq!(s.timeout, STOP_TIMEOUT);
        assert_eq!(s.grace, Duration::from_secs(3));
    }
}
