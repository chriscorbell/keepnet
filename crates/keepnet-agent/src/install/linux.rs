//! systemd: a user unit by default, a system unit that runs as a named user
//! with `--system` (or when run as root).

use super::common::{join, parent, path_str, systemd_word, valid_unix_user};
use super::{
    Context, InstallRequest, Plan, PlannedCommand, PlannedCopy, PlannedFile, Platform,
    UninstallRequest, enroll_first, quote_arg,
};
use anyhow::{Result, bail};
use std::path::PathBuf;

pub const UNIT_NAME: &str = "keepnet-agent.service";
const SYSTEM_UNIT_DIR: &str = "/etc/systemd/system";

/// The account a system unit runs as, with the folders that depend on it.
struct Target {
    name: String,
    uid: Option<u32>,
    home: String,
    /// Whether `XDG_CONFIG_HOME` applies (only for the invoking user).
    own_env: bool,
}

impl Target {
    fn config_dir(&self, ctx: &Context) -> String {
        match (&ctx.xdg_config_home, self.own_env) {
            (Some(xdg), true) => {
                path_str(xdg).unwrap_or_else(|_| join(Platform::Linux, &self.home, &[".config"]))
            }
            _ => join(Platform::Linux, &self.home, &[".config"]),
        }
    }

    fn default_config(&self, ctx: &Context) -> String {
        join(
            Platform::Linux,
            &self.config_dir(ctx),
            &["keepnet", "agent.toml"],
        )
    }
}

fn invoking_target(ctx: &Context) -> Result<Target> {
    Ok(Target {
        name: ctx.user.clone(),
        uid: ctx.uid,
        home: path_str(&ctx.home)?,
        own_env: true,
    })
}

/// Who a system unit runs as: `--user`, else the user who ran sudo.
fn system_target(
    ctx: &Context,
    user: Option<&str>,
    allow_root: bool,
    install: bool,
) -> Result<Option<Target>> {
    let name = match user {
        Some(u) => Some(u.to_string()),
        None => ctx.sudo_user.clone().filter(|u| u != "root"),
    };
    let name = match name {
        Some(n) => n,
        None if allow_root => "root".to_string(),
        None if install => bail!(
            "running as root with no user to run the agent as. Pass --user NAME, for example \
             `sudo keepnet-agent install --user alice` (the agent then runs as alice, not root), \
             or --allow-root to run it as root (not recommended: the hub could then read and \
             write every file on this machine)"
        ),
        None => return Ok(None),
    };
    if !valid_unix_user(&name) {
        bail!("{name:?} is not a valid user name");
    }
    if name == "root" && install && !allow_root {
        bail!(
            "refusing to run the agent as root: the hub could then read and write every file on \
             this machine. Use a normal account (--user NAME), or add --allow-root if you really \
             mean it"
        );
    }
    if name == ctx.user {
        return invoking_target(ctx).map(Some);
    }
    match (ctx.lookup_user)(&name) {
        Some(info) => Ok(Some(Target {
            name,
            uid: Some(info.uid),
            home: path_str(&info.home)?,
            own_env: false,
        })),
        None if install => bail!("there is no user named {name:?} on this machine"),
        None => Ok(None),
    }
}

fn exec_start(binary: &str, config: &str) -> Result<String> {
    Ok(format!(
        "{} run --config {}",
        systemd_word(binary)?,
        systemd_word(config)?
    ))
}

fn unit_text(exec: &str, run_as: Option<&str>) -> String {
    let mut unit = String::from(
        "[Unit]\nDescription=Keepnet agent\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\n",
    );
    if let Some(user) = run_as {
        unit.push_str(&format!("User={user}\n"));
    }
    unit.push_str(&format!(
        "ExecStart={exec}\nRestart=always\nRestartSec=5\nNice=10\n"
    ));
    if run_as.is_some() {
        unit.push_str("NoNewPrivileges=true\n");
    }
    unit.push_str("\n[Install]\n");
    unit.push_str(if run_as.is_some() {
        "WantedBy=multi-user.target\n"
    } else {
        "WantedBy=default.target\n"
    });
    unit
}

pub(crate) fn plan_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    if req.system || ctx.is_elevated {
        system_install(ctx, req, binary, config)
    } else {
        user_install(ctx, req, binary, config)
    }
}

fn user_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    if let Some(u) = &req.user
        && u != &ctx.user
    {
        bail!(
            "--user {u} only works with --system (needs root): sudo keepnet-agent install --system --user {u}"
        );
    }
    let me = invoking_target(ctx)?;
    let config_path = config
        .map(str::to_string)
        .unwrap_or_else(|| me.default_config(ctx));
    let unit_path = join(
        Platform::Linux,
        &me.config_dir(ctx),
        &["systemd", "user", UNIT_NAME],
    );
    let mut plan = Plan {
        summary: format!(
            "Installed the Keepnet agent as a systemd user service running as {}.",
            me.name
        ),
        files: vec![PlannedFile {
            path: PathBuf::from(&unit_path),
            contents: unit_text(&exec_start(binary, &config_path)?, None),
            mode: Some(0o644),
            encoding: Default::default(),
        }],
        ..Plan::default()
    };
    plan.commands.push(PlannedCommand::new(
        "systemctl",
        &["--user", "daemon-reload"],
    ));
    if req.start {
        // `enable --now` does nothing to a unit that is already running, so a
        // reinstall would keep running the old binary and config until reboot.
        plan.commands.push(PlannedCommand::new(
            "systemctl",
            &["--user", "enable", UNIT_NAME],
        ));
        plan.commands.push(PlannedCommand::new(
            "systemctl",
            &["--user", "restart", UNIT_NAME],
        ));
    } else {
        plan.commands.push(PlannedCommand::new(
            "systemctl",
            &["--user", "enable", UNIT_NAME],
        ));
        plan.notes.push(format!(
            "Start it now with: systemctl --user start {UNIT_NAME}"
        ));
    }
    let linger = format!("/var/lib/systemd/linger/{}", me.name);
    if (ctx.exists)(std::path::Path::new(&linger)) {
        plan.notes.push(format!(
            "Lingering is already enabled for {}, so the agent starts at boot and keeps \
             running after you log out.",
            me.name
        ));
    } else {
        plan.notes.push(format!(
            "User services stop when you log out and don't start at boot until you log in. On a \
             server or other headless machine, keep it running with: sudo loginctl enable-linger {}",
            me.name
        ));
    }
    plan.notes.push(format!(
        "Logs: journalctl --user -u {UNIT_NAME} -f. If systemctl --user can't connect to the \
         bus (for example after su), log in directly, or use a system unit: sudo keepnet-agent \
         install --system --user {}",
        me.name
    ));
    check_config(
        ctx,
        &mut plan,
        &config_path,
        req.config_path.is_some(),
        None,
        &me,
    );
    Ok(plan)
}

fn system_install(
    ctx: &Context,
    req: &InstallRequest,
    binary: &str,
    config: Option<&str>,
) -> Result<Plan> {
    if !ctx.is_elevated {
        bail!(
            "--system needs root: sudo keepnet-agent install --system --user {}",
            req.user.as_deref().unwrap_or("<name>")
        );
    }
    let target = match system_target(ctx, req.user.as_deref(), req.allow_root, true)? {
        Some(t) => t,
        None => bail!("cannot work out which user to run the agent as; pass --user NAME"),
    };
    let config_path = config
        .map(str::to_string)
        .unwrap_or_else(|| target.default_config(ctx));
    let unit_path = join(Platform::Linux, SYSTEM_UNIT_DIR, &[UNIT_NAME]);
    let mut plan = Plan {
        summary: format!(
            "Installed the Keepnet agent as a systemd system service running as {}.",
            target.name
        ),
        files: vec![PlannedFile {
            path: PathBuf::from(&unit_path),
            contents: unit_text(&exec_start(binary, &config_path)?, Some(&target.name)),
            mode: Some(0o644),
            encoding: Default::default(),
        }],
        ..Plan::default()
    };
    plan.commands
        .push(PlannedCommand::new("systemctl", &["daemon-reload"]));
    if req.start {
        plan.commands
            .push(PlannedCommand::new("systemctl", &["enable", UNIT_NAME]));
        plan.commands
            .push(PlannedCommand::new("systemctl", &["restart", UNIT_NAME]));
    } else {
        plan.commands
            .push(PlannedCommand::new("systemctl", &["enable", UNIT_NAME]));
        plan.notes
            .push(format!("Start it now with: systemctl start {UNIT_NAME}"));
    }
    plan.notes.push(format!(
        "The agent runs as {} and starts at boot. Logs: journalctl -u {UNIT_NAME} -f",
        target.name
    ));
    if target.name == "root" {
        plan.warnings.push(
            "The agent will run as root. The hub (and anyone with access to it) can then read \
             and write everything on this machine. Run it as a normal user unless you need this."
                .to_string(),
        );
    }
    let as_user = (target.name != ctx.user).then_some(target.name.as_str());
    check_config(
        ctx,
        &mut plan,
        &config_path,
        req.config_path.is_some(),
        as_user,
        &target,
    );
    Ok(plan)
}

fn check_config(
    ctx: &Context,
    plan: &mut Plan,
    config_path: &str,
    explicit: bool,
    as_user: Option<&str>,
    target: &Target,
) {
    let path = std::path::Path::new(config_path);
    if !(ctx.exists)(path) {
        plan.blockers
            .push(enroll_first(config_path, explicit, as_user));
        return;
    }
    // The config file is private to its owner (mode 0600), so a service that
    // runs as someone else can't read it.
    if let (Some(owner), Some(uid)) = ((ctx.file_owner)(path), target.uid)
        && owner != uid
    {
        let dir = parent(Platform::Linux, config_path);
        plan.blockers.push(format!(
            "the config file {config_path} belongs to user ID {owner}, but the agent will run \
             as {} (user ID {uid}) and the file is private to its owner, so it couldn't read \
             it. Hand the folder over with: sudo chown -R {} {} (or run `keepnet-agent join` as \
             {} to create the config there)",
            target.name,
            target.name,
            quote_arg(&dir, false),
            target.name
        ));
    }
}

pub(crate) fn plan_uninstall(ctx: &Context, req: &UninstallRequest) -> Result<Plan> {
    if req.system || ctx.is_elevated {
        if !ctx.is_elevated {
            bail!(
                "--system needs root: sudo keepnet-agent uninstall --system{}",
                req.user
                    .as_deref()
                    .map(|u| format!(" --user {u}"))
                    .unwrap_or_default()
            );
        }
        let unit_path = join(Platform::Linux, SYSTEM_UNIT_DIR, &[UNIT_NAME]);
        let mut plan = Plan {
            summary: format!(
                "Removed the Keepnet agent's systemd system service ({unit_path}). A systemd \
                 user service, if you have one, is separate and was not touched."
            ),
            remove: vec![PathBuf::from(&unit_path)],
            ..Plan::default()
        };
        plan.before.push(
            PlannedCommand::new("systemctl", &["disable", "--now", UNIT_NAME]).ignoring_failure(),
        );
        let who = match &ctx.sudo_user {
            Some(u) => format!("as {u}, without sudo"),
            None => "as that user, without sudo".to_string(),
        };
        plan.notes.push(format!(
            "This removed the system service only. If you also installed a user service (an \
             install made without sudo), remove it by running `keepnet-agent uninstall` {who}."
        ));
        plan.commands
            .push(PlannedCommand::new("systemctl", &["daemon-reload"]));
        let target = system_target(ctx, req.user.as_deref(), false, false)?;
        keep_config_note(ctx, &mut plan, target.as_ref());
        Ok(plan)
    } else {
        if let Some(u) = &req.user
            && u != &ctx.user
        {
            bail!("--user only works with --system (needs root)");
        }
        let me = invoking_target(ctx)?;
        let unit_path = join(
            Platform::Linux,
            &me.config_dir(ctx),
            &["systemd", "user", UNIT_NAME],
        );
        let mut plan = Plan {
            summary: "Removed the Keepnet agent's systemd user service.".to_string(),
            remove: vec![PathBuf::from(unit_path)],
            ..Plan::default()
        };
        plan.before.push(
            PlannedCommand::new("systemctl", &["--user", "disable", "--now", UNIT_NAME])
                .ignoring_failure(),
        );
        plan.commands.push(PlannedCommand::new(
            "systemctl",
            &["--user", "daemon-reload"],
        ));
        keep_config_note(ctx, &mut plan, Some(&me));
        Ok(plan)
    }
}

fn keep_config_note(ctx: &Context, plan: &mut Plan, target: Option<&Target>) {
    match target {
        Some(t) => {
            let dir = join(Platform::Linux, &t.config_dir(ctx), &["keepnet"]);
            plan.notes.push(format!(
                "The config file stays: {}. (If you enrolled with another --config path, that \
                 file stays too.) To remove the agent's config and data as well, delete the \
                 folder {dir}.",
                t.default_config(ctx)
            ));
        }
        None => plan.notes.push(
            "The config file stays: it is in the user's config folder as keepnet/agent.toml \
             (~/.config/keepnet/agent.toml unless XDG_CONFIG_HOME is set). To remove the \
             agent's config and data as well, delete that keepnet folder."
                .to_string(),
        ),
    }
}

/// Splits a systemd command line into words: whitespace separates words,
/// double quotes group, a backslash escapes the next character, and `%%` and
/// `$$` stand for `%` and `$`. The inverse of [`systemd_word`] for the words
/// `install` writes.
fn split_exec_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                    started = true;
                }
            }
            '%' | '$' if chars.peek() == Some(&c) => {
                chars.next();
                cur.push(c);
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(cur);
    }
    words
}

/// What an installed unit runs: the binary and the `--config` path from its
/// `ExecStart=` line, and its `User=`. `None` when there is no `ExecStart=`
/// of the form `install` writes (`<binary> run [--config <path>]`).
struct InstalledUnit {
    binary: String,
    config: Option<String>,
    user: Option<String>,
}

fn parse_unit(text: &str) -> Option<InstalledUnit> {
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key).map(str::trim))
    };
    let words = split_exec_words(value("ExecStart=")?);
    let [binary, run, rest @ ..] = words.as_slice() else {
        return None;
    };
    if run != "run" || binary.is_empty() {
        return None;
    }
    let config = rest
        .iter()
        .position(|w| w == "--config")
        .and_then(|i| rest.get(i + 1).cloned());
    Some(InstalledUnit {
        binary: binary.clone(),
        config,
        user: value("User=").map(str::to_string),
    })
}

/// Where the user unit of whoever ran `sudo` would be (or of root itself when
/// there is no sudo user): what a root `upgrade` checks when there is no
/// system unit.
fn sudo_users_unit(ctx: &Context) -> Option<String> {
    let name = ctx.sudo_user.as_deref().unwrap_or(&ctx.user);
    let target = if name == ctx.user {
        invoking_target(ctx).ok()?
    } else {
        let info = (ctx.lookup_user)(name)?;
        Target {
            name: name.to_string(),
            uid: Some(info.uid),
            home: path_str(&info.home).ok()?,
            own_env: false,
        }
    };
    Some(join(
        Platform::Linux,
        &target.config_dir(ctx),
        &["systemd", "user", UNIT_NAME],
    ))
}

/// `keepnet-agent upgrade` (see [`super::plan_upgrade`]): reads the unit
/// `install` wrote, then plans what `install` would plan for the binary and
/// config that unit names, plus putting this binary in the installed one's
/// place.
pub(crate) fn plan_upgrade(
    ctx: &Context,
    req: &super::UpgradeRequest,
    binary: &str,
) -> Result<Plan> {
    let system = req.system || ctx.is_elevated;
    if system && !ctx.is_elevated {
        bail!(
            "--system needs root: sudo keepnet-agent upgrade --system{}",
            req.user
                .as_deref()
                .map(|u| format!(" --user {u}"))
                .unwrap_or_default()
        );
    }
    if !system
        && let Some(u) = &req.user
        && u != &ctx.user
    {
        bail!("--user only works with --system (needs root)");
    }
    let system_unit = join(Platform::Linux, SYSTEM_UNIT_DIR, &[UNIT_NAME]);
    let unit_path = if system {
        system_unit.clone()
    } else {
        join(
            Platform::Linux,
            &invoking_target(ctx)?.config_dir(ctx),
            &["systemd", "user", UNIT_NAME],
        )
    };
    let Some(text) = (ctx.read_text)(std::path::Path::new(&unit_path)) else {
        // The agent may be installed in the other scope; sending people to
        // `install` then would make a second, duplicate agent.
        if system {
            if let Some(other) = sudo_users_unit(ctx)
                && (ctx.read_text)(std::path::Path::new(&other)).is_some()
            {
                bail!(
                    "the agent is installed as a user unit ({other}), not a system unit: run \
                     `keepnet-agent upgrade` without sudo"
                );
            }
        } else if (ctx.read_text)(std::path::Path::new(&system_unit)).is_some() {
            bail!(
                "the agent is installed as a system unit ({system_unit}), not a user unit: run \
                 `sudo keepnet-agent upgrade`"
            );
        }
        bail!(
            "no systemd unit from `keepnet-agent install` was found at {unit_path}; run \
             `keepnet-agent install`"
        );
    };
    let Some(unit) = parse_unit(&text) else {
        bail!(
            "the unit at {unit_path} doesn't run `<binary> run --config <path>` the way \
             `keepnet-agent install` writes it; run `keepnet-agent install`"
        );
    };

    // The unit says who it runs as (a unit without `User=` runs as root), and
    // an upgrade keeps that.
    let runs_as = unit.user.clone().unwrap_or_else(|| "root".to_string());
    if system
        && let Some(u) = &req.user
        && u != &runs_as
    {
        bail!(
            "the unit runs as {runs_as}; `upgrade` doesn't change who it runs as; use \
             `sudo keepnet-agent install --system --user {u}` for that"
        );
    }
    let install_req = InstallRequest {
        binary: PathBuf::from(&unit.binary),
        config_path: unit.config.as_deref().map(PathBuf::from),
        system,
        user: system.then(|| runs_as.clone()),
        allow_root: system && runs_as == "root",
        start: req.start,
        ..InstallRequest::default()
    };
    let mut plan = plan_install(ctx, &install_req, &unit.binary, unit.config.as_deref())?;
    plan.summary = plan.summary.replacen(
        "Installed the Keepnet agent",
        "Upgraded the Keepnet agent",
        1,
    );
    if !super::same_path(Platform::Linux, binary, &unit.binary) {
        plan.copies.push(PlannedCopy {
            from: PathBuf::from(binary),
            to: PathBuf::from(&unit.binary),
            mode: Some(0o755),
        });
    }
    if !req.start {
        let user = if system { "" } else { " --user" };
        plan.notes.push(format!(
            "The running agent keeps its old version until it restarts; restart it with: \
             systemctl{user} restart {UNIT_NAME}"
        ));
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_words_undo_systemd_word() {
        for s in [
            "/usr/local/bin/keepnet-agent",
            "/home/a b/bin/keepnet-agent",
            "/opt/100%/x$y/\"q\"\\z",
            "",
        ] {
            let line = format!(
                "{} run --config {}",
                systemd_word("/b").unwrap(),
                systemd_word(s).unwrap()
            );
            assert_eq!(
                split_exec_words(&line),
                ["/b", "run", "--config", s],
                "{line}"
            );
        }
    }

    #[test]
    fn units_give_their_binary_config_and_user() {
        let unit = |exec: &str| format!("[Service]\nUser=bob\nExecStart={exec}\nRestart=always\n");
        let u = parse_unit(&unit(
            "\"/home/b ob/bin/keepnet-agent\" run --config \"/home/b ob/100%%/agent.toml\"",
        ))
        .unwrap();
        assert_eq!(u.binary, "/home/b ob/bin/keepnet-agent");
        assert_eq!(u.config.as_deref(), Some("/home/b ob/100%/agent.toml"));
        assert_eq!(u.user.as_deref(), Some("bob"));

        let u = parse_unit("[Service]\nExecStart=/x/keepnet-agent run\n").unwrap();
        assert_eq!(
            (u.binary.as_str(), u.config, u.user),
            ("/x/keepnet-agent", None, None)
        );

        assert!(parse_unit("[Service]\nRestart=always\n").is_none());
        assert!(parse_unit(&unit("/bin/sleep 100")).is_none());
        assert!(parse_unit(&unit("")).is_none());
    }
}
