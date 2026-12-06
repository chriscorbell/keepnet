//! macOS: a LaunchAgent in the user's login session. Running there is what
//! lets the agent use the user's Full Disk Access grant.
//!
//! The LaunchAgent doesn't run the agent directly but through a launcher (a
//! copy of the binary made once, see [`crate::launcher`]): macOS ties Full Disk
//! Access to the exact program it was given to, and counts a child's access
//! against the program launchd started, so the grant belongs to the launcher
//! and survives replacing the agent.
//!
//! `install` never opens anything on screen: it often runs over SSH or from a
//! script, and macOS settings opened behind someone's back are a surprise. The
//! closing notes say what Full Disk Access is for, which file to add (the
//! launcher) and the command that opens the right Settings pane, and the
//! agent picks the grant up by itself (see [`crate::tcc`]).

use super::common::{join, path_str, xml_escape};
use super::{
    Context, InstallRequest, Plan, PlannedCommand, PlannedCopy, PlannedFile, Platform,
    UninstallRequest, enroll_first,
};
use crate::launcher::{LAUNCHER_FILE, LAUNCHER_VERSION, LaunchScheme};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

pub const LABEL: &str = "keepnet.agent";

/// How to give Full Disk Access to a replaced launcher.
/// The launcher is a copy of the binary `install` is given, and it runs the
/// agent with the `launch` command, which older agents don't have.
const LAUNCHER_FROM: &str = "(With `--binary`, use a release that has the launcher: an older \
     agent has no `launch` command, so the agent would not start.)";

const REGRANT: &str = "in System Settings > Privacy & Security > Full Disk Access, remove the old \
     keepnet-agent-launcher entry and add it again.";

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

/// Where the launcher lives (see [`crate::launcher::launcher_path`]), as text
/// with macOS separators.
fn launcher_file(home: &str) -> String {
    join(
        Platform::MacOs,
        home,
        &["Library", "Application Support", "keepnet", LAUNCHER_FILE],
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

pub(crate) fn plist_text(launcher: &str, binary: &str, config: &str, log: &str) -> String {
    let args: String = [
        launcher, "launch", "--agent", binary, "--", "run", "--config", config,
    ]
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
    plan_with(ctx, req, binary, config, binary)
}

/// What `install` and `upgrade` share. `binary` is the agent the LaunchAgent
/// runs; `launcher_from` is the file a new launcher is copied from (the new
/// binary: on an upgrade `binary` still holds the old one when plans are made).
fn plan_with(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
    launcher_from: &str,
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
    let launcher = launcher_file(&home);
    plan.summary = format!(
        "Installed the Keepnet agent as a LaunchAgent running as {}.",
        ctx.user
    );
    // The launcher is copied only when there is none or it is older: replacing
    // it makes macOS forget the Full Disk Access grant, which belongs to it.
    let installed = (ctx.launcher_version)(Path::new(&launcher));
    let lead = match installed {
        Some(v) if v >= LAUNCHER_VERSION => format!(
            "The launcher {launcher} is current (version {v}) and stays as it is, so an existing \
             Full Disk Access grant stays too and there is nothing to do."
        ),
        Some(v) => {
            plan.warnings.push(format!(
                "The launcher {launcher} was replaced (version {v}, now {LAUNCHER_VERSION}), so \
                 Full Disk Access has to be granted again to {launcher}: {REGRANT}"
            ));
            format!("The launcher {launcher} holds the Full Disk Access grant.")
        }
        // A file is there, but it didn't say its version (it is not a launcher,
        // or it was too slow, or it could not be started). It is replaced, and
        // that costs the grant, so say so.
        None if (ctx.exists)(Path::new(&launcher)) => {
            plan.warnings.push(format!(
                "The launcher {launcher} was replaced: the existing file didn't answer as a \
                 launcher (`launcher-version` failed or took too long), so Full Disk Access has \
                 to be granted again to {launcher}: {REGRANT}"
            ));
            format!("The launcher {launcher} holds the Full Disk Access grant.")
        }
        None => {
            let was_direct = (ctx.read_text)(Path::new(&plist))
                .and_then(|text| crate::launcher::plist_program_arguments(&text))
                .and_then(|args| crate::launcher::parse_scheme(&args))
                .is_some_and(|scheme| matches!(scheme, LaunchScheme::Direct { .. }));
            if was_direct {
                format!(
                    "Moving to the launcher: grant Full Disk Access once more, to {launcher}; you \
                     can remove the old keepnet-agent entry. The launcher holds the grant from \
                     now on, so upgrading the agent keeps it."
                )
            } else {
                format!(
                    "Full Disk Access goes to the launcher, {launcher}: a copy of {launcher_from} \
                     that starts the agent and holds the grant, so upgrading the agent keeps it. \
                     {LAUNCHER_FROM}"
                )
            }
        }
    };
    if installed.is_none_or(|v| v < LAUNCHER_VERSION) {
        plan.copies.push(PlannedCopy {
            from: PathBuf::from(launcher_from),
            to: PathBuf::from(&launcher),
            mode: Some(0o755),
        });
    }
    plan.files.push(PlannedFile {
        path: PathBuf::from(&plist),
        contents: plist_text(&launcher, binary, &config_path, &log),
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
    let launcher_arg = super::quote_arg(&launcher, false);
    plan.notes.push(format!(
        "Logs: {log}\n\
         \n\
         {lead}\n\
         \n\
         Full Disk Access: macOS asks on screen before a program may open Desktop, Documents, \
         Downloads, iCloud Drive, other apps' data and network or removable volumes, and the \
         agent runs in the background with nobody to answer. So until you grant it Full Disk \
         Access, the agent skips those folders without asking: they aren't indexed, and \
         opening one in Keepnet says why. To grant it:\n\
         \x20 1. Open System Settings > Privacy & Security > Full Disk Access\n\
         \x20    (from a terminal: open \"x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles\").\n\
         \x20 2. Click \"+\", press Cmd+Shift+G in the file picker, paste {launcher}, click Open.\n\
         \x20    (To show the file in Finder instead: open -R {launcher_arg})\n\
         \x20 3. Turn the switch on for keepnet-agent-launcher.\n\
         The running agent notices within a minute and then indexes those folders; no restart \
         is needed. If it still hasn't after a few minutes, restart it: \
         launchctl kickstart -k {domain}/{LABEL}\n\
         `keepnet-agent doctor` checks it."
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
    let launcher = launcher_file(&home);
    plan.remove.push(PathBuf::from(&launcher));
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
    plan.notes.push(format!(
        "The launcher {launcher} is removed too. If you granted it Full Disk Access, its entry \
         can be removed in System Settings > Privacy & Security > Full Disk Access."
    ));
    Ok(plan)
}

/// `keepnet-agent upgrade` (see [`super::plan_upgrade`]): the install plan for
/// the binary and config the existing LaunchAgent runs, plus copying this
/// binary over that agent. The launcher is replaced only when it is missing or
/// older, so the Full Disk Access grant stays.
pub(crate) fn plan_upgrade(
    ctx: &Context,
    req: &super::UpgradeRequest,
    binary: &str,
) -> Result<Plan> {
    let home = home(ctx)?;
    let plist = plist_path(&home);
    let Some(text) = (ctx.read_text)(Path::new(&plist)) else {
        bail!(
            "no LaunchAgent from `keepnet-agent install` was found at {plist}; run \
             `keepnet-agent install`"
        );
    };
    let Some(scheme) = crate::launcher::plist_program_arguments(&text)
        .and_then(|args| crate::launcher::parse_scheme(&args))
    else {
        bail!(
            "the LaunchAgent at {plist} doesn't look like one `keepnet-agent install` wrote; run \
             `keepnet-agent install`"
        );
    };
    let installed = scheme.agent().to_string();
    let install = InstallRequest {
        binary: PathBuf::from(&installed),
        config_path: scheme.config().map(PathBuf::from),
        start: req.start,
        // The LaunchAgent is in the home of the account running this, so
        // `sudo upgrade` of an install made with --allow-root is that install.
        allow_root: ctx.is_elevated,
        ..InstallRequest::default()
    };
    let mut plan = plan_with(ctx, &install, &installed, scheme.config(), binary)?;
    plan.summary = format!(
        "Upgraded the Keepnet agent (a LaunchAgent running as {}).",
        ctx.user
    );
    // The agent first: if copying it fails, the launcher (and the grant that
    // belongs to it) is still untouched.
    if !super::same_path(Platform::MacOs, binary, &installed) {
        plan.copies.insert(
            0,
            PlannedCopy {
                from: PathBuf::from(binary),
                to: PathBuf::from(&installed),
                mode: Some(0o755),
            },
        );
    }
    // `--no-start` still means "replace the files and leave the agent stopped"
    // here, as on the other platforms: the loaded job would keep running the
    // old agent, and the `launchctl bootstrap` the note gives would fail while
    // the job is loaded.
    if !req.start {
        plan.before.push(
            PlannedCommand::new(
                "launchctl",
                &["bootout", &format!("gui/{}/{LABEL}", uid(ctx)?)],
            )
            .ignoring_failure(),
        );
    }
    Ok(plan)
}
