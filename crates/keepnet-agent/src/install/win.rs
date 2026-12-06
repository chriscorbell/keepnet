//! Windows: a per-user startup task by default, or a Windows service with
//! `--service` (needs Administrator and the account the service runs as).

use super::common::{join, parent, path_str, win_quote, xml_escape};
use super::{
    Context, FileEncoding, InstallRequest, Plan, PlannedCommand, PlannedFile, Platform,
    UninstallRequest, enroll_first,
};
use anyhow::{Result, bail};
use std::path::PathBuf;

pub const TASK_NAME: &str = "Keepnet Agent";
pub const SERVICE_NAME: &str = "keepnet-agent";
const CONHOST: &str = "%SystemRoot%\\System32\\conhost.exe";

fn local_app_data(ctx: &Context) -> Result<String> {
    match &ctx.local_app_data {
        Some(p) => path_str(p),
        None => Ok(join(
            Platform::Windows,
            &path_str(&ctx.home)?,
            &["AppData", "Local"],
        )),
    }
}

fn app_data(ctx: &Context) -> Result<String> {
    match &ctx.app_data {
        Some(p) => path_str(p),
        None => Ok(join(
            Platform::Windows,
            &path_str(&ctx.home)?,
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

/// `DOMAIN\user`, as Task Scheduler wants it.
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
    // Stop a running copy so an upgrade starts the new binary.
    plan.before
        .push(PlannedCommand::new("schtasks", &["/End", "/TN", TASK_NAME]).ignoring_failure());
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
    let log = join(
        Platform::Windows,
        &parent(Platform::Windows, config_path),
        &["agent.log"],
    );
    let bin_path = format!(
        "{} service --config {} --log-file {}",
        win_quote(binary)?,
        win_quote(config_path)?,
        win_quote(&log)?
    );
    let mut plan = Plan {
        summary: format!(
            "Installed the Keepnet agent as the Windows service \"{SERVICE_NAME}\" running as {account}."
        ),
        ..Plan::default()
    };
    plan.commands.push(PlannedCommand::new(
        "sc.exe",
        &[
            "create",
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
    plan.notes.push(format!(
        "The service is created but not started: Windows needs the account's password first. \
         Open services.msc, double-click Keepnet Agent, choose the Log On tab, and enter the \
         password for {account} (the password is never put on a command line). Then start it \
         from there or with: sc.exe start {SERVICE_NAME}\n\
         The account needs the config file {config_path} (enroll as that account with \
         keepnet-agent join, or pass --config when you do) and the right to log on as a \
         service (Windows grants it when you set the password in services.msc).\n\
         Log: {log}"
    ));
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
    let config = join(
        Platform::Windows,
        &app_data(ctx)?,
        &["keepnet", "agent.toml"],
    );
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
