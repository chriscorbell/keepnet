//! macOS: a LaunchAgent in the user's login session. Running there is what
//! lets the agent use the user's Full Disk Access grant.

use super::common::{join, path_str, xml_escape};
use super::{
    Context, InstallRequest, Plan, PlannedCommand, PlannedFile, Platform, UninstallRequest,
    enroll_first,
};
use anyhow::{Result, bail};
use std::path::PathBuf;

pub const LABEL: &str = "keepnet.agent";

/// `sh -c` script: `$1` is the user ID, `$2` the plist path. Tries
/// `launchctl bootstrap` up to 10 times, a second apart.
const BOOTSTRAP_RETRY: &str = "i=0; until launchctl bootstrap \"gui/$1\" \"$2\"; do i=$((i+1)); [ \"$i\" -ge 10 ] && exit 1; sleep 1; done";

fn home(ctx: &Context) -> Result<String> {
    path_str(&ctx.home)
}

fn plist_path(home: &str) -> String {
    join(
        Platform::MacOs,
        home,
        &["Library", "LaunchAgents", "keepnet.agent.plist"],
    )
}

fn uid(ctx: &Context) -> Result<u32> {
    match ctx.uid {
        Some(uid) => Ok(uid),
        None => bail!("cannot tell the numeric ID of this user"),
    }
}

fn check_root(ctx: &Context, allow_root: bool, plan: &mut Plan, verb: &str) -> Result<()> {
    if !ctx.is_elevated {
        return Ok(());
    }
    if !allow_root {
        bail!(
            "running as root (sudo). The agent is a LaunchAgent that belongs to a login user, \
             and it needs that user's Full Disk Access grant. {verb} it as your normal user, \
             without sudo (--allow-root installs it for root, not recommended)"
        );
    }
    plan.warnings.push(
        "Installing the agent for root. The hub can then read and write everything on this \
         machine. A LaunchAgent for root is unusual and may not start; use your normal account \
         instead unless you need this."
            .to_string(),
    );
    Ok(())
}

pub(crate) fn plist_text(binary: &str, config: &str, log: &str) -> String {
    let args: String = [binary, "run", "--config", config]
        .iter()
        .map(|a| format!("        <string>{}</string>\n", xml_escape(a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
        log = xml_escape(log)
    )
}

pub(crate) fn plan_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    let mut plan = Plan::default();
    check_root(ctx, req.allow_root, &mut plan, "Run")?;
    let uid = uid(ctx)?;
    let home = home(ctx)?;
    let config_path = config.map(str::to_string).unwrap_or_else(|| {
        join(
            Platform::MacOs,
            &home,
            &["Library", "Application Support", "keepnet", "agent.toml"],
        )
    });
    let log = join(
        Platform::MacOs,
        &home,
        &["Library", "Logs", "keepnet-agent.log"],
    );
    let plist = plist_path(&home);
    plan.summary = format!(
        "Installed the Keepnet agent as a LaunchAgent running as {}.",
        ctx.user
    );
    plan.files.push(PlannedFile {
        path: PathBuf::from(&plist),
        contents: plist_text(binary, &config_path, &log),
        mode: Some(0o644),
        encoding: Default::default(),
    });
    let domain = format!("gui/{uid}");
    if req.start {
        plan.commands.push(
            PlannedCommand::new("launchctl", &["bootout", &format!("{domain}/{LABEL}")])
                .ignoring_failure(),
        );
        // launchd removes a booted-out job asynchronously, so an immediate
        // bootstrap can fail with "Input/output error". Retry for a few
        // seconds. The values are passed as positional arguments, never
        // spliced into the script, so any path is safe.
        plan.commands.push(PlannedCommand::new(
            "/bin/sh",
            &["-c", BOOTSTRAP_RETRY, "sh", &uid.to_string(), &plist],
        ));
    } else {
        plan.notes.push(format!(
            "Not started: it starts at your next login, or now with: launchctl bootstrap {domain} {}",
            super::quote_arg(&plist, false)
        ));
    }
    plan.notes.push(format!(
        "Logs: {log}\n\
         \n\
         Full Disk Access: without it macOS blocks the agent from Desktop, Documents, \
         Downloads and other protected folders, so they show up empty or unreadable. To grant it:\n\
         \x20 1. Open System Settings > Privacy & Security > Full Disk Access.\n\
         \x20 2. Click \"+\", press Cmd+Shift+G in the file picker, paste {binary}, click Open.\n\
         \x20 3. Turn the switch on for keepnet-agent.\n\
         \x20 4. Restart the agent: launchctl kickstart -k {domain}/{LABEL}\n\
         Replacing the binary (an upgrade) can need the grant again. `keepnet-agent doctor` checks it."
    ));
    if !(ctx.exists)(std::path::Path::new(&config_path)) {
        plan.blockers
            .push(enroll_first(&config_path, req.config_path.is_some(), None));
    }
    Ok(plan)
}

pub(crate) fn plan_uninstall(ctx: &Context, _req: &UninstallRequest) -> Result<Plan> {
    let mut plan = Plan::default();
    // Uninstalling as root is allowed: it only removes what install made.
    let uid = uid(ctx)?;
    let home = home(ctx)?;
    plan.summary = "Removed the Keepnet agent's LaunchAgent.".to_string();
    plan.before.push(
        PlannedCommand::new("launchctl", &["bootout", &format!("gui/{uid}/{LABEL}")])
            .ignoring_failure(),
    );
    plan.remove.push(PathBuf::from(plist_path(&home)));
    let dir = join(
        Platform::MacOs,
        &home,
        &["Library", "Application Support", "keepnet"],
    );
    plan.notes.push(format!(
        "The config file stays: {dir}/agent.toml. (If you enrolled with another --config path, \
         that file stays too.) To remove the agent's config and data as well, delete the folder \
         {dir}. The log {} stays too.",
        join(
            Platform::MacOs,
            &home,
            &["Library", "Logs", "keepnet-agent.log"]
        )
    ));
    Ok(plan)
}
