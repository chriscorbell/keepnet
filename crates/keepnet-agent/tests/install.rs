//! `keepnet-agent install` / `uninstall`: the plans for every OS and mode
//! (pure, so they run on any host), `apply` against a temp dir, the reference
//! copies in `deploy/`, and the CLI's `--dry-run`.

use keepnet_agent::install::{
    Context, FileEncoding, InstallRequest, Plan, PlannedCommand, Platform, UninstallRequest,
    UserInfo, apply, plan_install, plan_uninstall, render,
};
use std::path::{Path, PathBuf};

fn yes(_: &Path) -> bool {
    true
}

/// Lingering is enabled; every other path exists.
fn lingering(_: &Path) -> bool {
    true
}

fn only_linger_missing(p: &Path) -> bool {
    !p.starts_with("/var/lib/systemd/linger")
}

fn lookup(name: &str) -> Option<UserInfo> {
    match name {
        "bob" => Some(UserInfo {
            uid: 1001,
            home: PathBuf::from("/home/bob"),
        }),
        "root" => Some(UserInfo {
            uid: 0,
            home: PathBuf::from("/root"),
        }),
        _ => None,
    }
}

fn owned_by_alice(_: &Path) -> Option<u32> {
    Some(1000)
}

fn owned_by_nobody_known(_: &Path) -> Option<u32> {
    None
}

fn linux() -> Context {
    let mut ctx = Context::new(Platform::Linux, "/home/alice", "alice");
    ctx.uid = Some(1000);
    ctx.exists = only_linger_missing;
    ctx.lookup_user = lookup;
    ctx
}

fn linux_root() -> Context {
    let mut ctx = Context::new(Platform::Linux, "/root", "root");
    ctx.uid = Some(0);
    ctx.is_elevated = true;
    ctx.exists = only_linger_missing;
    ctx.lookup_user = lookup;
    ctx
}

fn mac() -> Context {
    let mut ctx = Context::new(Platform::MacOs, "/Users/alice", "alice");
    ctx.uid = Some(501);
    ctx.exists = yes;
    ctx
}

fn win() -> Context {
    let mut ctx = Context::new(Platform::Windows, r"C:\Users\alice", "alice");
    ctx.user_domain = Some("EXAMPLE-PC".into());
    ctx.local_app_data = Some(PathBuf::from(r"C:\Users\alice\AppData\Local"));
    ctx.app_data = Some(PathBuf::from(r"C:\Users\alice\AppData\Roaming"));
    ctx.exists = yes;
    ctx
}

fn req(binary: &str) -> InstallRequest {
    InstallRequest {
        binary: PathBuf::from(binary),
        start: true,
        ..InstallRequest::default()
    }
}

fn unix_req() -> InstallRequest {
    req("/usr/local/bin/keepnet-agent")
}

fn win_req() -> InstallRequest {
    req(r"C:\Program Files\Keepnet\keepnet-agent.exe")
}

fn err_text<T>(r: anyhow::Result<T>) -> String {
    match r {
        Ok(_) => panic!("expected an error"),
        Err(e) => format!("{e:#}"),
    }
}

fn cmd_line(c: &PlannedCommand) -> String {
    format!("{} {}", c.program, c.args.join(" "))
}

fn lines(plan: &Plan) -> Vec<String> {
    plan.before
        .iter()
        .chain(plan.commands.iter())
        .map(cmd_line)
        .collect()
}

fn text_of(plan: &Plan) -> &str {
    &plan.files[0].contents
}

// ---- Linux ---------------------------------------------------------------

#[test]
fn linux_user_unit() {
    let plan = plan_install(&linux(), &unix_req()).unwrap();
    assert_eq!(
        plan.summary,
        "Installed the Keepnet agent as a systemd user service running as alice."
    );
    assert_eq!(plan.files.len(), 1);
    let file = &plan.files[0];
    assert_eq!(
        file.path,
        PathBuf::from("/home/alice/.config/systemd/user/keepnet-agent.service")
    );
    assert_eq!(file.mode, Some(0o644));
    assert_eq!(file.encoding, FileEncoding::Utf8);
    let unit = text_of(&plan);
    for want in [
        "After=network-online.target",
        "Wants=network-online.target",
        "ExecStart=/usr/local/bin/keepnet-agent run --config /home/alice/.config/keepnet/agent.toml",
        "Restart=always",
        "RestartSec=5",
        "Nice=10",
        "WantedBy=default.target",
    ] {
        assert!(unit.contains(want), "missing {want:?} in\n{unit}");
    }
    assert!(!unit.contains("User="), "{unit}");
    assert!(!unit.contains("ProtectHome") && !unit.contains("ProtectSystem"));
    assert_eq!(
        lines(&plan),
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable keepnet-agent.service",
            "systemctl --user restart keepnet-agent.service"
        ]
    );
    assert!(plan.blockers.is_empty());
    assert!(plan.warnings.is_empty());
}

#[test]
fn linux_user_unit_honors_xdg_config_home() {
    let mut ctx = linux();
    ctx.xdg_config_home = Some(PathBuf::from("/data/cfg"));
    let plan = plan_install(&ctx, &unix_req()).unwrap();
    assert_eq!(
        plan.files[0].path,
        PathBuf::from("/data/cfg/systemd/user/keepnet-agent.service")
    );
    assert!(text_of(&plan).contains("run --config /data/cfg/keepnet/agent.toml"));
}

#[test]
fn linux_explicit_config_is_passed_through() {
    let mut r = unix_req();
    r.config_path = Some(PathBuf::from("/srv/keepnet/agent.toml"));
    let plan = plan_install(&linux(), &r).unwrap();
    assert!(text_of(&plan).contains("run --config /srv/keepnet/agent.toml"));
}

#[test]
fn linux_exec_start_quotes_spaces_percent_and_dollar() {
    let mut r = req("/opt/my apps/50%/keepnet-agent");
    r.config_path = Some(PathBuf::from("/home/alice/we$ird \"dir\"/agent.toml"));
    let plan = plan_install(&linux(), &r).unwrap();
    let exec = text_of(&plan)
        .lines()
        .find(|l| l.starts_with("ExecStart="))
        .unwrap();
    assert_eq!(
        exec,
        r#"ExecStart="/opt/my apps/50%%/keepnet-agent" run --config "/home/alice/we$$ird \"dir\"/agent.toml""#
    );
}

#[test]
fn linux_no_start_only_enables() {
    let mut r = unix_req();
    r.start = false;
    let plan = plan_install(&linux(), &r).unwrap();
    assert_eq!(
        lines(&plan),
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable keepnet-agent.service"
        ]
    );
}

#[test]
fn linux_linger_note_says_whether_it_is_enabled() {
    let plan = plan_install(&linux(), &unix_req()).unwrap();
    let notes = plan.notes.join("\n");
    assert!(
        notes.contains("sudo loginctl enable-linger alice"),
        "{notes}"
    );

    let mut ctx = linux();
    ctx.exists = lingering;
    let plan = plan_install(&ctx, &unix_req()).unwrap();
    let notes = plan.notes.join("\n");
    assert!(notes.contains("Lingering is already enabled"), "{notes}");
    assert!(!notes.contains("sudo loginctl enable-linger"), "{notes}");
}

#[test]
fn missing_config_blocks_a_real_install_but_not_a_dry_run() {
    let mut ctx = linux();
    ctx.exists = |p| p.starts_with("/usr/local/bin");
    let plan = plan_install(&ctx, &unix_req()).unwrap();
    assert!(
        plan.blockers[0].starts_with("enroll first: keepnet-agent join <hub-url> --token <token>")
    );
    let err = err_text(apply(&plan));
    assert!(err.contains("enroll first"), "{err}");
    let dry = render(&plan, true);
    assert!(
        dry.contains("Warning: a real run would stop here: enroll first"),
        "{dry}"
    );
    assert!(dry.contains("Would write /home/alice/.config/systemd/user/keepnet-agent.service:"));
}

#[test]
fn missing_binary_blocks_a_real_install() {
    let mut ctx = linux();
    ctx.exists = |p| p.starts_with("/home/alice");
    let plan = plan_install(&ctx, &unix_req()).unwrap();
    assert_eq!(plan.blockers.len(), 1);
    assert!(
        plan.blockers[0].contains("doesn't exist"),
        "{:?}",
        plan.blockers
    );
}

#[test]
fn temporary_binary_location_warns() {
    for bin in [
        "/home/alice/Downloads/keepnet-agent",
        "/tmp/keepnet-agent",
        "/var/tmp/x/keepnet-agent",
    ] {
        let plan = plan_install(&linux(), &req(bin)).unwrap();
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("temporary-looking")),
            "{bin}: {:?}",
            plan.warnings
        );
    }
    let plan = plan_install(&win(), &req(r"C:\Users\alice\Downloads\keepnet-agent.exe")).unwrap();
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("temporary-looking"))
    );
    let plan = plan_install(&linux(), &unix_req()).unwrap();
    assert!(plan.warnings.is_empty());
}

#[test]
fn linux_system_unit_via_sudo_user() {
    let mut ctx = linux_root();
    ctx.sudo_user = Some("bob".into());
    let plan = plan_install(&ctx, &unix_req()).unwrap();
    assert_eq!(
        plan.summary,
        "Installed the Keepnet agent as a systemd system service running as bob."
    );
    assert_eq!(
        plan.files[0].path,
        PathBuf::from("/etc/systemd/system/keepnet-agent.service")
    );
    let unit = text_of(&plan);
    assert!(unit.contains("User=bob\n"), "{unit}");
    assert!(unit.contains("NoNewPrivileges=true"), "{unit}");
    assert!(unit.contains("WantedBy=multi-user.target"), "{unit}");
    assert!(
        unit.contains("ExecStart=/usr/local/bin/keepnet-agent run --config /home/bob/.config/keepnet/agent.toml"),
        "{unit}"
    );
    assert!(
        !unit.contains("ProtectHome")
            && !unit.contains("ProtectSystem")
            && !unit.contains("PrivateTmp")
    );
    assert_eq!(
        lines(&plan),
        [
            "systemctl daemon-reload",
            "systemctl enable keepnet-agent.service",
            "systemctl restart keepnet-agent.service"
        ]
    );
    assert!(plan.warnings.is_empty());
}

#[test]
fn linux_system_unit_with_explicit_user_flag() {
    let mut r = unix_req();
    r.user = Some("bob".into());
    r.system = true;
    let mut ctx = linux_root();
    ctx.sudo_user = Some("someone-else".into());
    let plan = plan_install(&ctx, &r).unwrap();
    assert!(text_of(&plan).contains("User=bob\n"));
    // The default config is bob's even if XDG_CONFIG_HOME is set for root.
    ctx.xdg_config_home = Some(PathBuf::from("/root/xdg"));
    let plan = plan_install(&ctx, &r).unwrap();
    assert!(text_of(&plan).contains("--config /home/bob/.config/keepnet/agent.toml"));
}

#[test]
fn linux_root_without_a_user_is_an_error() {
    let err = err_text(plan_install(&linux_root(), &unix_req()));
    assert!(err.contains("--user NAME"), "{err}");
    assert!(err.contains("--allow-root"), "{err}");
    // --system as root, same thing.
    let mut r = unix_req();
    r.system = true;
    assert!(err_text(plan_install(&linux_root(), &r)).contains("--user NAME"));
}

#[test]
fn linux_allow_root_runs_as_root_with_a_loud_warning() {
    let mut r = unix_req();
    r.allow_root = true;
    let plan = plan_install(&linux_root(), &r).unwrap();
    assert!(text_of(&plan).contains("User=root\n"));
    assert!(text_of(&plan).contains("--config /root/.config/keepnet/agent.toml"));
    let warning = plan.warnings.join("\n");
    assert!(warning.contains("read and write everything"), "{warning}");
}

#[test]
fn linux_user_root_needs_allow_root() {
    let mut r = unix_req();
    r.user = Some("root".into());
    assert!(err_text(plan_install(&linux_root(), &r)).contains("--allow-root"));
    r.allow_root = true;
    assert!(plan_install(&linux_root(), &r).is_ok());
}

#[test]
fn linux_system_flag_unprivileged_is_an_error() {
    let mut r = unix_req();
    r.system = true;
    r.user = Some("bob".into());
    let err = err_text(plan_install(&linux(), &r));
    assert!(
        err.contains("needs root: sudo keepnet-agent install --system --user bob"),
        "{err}"
    );
}

#[test]
fn linux_user_flag_without_system_is_an_error() {
    let mut r = unix_req();
    r.user = Some("bob".into());
    let err = err_text(plan_install(&linux(), &r));
    assert!(err.contains("--system"), "{err}");
    // Naming yourself is fine.
    r.user = Some("alice".into());
    assert!(plan_install(&linux(), &r).is_ok());
}

#[test]
fn linux_unknown_or_invalid_user_is_an_error() {
    let mut r = unix_req();
    r.user = Some("nobody-here".into());
    assert!(err_text(plan_install(&linux_root(), &r)).contains("no user named"));
    r.user = Some("bad name\nUser=root".into());
    assert!(err_text(plan_install(&linux_root(), &r)).contains("not a valid user name"));
}

#[test]
fn linux_uninstall_user() {
    let plan = plan_uninstall(&linux(), &UninstallRequest::default()).unwrap();
    assert_eq!(
        plan.remove,
        [PathBuf::from(
            "/home/alice/.config/systemd/user/keepnet-agent.service"
        )]
    );
    assert_eq!(
        lines(&plan),
        [
            "systemctl --user disable --now keepnet-agent.service",
            "systemctl --user daemon-reload"
        ]
    );
    assert!(plan.before[0].ignore_failure);
    assert!(plan.files.is_empty());
    let notes = plan.notes.join("\n");
    assert!(
        notes.contains("/home/alice/.config/keepnet/agent.toml"),
        "{notes}"
    );
    assert!(notes.contains("stays"), "{notes}");
}

#[test]
fn linux_uninstall_system() {
    let plan = plan_uninstall(
        &linux_root(),
        &UninstallRequest {
            system: true,
            user: Some("bob".into()),
            service: false,
        },
    )
    .unwrap();
    assert_eq!(
        plan.remove,
        [PathBuf::from("/etc/systemd/system/keepnet-agent.service")]
    );
    assert_eq!(
        lines(&plan),
        [
            "systemctl disable --now keepnet-agent.service",
            "systemctl daemon-reload"
        ]
    );
    assert!(
        plan.notes
            .join("\n")
            .contains("/home/bob/.config/keepnet/agent.toml")
    );

    // Without a user the note stays generic and nothing fails.
    let plan = plan_uninstall(&linux_root(), &UninstallRequest::default()).unwrap();
    assert!(plan.notes.join("\n").contains("config file stays"));

    let err = err_text(plan_uninstall(
        &linux(),
        &UninstallRequest {
            system: true,
            ..UninstallRequest::default()
        },
    ));
    assert!(err.contains("needs root"), "{err}");
}

#[test]
fn linux_reinstall_restarts_a_running_agent() {
    // `enable --now` is a no-op on a running unit; `restart` makes a new
    // binary or config path take effect (and starts a stopped one).
    let plan = plan_install(&linux(), &unix_req()).unwrap();
    let l = lines(&plan);
    let enable = l
        .iter()
        .position(|c| c.ends_with("enable keepnet-agent.service"))
        .unwrap();
    assert_eq!(
        l[enable + 1],
        "systemctl --user restart keepnet-agent.service"
    );
    assert!(!l.iter().any(|c| c.contains("--now")), "{l:?}");

    let mut ctx = linux_root();
    ctx.sudo_user = Some("bob".into());
    let l = lines(&plan_install(&ctx, &unix_req()).unwrap());
    assert_eq!(l.last().unwrap(), "systemctl restart keepnet-agent.service");

    // --no-start neither starts nor restarts.
    let mut r = unix_req();
    r.start = false;
    assert!(
        !lines(&plan_install(&linux(), &r).unwrap())
            .iter()
            .any(|c| c.contains("restart"))
    );
}

#[test]
fn linux_system_unit_blocks_when_the_config_belongs_to_another_user() {
    // `sudo keepnet-agent --config /home/alice/... install --system --user bob`:
    // bob can't read alice's private config file.
    let mut ctx = linux_root();
    ctx.file_owner = owned_by_alice;
    let mut r = unix_req();
    r.system = true;
    r.user = Some("bob".into());
    r.config_path = Some(PathBuf::from("/home/alice/.config/keepnet/agent.toml"));
    let plan = plan_install(&ctx, &r).unwrap();
    let blocker = plan.blockers.join("\n");
    assert!(blocker.contains("belongs to user ID 1000"), "{blocker}");
    assert!(blocker.contains("bob (user ID 1001)"), "{blocker}");
    assert!(
        blocker.contains("sudo chown -R bob /home/alice/.config/keepnet"),
        "{blocker}"
    );
    assert!(blocker.contains("`keepnet-agent join` as bob"), "{blocker}");
    // A dry run still shows the plan, with the problem as a warning.
    assert!(render(&plan, true).contains("Warning: a real run would stop here: the config file"));
    assert!(err_text(apply(&plan)).contains("belongs to user ID 1000"));

    // Paths with spaces are quoted in the fix.
    r.config_path = Some(PathBuf::from("/home/alice/my files/agent.toml"));
    let blocker = plan_install(&ctx, &r).unwrap().blockers.join("\n");
    assert!(
        blocker.contains("sudo chown -R bob '/home/alice/my files'"),
        "{blocker}"
    );

    // Same owner, or an owner we can't tell: no blocker.
    let mut ok = linux_root();
    ok.file_owner = owned_by_nobody_known;
    assert!(plan_install(&ok, &r).unwrap().blockers.is_empty());
    let mut bob_owns = linux_root();
    bob_owns.file_owner = |_| Some(1001);
    assert!(plan_install(&bob_owns, &r).unwrap().blockers.is_empty());

    // The invoking user's own user unit is checked too.
    let mut me = linux();
    me.file_owner = |_| Some(0);
    let blocker = plan_install(&me, &unix_req()).unwrap().blockers.join("\n");
    assert!(blocker.contains("belongs to user ID 0"), "{blocker}");
    assert!(blocker.contains("sudo chown -R alice"), "{blocker}");
}

#[test]
fn linux_uninstall_system_says_which_scope_was_removed() {
    // With sudo but without --system, only the system unit is removed.
    let mut ctx = linux_root();
    ctx.sudo_user = Some("bob".into());
    let plan = plan_uninstall(&ctx, &UninstallRequest::default()).unwrap();
    assert!(
        plan.summary
            .contains("systemd system service (/etc/systemd/system/keepnet-agent.service)"),
        "{}",
        plan.summary
    );
    assert!(
        plan.summary.contains("user service, if you have one"),
        "{}",
        plan.summary
    );
    let notes = plan.notes.join("\n");
    assert!(
        notes.contains("removed the system service only")
            && notes.contains("`keepnet-agent uninstall` as bob, without sudo"),
        "{notes}"
    );

    // Not via sudo (a root login): the note still points at the user unit.
    let plan = plan_uninstall(&linux_root(), &UninstallRequest::default()).unwrap();
    assert!(plan.notes.join("\n").contains("as that user, without sudo"));

    // The user-unit uninstall names its scope.
    let plan = plan_uninstall(&linux(), &UninstallRequest::default()).unwrap();
    assert!(
        plan.summary.contains("systemd user service"),
        "{}",
        plan.summary
    );
}

// ---- macOS ---------------------------------------------------------------

#[test]
fn macos_launch_agent() {
    let plan = plan_install(&mac(), &unix_req()).unwrap();
    assert_eq!(
        plan.summary,
        "Installed the Keepnet agent as a LaunchAgent running as alice."
    );
    assert_eq!(
        plan.files[0].path,
        PathBuf::from("/Users/alice/Library/LaunchAgents/keepnet.agent.plist")
    );
    let plist = text_of(&plan);
    for want in [
        "<key>Label</key>\n    <string>keepnet.agent</string>",
        "<string>/Users/alice/Library/Application Support/keepnet/keepnet-agent-launcher</string>",
        "<string>launch</string>",
        "<string>--agent</string>",
        "<string>/usr/local/bin/keepnet-agent</string>",
        "<string>--</string>",
        "<string>run</string>",
        "<string>--config</string>",
        "<string>/Users/alice/Library/Application Support/keepnet/agent.toml</string>",
        "<key>RunAtLoad</key>\n    <true/>",
        "<key>KeepAlive</key>\n    <true/>",
        "<key>ProcessType</key>\n    <string>Background</string>",
        "<key>ThrottleInterval</key>\n    <integer>10</integer>",
        "<key>StandardOutPath</key>\n    <string>/Users/alice/Library/Logs/keepnet-agent.log</string>",
        "<key>StandardErrorPath</key>\n    <string>/Users/alice/Library/Logs/keepnet-agent.log</string>",
    ] {
        assert!(plist.contains(want), "missing {want:?} in\n{plist}");
    }
    assert_eq!(plan.commands.len(), 2);
    assert_eq!(
        cmd_line(&plan.commands[0]),
        "launchctl bootout gui/501/keepnet.agent"
    );
    assert!(plan.commands[0].ignore_failure);
    // The bootstrap retries (launchd removes a booted-out job asynchronously)
    // and gets the user ID and plist as positional arguments.
    let boot = &plan.commands[1];
    assert_eq!(boot.program, "/bin/sh");
    assert!(!boot.ignore_failure);
    assert_eq!(boot.args[0], "-c");
    assert_eq!(
        boot.args[2..],
        [
            "sh",
            "501",
            "/Users/alice/Library/LaunchAgents/keepnet.agent.plist"
        ]
    );
    for want in [
        "until launchctl bootstrap \"gui/$1\" \"$2\"",
        "-ge 10",
        "sleep 1",
        "exit 1",
    ] {
        assert!(
            boot.args[1].contains(want),
            "missing {want:?} in {}",
            boot.args[1]
        );
    }
    assert!(!boot.args[1].contains("501") && !boot.args[1].contains("Users"));
    let notes = plan.notes.join("\n");
    assert!(
        notes.contains("System Settings > Privacy & Security > Full Disk Access"),
        "{notes}"
    );
    assert!(notes.contains("Cmd+Shift+G"), "{notes}");
    assert!(
        notes.contains("keepnet/keepnet-agent-launcher"),
        "the Full Disk Access steps name the launcher: {notes}"
    );
    assert!(
        notes.contains("launchctl kickstart -k gui/501/keepnet.agent"),
        "{notes}"
    );
    assert!(notes.contains("keepnet-agent doctor"), "{notes}");
}

#[test]
fn macos_plist_escapes_xml() {
    let mut r = req("/Applications/R&D <tools>/keepnet-agent");
    r.config_path = Some(PathBuf::from("/Users/alice/it's \"mine\"/agent.toml"));
    let plan = plan_install(&mac(), &r).unwrap();
    let plist = text_of(&plan);
    assert!(
        plist.contains("<string>/Applications/R&amp;D &lt;tools&gt;/keepnet-agent</string>"),
        "{plist}"
    );
    assert!(
        plist.contains("it&apos;s &quot;mine&quot;/agent.toml"),
        "{plist}"
    );
}

#[test]
fn macos_no_start_only_writes_the_plist() {
    let mut r = unix_req();
    r.start = false;
    let plan = plan_install(&mac(), &r).unwrap();
    assert!(plan.commands.is_empty());
    assert!(plan.notes.join("\n").contains("next login"));
}

#[test]
fn macos_refuses_system_and_root() {
    let mut r = unix_req();
    r.system = true;
    let err = err_text(plan_install(&mac(), &r));
    assert!(err.contains("Linux only"), "{err}");

    let mut root = mac();
    root.is_elevated = true;
    root.uid = Some(0);
    root.home = PathBuf::from("/var/root");
    let err = err_text(plan_install(&root, &unix_req()));
    assert!(err.contains("without sudo"), "{err}");

    let mut r = unix_req();
    r.allow_root = true;
    let plan = plan_install(&root, &r).unwrap();
    assert!(plan.warnings.join("\n").contains("for root"));
    assert!(
        plan.files[0]
            .path
            .starts_with("/var/root/Library/LaunchAgents")
    );
}

#[test]
fn macos_uninstall() {
    let plan = plan_uninstall(&mac(), &UninstallRequest::default()).unwrap();
    assert_eq!(lines(&plan), ["launchctl bootout gui/501/keepnet.agent"]);
    assert!(plan.before[0].ignore_failure);
    assert_eq!(
        plan.remove,
        [
            PathBuf::from("/Users/alice/Library/LaunchAgents/keepnet.agent.plist"),
            PathBuf::from(
                "/Users/alice/Library/Application Support/keepnet/keepnet-agent-launcher"
            ),
        ]
    );
    assert!(
        plan.notes
            .join("\n")
            .contains("Application Support/keepnet")
    );
}

// ---- Windows -------------------------------------------------------------

#[test]
fn windows_startup_task() {
    let plan = plan_install(&win(), &win_req()).unwrap();
    assert_eq!(
        plan.summary,
        "Installed the Keepnet agent as the startup task \"Keepnet Agent\" running as alice."
    );
    let file = &plan.files[0];
    assert_eq!(
        file.path,
        PathBuf::from(r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent-task.xml")
    );
    assert_eq!(file.encoding, FileEncoding::Utf16LeBom);
    let xml = &file.contents;
    for want in [
        "<LogonTrigger>",
        "<UserId>EXAMPLE-PC\\alice</UserId>",
        "<LogonType>InteractiveToken</LogonType>",
        "<RunLevel>LeastPrivilege</RunLevel>",
        "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
        "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
        "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
        "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
        "<Hidden>true</Hidden>",
        "<Priority>7</Priority>",
        "<Interval>PT1M</Interval>",
        "<Count>999</Count>",
        "<Command>%SystemRoot%\\System32\\conhost.exe</Command>",
        "<Arguments>--headless &quot;C:\\Program Files\\Keepnet\\keepnet-agent.exe&quot; run --config &quot;C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.toml&quot; --log-file &quot;C:\\Users\\alice\\AppData\\Local\\keepnet\\agent.log&quot;</Arguments>",
    ] {
        assert!(xml.contains(want), "missing {want:?} in\n{xml}");
    }
    assert_eq!(
        lines(&plan),
        [
            "schtasks /End /TN Keepnet Agent",
            "schtasks /Create /TN Keepnet Agent /XML C:\\Users\\alice\\AppData\\Local\\keepnet\\keepnet-agent-task.xml /F",
            "schtasks /Run /TN Keepnet Agent"
        ]
    );
    assert!(plan.before[0].ignore_failure);
    assert!(plan.warnings.is_empty());
    // After the task is ended (so its restart policy can't start the agent
    // again), the agent itself is stopped: ending the task kills only conhost.
    let stop = plan.stop.as_ref().unwrap();
    assert_eq!(
        stop.status_file,
        Some(PathBuf::from(
            r"C:\Users\alice\AppData\Roaming\keepnet\agent-status.json"
        ))
    );
    assert_eq!(
        stop.binaries,
        [PathBuf::from(r"C:\Program Files\Keepnet\keepnet-agent.exe")]
    );
    assert_eq!(stop.timeout, std::time::Duration::from_secs(15));
    // Ending the task kills only conhost: nothing to wait for, so the agent
    // is terminated at once.
    assert_eq!(stop.grace, std::time::Duration::ZERO);
    assert!(plan.copies.is_empty());
}

#[test]
fn windows_task_without_start_or_explicit_paths() {
    let mut ctx = win();
    ctx.local_app_data = None;
    ctx.app_data = None;
    ctx.user_domain = None;
    let mut r = win_req();
    r.start = false;
    let plan = plan_install(&ctx, &r).unwrap();
    assert!(!lines(&plan).iter().any(|l| l.contains("/Run")));
    let xml = text_of(&plan);
    assert!(xml.contains("<UserId>alice</UserId>"));
    assert!(xml.contains(r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml"));
    assert_eq!(
        plan.files[0].path,
        PathBuf::from(r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent-task.xml")
    );
}

#[test]
fn windows_task_runs_as_the_account_the_context_names() {
    // The principal is the context's domain and name (read from the process
    // token), so a local account carries the computer name and an unusual
    // domain is escaped for the XML.
    let mut ctx = win();
    ctx.user_domain = Some("WORK-PC".into());
    let plan = plan_install(&ctx, &win_req()).unwrap();
    let xml = text_of(&plan);
    assert!(xml.contains(r"<UserId>WORK-PC\alice</UserId>"), "{xml}");
    assert!(!xml.contains("WORKGROUP"));

    ctx.user_domain = Some("A&B".into());
    let plan = plan_install(&ctx, &win_req()).unwrap();
    let xml = text_of(&plan);
    assert!(xml.contains(r"<UserId>A&amp;B\alice</UserId>"), "{xml}");
}

#[test]
fn windows_task_warns_when_elevated() {
    let mut ctx = win();
    ctx.is_elevated = true;
    let plan = plan_install(&ctx, &win_req()).unwrap();
    assert!(plan.warnings.join("\n").contains("standard rights"));
}

#[test]
fn windows_refuses_system_and_user_flags() {
    let mut r = win_req();
    r.system = true;
    assert!(err_text(plan_install(&win(), &r)).contains("Linux only"));
    let mut r = win_req();
    r.user = Some("bob".into());
    assert!(err_text(plan_install(&win(), &r)).contains("--user"));
    let mut r = win_req();
    r.service_account = Some(r".\alice".into());
    assert!(err_text(plan_install(&win(), &r)).contains("--service"));
}

fn service_req() -> InstallRequest {
    InstallRequest {
        service: true,
        service_account: Some(r".\alice".into()),
        config_path: Some(PathBuf::from(
            r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml",
        )),
        ..win_req()
    }
}

fn elevated_win() -> Context {
    let mut ctx = win();
    ctx.is_elevated = true;
    ctx
}

#[test]
fn windows_service() {
    let plan = plan_install(&elevated_win(), &service_req()).unwrap();
    assert!(
        plan.summary
            .contains("Windows service \"keepnet-agent\" running as .\\alice")
    );
    assert!(plan.files.is_empty());
    let [grant, create, description, failure] = &plan.commands[..] else {
        panic!("{:?}", plan.commands)
    };
    // The service account is the installing user here, so nobody is removed.
    assert_eq!(grant.program, "icacls.exe");
    assert_eq!(
        grant.args,
        [
            r"C:\Users\alice\AppData\Roaming\keepnet",
            "/grant:r",
            r".\alice:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            "/T"
        ]
    );
    assert!(plan.before.is_empty());
    assert_eq!(create.program, "sc.exe");
    assert_eq!(
        create.args,
        [
            "create",
            "keepnet-agent",
            "binPath=",
            "\"C:\\Program Files\\Keepnet\\keepnet-agent.exe\" service --config \"C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.toml\" --log-file \"C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.log\"",
            "start=",
            "auto",
            "obj=",
            ".\\alice",
            "DisplayName=",
            "Keepnet Agent"
        ]
    );
    assert_eq!(description.args[..2], ["description", "keepnet-agent"]);
    assert_eq!(
        failure.args,
        [
            "failure",
            "keepnet-agent",
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/5000/restart/60000"
        ]
    );
    // The password never appears on a command line.
    assert!(
        !plan
            .commands
            .iter()
            .flat_map(|c| &c.args)
            .any(|a| a.to_lowercase().contains("password="))
    );
    let notes = plan.notes.join("\n");
    assert!(notes.contains("services.msc"), "{notes}");
    assert!(notes.contains("sc.exe start keepnet-agent"), "{notes}");
}

#[test]
fn windows_service_errors() {
    // Needs elevation.
    let err = err_text(plan_install(&win(), &service_req()));
    assert!(err.contains("Administrator"), "{err}");
    // Needs an account.
    let mut r = service_req();
    r.service_account = None;
    let err = err_text(plan_install(&elevated_win(), &r));
    assert!(
        err.contains("--service-account") && err.contains(r".\alice"),
        "{err}"
    );
    // Needs an explicit config.
    let mut r = service_req();
    r.config_path = None;
    let err = err_text(plan_install(&elevated_win(), &r));
    assert!(err.contains("--config"), "{err}");
    // Privileged accounts need --allow-root.
    for account in [
        "LocalSystem",
        r"NT AUTHORITY\SYSTEM",
        r"NT AUTHORITY\NetworkService",
        "Administrator",
        r".\Administrator",
        r"EXAMPLE-PC\administrator",
    ] {
        let mut r = service_req();
        r.service_account = Some(account.into());
        let err = err_text(plan_install(&elevated_win(), &r));
        assert!(err.contains("--allow-root"), "{account}: {err}");
        r.allow_root = true;
        let plan = plan_install(&elevated_win(), &r).unwrap();
        assert!(!plan.warnings.is_empty(), "{account}");
    }
}

fn service_installed_win() -> Context {
    let mut ctx = elevated_win();
    ctx.service_installed = true;
    ctx
}

#[test]
fn windows_service_hands_the_config_folder_to_another_account() {
    let mut r = service_req();
    r.service_account = Some(r".\svc-keepnet".into());
    let plan = plan_install(&elevated_win(), &r).unwrap();
    let dir = r"C:\Users\alice\AppData\Roaming\keepnet";
    let l = lines(&plan);
    assert_eq!(
        l[..3],
        [
            // Administrators stay, so an elevated reinstall can reach it.
            format!(
                r"icacls.exe {dir} /grant:r .\svc-keepnet:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F /T"
            ),
            // The installing user comes off the folder, so it is private to
            // the service account (what doctor checks, run as that account).
            format!(r"icacls.exe {dir} /remove:g EXAMPLE-PC\alice /T"),
            l[2].clone(),
        ]
    );
    assert!(
        l[2].starts_with("sc.exe create keepnet-agent binPath= "),
        "{l:?}"
    );
    // Every icacls argument is its own argument.
    for c in plan.commands.iter().filter(|c| c.program == "icacls.exe") {
        assert_eq!(c.args[0], dir);
        assert_eq!(c.args.last().unwrap(), "/T");
        assert!(!c.ignore_failure);
    }
    let notes = plan.notes.join("\n");
    assert!(
        notes.contains(r"handed to the service account with icacls"),
        "{notes}"
    );
    assert!(
        notes.contains(r"EXAMPLE-PC\alice was removed from its access list"),
        "{notes}"
    );
    assert!(
        notes.contains(r".\svc-keepnet and the Administrators group have full control of it"),
        "{notes}"
    );
    assert!(notes.contains(r"runas /user:.\svc-keepnet"), "{notes}");
    // Paths with spaces stay whole inside runas's one command argument.
    assert!(
        notes.contains(
            r#"runas /user:.\svc-keepnet "\"C:\Program Files\Keepnet\keepnet-agent.exe\" doctor --config \""#
        ),
        "{notes}"
    );
    assert!(notes.contains("keepnet-agent doctor"), "{notes}");
    // Rendered as pasteable Windows command lines.
    let out = render(&plan, true);
    assert!(
        out.contains(r#"Would run icacls.exe C:\Users\alice\AppData\Roaming\keepnet /grant:r ".\svc-keepnet:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" /T"#),
        "{out}"
    );

    // Same account as the installer (any spelling): nobody to remove.
    for account in [r".\alice", "alice", r"EXAMPLE-PC\ALICE"] {
        let mut r = service_req();
        r.service_account = Some(account.into());
        let plan = plan_install(&elevated_win(), &r).unwrap();
        assert!(
            !lines(&plan).iter().any(|c| c.contains("/remove:g")),
            "{account}"
        );
    }
    // A different domain with the same name is another account.
    let mut r = service_req();
    r.service_account = Some(r"OTHER\alice".into());
    assert!(
        lines(&plan_install(&elevated_win(), &r).unwrap())
            .iter()
            .any(|c| c.contains("/remove:g"))
    );
}

#[test]
fn windows_service_as_local_system_grants_system() {
    let mut r = service_req();
    r.service_account = Some("LocalSystem".into());
    r.allow_root = true;
    let plan = plan_install(&elevated_win(), &r).unwrap();
    let l = lines(&plan);
    assert!(
        l[0].contains("/grant:r SYSTEM:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F /T"),
        "{l:?}"
    );
    assert!(l[1].contains(r"/remove:g EXAMPLE-PC\alice /T"), "{l:?}");
    // sc.exe still gets the service manager's own spelling.
    let create = plan
        .commands
        .iter()
        .find(|c| c.args[0] == "create")
        .unwrap();
    assert_eq!(
        create.args[create.args.iter().position(|a| a == "obj=").unwrap() + 1],
        "LocalSystem"
    );

    r.service_account = Some(r"NT AUTHORITY\NetworkService".into());
    let l = lines(&plan_install(&elevated_win(), &r).unwrap());
    assert!(
        l[0].contains(r"/grant:r NT AUTHORITY\NETWORK SERVICE:(OI)(CI)F"),
        "{l:?}"
    );
}

#[test]
fn windows_service_hands_over_only_a_keepnet_folder() {
    // The folder is handed over recursively, so a drive root, a share, a
    // profile or any other shared folder is refused.
    for config in [
        r"C:\agent.toml",
        r"\\server\share\agent.toml",
        r"C:\Users\alice\agent.toml",
        r"C:\Users\alice\Documents\agent.toml",
        r"C:\ProgramData\agent.toml",
    ] {
        let mut r = service_req();
        r.config_path = Some(PathBuf::from(config));
        let err = err_text(plan_install(&elevated_win(), &r));
        assert!(err.contains("folder named keepnet"), "{config}: {err}");
    }
    let mut r = service_req();
    r.config_path = Some(PathBuf::from(r"C:\ProgramData\Keepnet\agent.toml"));
    plan_install(&elevated_win(), &r).unwrap();
}

#[test]
fn windows_service_reinstall_reconfigures_instead_of_creating() {
    // `sc.exe create` fails with error 1073 on an existing service.
    let plan = plan_install(&service_installed_win(), &service_req()).unwrap();
    assert!(plan.summary.contains("Updated"), "{}", plan.summary);
    assert_eq!(lines(&plan)[0], "sc.exe stop keepnet-agent");
    assert!(plan.before[0].ignore_failure);
    // `sc.exe stop` returns before the service has stopped.
    let stop = plan.stop.as_ref().unwrap();
    assert_eq!(
        stop.status_file,
        Some(PathBuf::from(
            r"C:\Users\alice\AppData\Roaming\keepnet\agent-status.json"
        ))
    );
    assert_eq!(
        stop.binaries,
        [PathBuf::from(r"C:\Program Files\Keepnet\keepnet-agent.exe")]
    );
    // The service is given time to stop by itself: killing it first would
    // make the service manager restart it.
    assert_eq!(stop.grace, std::time::Duration::from_secs(20));
    assert!(!lines(&plan).iter().any(|c| c.starts_with("sc.exe create")));
    let config = plan
        .commands
        .iter()
        .find(|c| c.program == "sc.exe" && c.args[0] == "config")
        .unwrap();
    assert_eq!(
        config.args,
        [
            "config",
            "keepnet-agent",
            "binPath=",
            "\"C:\\Program Files\\Keepnet\\keepnet-agent.exe\" service --config \"C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.toml\" --log-file \"C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.log\"",
            "start=",
            "auto",
            "obj=",
            ".\\alice",
            "DisplayName=",
            "Keepnet Agent"
        ]
    );
    // Description and failure actions are still set, after the config.
    let l = lines(&plan);
    assert!(
        l.iter()
            .any(|c| c.starts_with("sc.exe description keepnet-agent"))
    );
    assert!(
        l.iter()
            .any(|c| c.starts_with("sc.exe failure keepnet-agent"))
    );
    let notes = plan.notes.join("\n");
    assert!(notes.contains("clears the stored password"), "{notes}");

    // A fresh install still creates (and has nothing to stop).
    let plan = plan_install(&elevated_win(), &service_req()).unwrap();
    assert!(
        lines(&plan)
            .iter()
            .any(|c| c.starts_with("sc.exe create keepnet-agent"))
    );
    assert!(plan.before.is_empty());
    // No service exists yet, so there is none to wait for.
    assert_eq!(plan.stop.as_ref().unwrap().grace, std::time::Duration::ZERO);
    assert!(!plan.notes.join("\n").contains("clears the stored password"));
}

#[test]
fn windows_paths_lose_the_verbatim_prefix() {
    // canonicalize() on Windows produces \\?\ paths; the task XML and the
    // service binPath must carry the plain form.
    let mut r = req(r"\\?\C:\Program Files\Keepnet\keepnet-agent.exe");
    r.config_path = Some(PathBuf::from(
        r"\\?\C:\Users\alice\AppData\Roaming\keepnet\agent.toml",
    ));
    let plan = plan_install(&win(), &r).unwrap();
    let xml = text_of(&plan);
    assert!(!xml.contains(r"\\?\"), "{xml}");
    assert!(
        xml.contains("&quot;C:\\Program Files\\Keepnet\\keepnet-agent.exe&quot; run --config &quot;C:\\Users\\alice\\AppData\\Roaming\\keepnet\\agent.toml&quot;"),
        "{xml}"
    );

    let mut r = service_req();
    r.binary = PathBuf::from(r"\\?\UNC\fileserver\tools\keepnet-agent.exe");
    r.config_path = Some(PathBuf::from(
        r"\\?\C:\Users\alice\AppData\Roaming\keepnet\agent.toml",
    ));
    let plan = plan_install(&elevated_win(), &r).unwrap();
    let all = plan
        .commands
        .iter()
        .flat_map(|c| c.args.clone())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!all.contains(r"\\?\"), "{all}");
    assert!(all.contains(r#""\\fileserver\tools\keepnet-agent.exe" service --config "C:\Users\alice\AppData\Roaming\keepnet\agent.toml""#), "{all}");
    assert!(
        all.contains(r"C:\Users\alice\AppData\Roaming\keepnet /grant:r"),
        "{all}"
    );

    // A verbatim LOCALAPPDATA is cleaned as well, and other paths are untouched.
    let mut ctx = win();
    ctx.local_app_data = Some(PathBuf::from(r"\\?\C:\Users\alice\AppData\Local"));
    let plan = plan_install(&ctx, &win_req()).unwrap();
    assert_eq!(
        plan.files[0].path,
        PathBuf::from(r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent-task.xml")
    );
    let plan = plan_install(&win(), &win_req()).unwrap();
    assert!(text_of(&plan).contains(r"C:\Program Files\Keepnet"));
}

#[test]
fn windows_uninstall() {
    let plan = plan_uninstall(&win(), &UninstallRequest::default()).unwrap();
    assert_eq!(
        lines(&plan),
        [
            "schtasks /End /TN Keepnet Agent",
            "schtasks /Delete /TN Keepnet Agent /F"
        ]
    );
    assert!(plan.before.iter().all(|c| c.ignore_failure));
    // No task XML to read: the default config's agent is stopped.
    let stop = plan.stop.as_ref().unwrap();
    assert_eq!(
        stop.status_file,
        Some(PathBuf::from(
            r"C:\Users\alice\AppData\Roaming\keepnet\agent-status.json"
        ))
    );
    assert!(stop.binaries.is_empty());
    assert_eq!(
        plan.remove,
        [PathBuf::from(
            r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent-task.xml"
        )]
    );
    assert!(
        plan.notes
            .join("\n")
            .contains(r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml")
    );

    let svc = UninstallRequest {
        service: true,
        ..UninstallRequest::default()
    };
    assert!(err_text(plan_uninstall(&win(), &svc)).contains("Administrator"));
    let plan = plan_uninstall(&elevated_win(), &svc).unwrap();
    assert_eq!(
        lines(&plan),
        ["sc.exe stop keepnet-agent", "sc.exe delete keepnet-agent"]
    );
    assert!(plan.before[0].ignore_failure);
    // Nothing is known about a service that isn't there.
    assert!(plan.stop.is_none());
}

// ---- Common errors and rendering ---------------------------------------

#[test]
fn rejects_relative_paths_and_wrong_os_flags() {
    assert!(err_text(plan_install(&linux(), &req("keepnet-agent"))).contains("absolute"));
    let mut r = unix_req();
    r.config_path = Some(PathBuf::from("agent.toml"));
    assert!(err_text(plan_install(&linux(), &r)).contains("absolute"));
    let mut r = unix_req();
    r.service = true;
    assert!(err_text(plan_install(&linux(), &r)).contains("Windows"));
    let svc = UninstallRequest {
        service: true,
        ..UninstallRequest::default()
    };
    assert!(err_text(plan_uninstall(&linux(), &svc)).contains("Windows"));
}

#[test]
fn render_says_what_was_or_would_be_done() {
    let plan = plan_install(&linux(), &unix_req()).unwrap();
    let dry = render(&plan, true);
    assert!(dry.starts_with("Dry run: nothing was changed."), "{dry}");
    assert!(
        dry.contains(
            "Would write /home/alice/.config/systemd/user/keepnet-agent.service:\n    [Unit]\n"
        ),
        "{dry}"
    );
    assert!(
        dry.contains("Would run systemctl --user restart keepnet-agent.service"),
        "{dry}"
    );
    assert!(!dry.contains("Wrote "));

    let done = render(&plan, false);
    assert!(
        done.starts_with(
            "Installed the Keepnet agent as a systemd user service running as alice.\n"
        ),
        "{done}"
    );
    assert!(
        done.contains("Wrote /home/alice/.config/systemd/user/keepnet-agent.service\n"),
        "{done}"
    );
    assert!(
        done.contains("Ran systemctl --user daemon-reload\n"),
        "{done}"
    );
    assert!(
        !done.contains("[Unit]"),
        "file contents only show in a dry run"
    );

    let mut warned = plan.clone();
    warned.warnings.push("careful".into());
    assert!(render(&warned, false).contains("\nWarning: careful\n"));
}

#[test]
fn render_quotes_command_lines_readably() {
    let plan = plan_install(&elevated_win(), &service_req()).unwrap();
    let out = render(&plan, true);
    assert!(
        out.contains("Would run sc.exe create keepnet-agent binPath= \"\\\"C:\\Program Files\\Keepnet\\keepnet-agent.exe\\\" service"),
        "{out}"
    );
    let plan = plan_install(&win(), &win_req()).unwrap();
    let out = render(&plan, true);
    assert!(
        out.contains("Would run schtasks /Run /TN \"Keepnet Agent\""),
        "{out}"
    );
    let plan = plan_install(&mac(), &unix_req()).unwrap();
    let out = render(&plan, true);
    assert!(
        out.contains("Would run /bin/sh -c 'i=0; until launchctl bootstrap \"gui/$1\" \"$2\"; do"),
        "{out}"
    );
    assert!(
        out.contains("sleep 1; done' sh 501 /Users/alice/Library/LaunchAgents/keepnet.agent.plist"),
        "{out}"
    );
}

// ---- apply ---------------------------------------------------------------

#[test]
fn apply_writes_encodes_removes_and_orders() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a/b/unit.service");
    let task = dir.path().join("task.xml");
    let stale = dir.path().join("stale.txt");
    std::fs::write(&stale, "old").unwrap();
    let plan = Plan {
        files: vec![
            keepnet_agent::install::PlannedFile {
                path: nested.clone(),
                contents: "hello\n".into(),
                mode: Some(0o640),
                encoding: FileEncoding::Utf8,
            },
            keepnet_agent::install::PlannedFile {
                path: task.clone(),
                contents: "<a>é</a>".into(),
                mode: None,
                encoding: FileEncoding::Utf16LeBom,
            },
        ],
        remove: vec![stale.clone(), dir.path().join("never-existed")],
        ..Plan::default()
    };
    apply(&plan).unwrap();
    assert_eq!(std::fs::read_to_string(&nested).unwrap(), "hello\n");
    let bytes = std::fs::read(&task).unwrap();
    assert_eq!(&bytes[..2], [0xFF, 0xFE]);
    let units: Vec<u16> = bytes[2..]
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(String::from_utf16(&units).unwrap(), "<a>é</a>");
    assert!(!stale.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&nested).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }
    // Rewriting replaces (and shortens) the file.
    let mut again = plan.clone();
    again.files.truncate(1);
    again.files[0].contents = "x".into();
    apply(&again).unwrap();
    assert_eq!(std::fs::read_to_string(&nested).unwrap(), "x");
}

#[cfg(unix)]
#[test]
fn apply_runs_commands_in_order_and_reports_failures() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let sh = |script: String, ignore: bool| PlannedCommand {
        program: "sh".into(),
        args: vec!["-c".into(), script],
        ignore_failure: ignore,
    };
    let file = dir.path().join("made-by-plan");
    let plan = Plan {
        before: vec![sh(
            format!(
                "[ ! -e '{}' ] && echo before >> '{}'",
                file.display(),
                log.display()
            ),
            false,
        )],
        files: vec![keepnet_agent::install::PlannedFile {
            path: file.clone(),
            contents: "x".into(),
            mode: None,
            encoding: FileEncoding::Utf8,
        }],
        commands: vec![
            sh("exit 3".into(), true),
            sh(
                format!(
                    "[ -e '{}' ] && echo after >> '{}'",
                    file.display(),
                    log.display()
                ),
                false,
            ),
        ],
        ..Plan::default()
    };
    apply(&plan).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "before\nafter\n");

    let failing = Plan {
        commands: vec![
            sh("echo boom >&2; exit 2".into(), false),
            sh(format!("echo never >> '{}'", log.display()), false),
        ],
        ..Plan::default()
    };
    let err = err_text(apply(&failing));
    assert!(err.contains("boom"), "{err}");
    assert!(!std::fs::read_to_string(&log).unwrap().contains("never"));

    let missing = Plan {
        commands: vec![PlannedCommand {
            program: "keepnet-no-such-program".into(),
            args: vec![],
            ignore_failure: false,
        }],
        ..Plan::default()
    };
    assert!(err_text(apply(&missing)).contains("cannot run"));
    let ignored = Plan {
        commands: vec![PlannedCommand {
            ignore_failure: true,
            ..missing.commands[0].clone()
        }],
        ..Plan::default()
    };
    apply(&ignored).unwrap();
}

#[test]
fn apply_refuses_a_blocked_plan_without_touching_anything() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("unit");
    let plan = Plan {
        files: vec![keepnet_agent::install::PlannedFile {
            path: target.clone(),
            contents: "x".into(),
            mode: None,
            encoding: FileEncoding::Utf8,
        }],
        blockers: vec!["enroll first: nope".into()],
        ..Plan::default()
    };
    assert!(err_text(apply(&plan)).contains("enroll first"));
    assert!(!target.exists());
}

// ---- Reference copies in deploy/ ------------------------------------------

fn deploy_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy")
}

const HEADER: &str = "Reference copy of what `keepnet-agent install` generates for the user alice\n\
(placeholder paths: edit them, or let `keepnet-agent install` write the real file).";

/// What `deploy/<rel>` should contain: the header comment, then the generated file.
fn reference(rel: &str) -> (String, String) {
    let bin = "/usr/local/bin/keepnet-agent";
    match rel {
        "systemd/keepnet-agent.service" => {
            let plan = plan_install(&linux(), &req(bin)).unwrap();
            let header: String = HEADER.lines().map(|l| format!("# {l}\n")).collect();
            (plan.files[0].contents.clone(), header)
        }
        "launchd/keepnet.agent.plist" => {
            let plan = plan_install(&mac(), &req(bin)).unwrap();
            (
                plan.files[0].contents.clone(),
                format!("<!--\n{HEADER}\n-->\n"),
            )
        }
        "windows/keepnet-agent-task.xml" => {
            let plan = plan_install(&win(), &win_req()).unwrap();
            (
                plan.files[0].contents.clone(),
                format!("<!--\n{HEADER}\nThe installer writes this as UTF-16.\n-->\n"),
            )
        }
        other => panic!("unknown reference {other}"),
    }
}

/// Inserts the header: after the first line (the XML declaration) or, for
/// plists, after the DOCTYPE line; at the very top for the unit file.
fn with_header(rel: &str, generated: &str, header: &str) -> String {
    if rel.ends_with(".service") {
        return format!("{header}{generated}");
    }
    let marker = if rel.ends_with(".plist") {
        "<!DOCTYPE"
    } else {
        "<?xml"
    };
    let start = generated.find(marker).unwrap();
    let end = start + generated[start..].find('\n').unwrap() + 1;
    format!("{}{header}{}", &generated[..end], &generated[end..])
}

fn strip_header(rel: &str, text: &str) -> String {
    if rel.ends_with(".service") {
        return text
            .lines()
            .skip_while(|l| l.starts_with('#'))
            .map(|l| format!("{l}\n"))
            .collect();
    }
    let start = text.find("<!--").expect("header comment");
    let end = start + text[start..].find("-->\n").unwrap() + 4;
    format!("{}{}", &text[..start], &text[end..])
}

const REFERENCES: [&str; 3] = [
    "systemd/keepnet-agent.service",
    "launchd/keepnet.agent.plist",
    "windows/keepnet-agent-task.xml",
];

#[test]
fn deploy_reference_files_match_the_generator() {
    let update = std::env::var_os("KEEPNET_UPDATE_DEPLOY").is_some();
    for rel in REFERENCES {
        let (generated, header) = reference(rel);
        let path = deploy_dir().join(rel);
        if update {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, with_header(rel, &generated, &header)).unwrap();
            continue;
        }
        // A Windows checkout may have turned the line endings into CRLF.
        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
            .replace("\r\n", "\n");
        assert_eq!(
            strip_header(rel, &on_disk),
            generated,
            "deploy/{rel} drifted from the generator; regenerate with \
             KEEPNET_UPDATE_DEPLOY=1 cargo test -p keepnet-agent --test install deploy_reference"
        );
    }
}

// ---- The CLI -------------------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn cli_dry_run_prints_the_plan_and_writes_nothing() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg = dir.path().join("xdg");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    let config = dir.path().join("agent.toml");
    std::fs::write(&config, "# placeholder\n").unwrap();
    // As root the installer makes a system unit (and, without a user to run as,
    // wants --allow-root); unprivileged it makes a user unit under XDG_CONFIG_HOME.
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;

    let out = Command::new(env!("CARGO_BIN_EXE_keepnet-agent"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .env_remove("KEEPNET_AGENT_CONFIG")
        .env_remove("SUDO_USER")
        .args(["--config"])
        .arg(&config)
        .args(["install", "--dry-run", "--allow-root"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Dry run"), "{stdout}");
    let unit = if root {
        "/etc/systemd/system/keepnet-agent.service".to_string()
    } else {
        xdg.join("systemd/user/keepnet-agent.service")
            .display()
            .to_string()
    };
    assert!(stdout.contains(&format!("Would write {unit}")), "{stdout}");
    assert!(
        stdout.contains(&format!("run --config {}", config.display())),
        "{stdout}"
    );
    assert!(stdout.contains("Would run systemctl"), "{stdout}");

    // Nothing was written anywhere we pointed it.
    assert_eq!(std::fs::read_dir(&xdg).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
    // Uninstall's dry run prints its plan the same way.
    let out = Command::new(env!("CARGO_BIN_EXE_keepnet-agent"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .env_remove("KEEPNET_AGENT_CONFIG")
        .env_remove("SUDO_USER")
        .args(["uninstall", "--dry-run"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("Would remove"), "{stdout}");
    assert!(stdout.contains("Would run systemctl"), "{stdout}");
}

#[cfg(target_os = "linux")]
#[test]
fn cli_install_without_a_config_stops_before_changing_anything() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let xdg = dir.path().join("xdg");
    std::fs::create_dir_all(&xdg).unwrap();
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // A real run as root would write /etc/systemd/system; skip rather than risk it.
        return;
    }
    let out = Command::new(env!("CARGO_BIN_EXE_keepnet-agent"))
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", &xdg)
        .env_remove("KEEPNET_AGENT_CONFIG")
        .args(["install"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("enroll first: keepnet-agent join <hub-url> --token <token>"),
        "{stderr}"
    );
    assert_eq!(std::fs::read_dir(&xdg).unwrap().count(), 0);
}

// --- macOS launcher ---

mod macos_launcher {
    use super::*;
    use keepnet_agent::install::{PlannedCopy, UpgradeRequest, plan_upgrade};
    use keepnet_agent::launcher::{
        LAUNCHER_VERSION, LaunchScheme, parse_scheme, plist_program_arguments,
    };

    const LAUNCHER: &str =
        "/Users/alice/Library/Application Support/keepnet/keepnet-agent-launcher";
    const PLIST: &str = "/Users/alice/Library/LaunchAgents/keepnet.agent.plist";
    const INSTALLED: &str = "/Users/alice/.local/bin/keepnet-agent";
    const CONFIG: &str = "/Users/alice/Library/Application Support/keepnet/agent.toml";
    const NEW_BINARY: &str = "/Users/alice/Downloads/keepnet-agent-new";

    const LAUNCHER_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>keepnet.agent</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Users/alice/Library/Application Support/keepnet/keepnet-agent-launcher</string>
        <string>launch</string>
        <string>--agent</string>
        <string>/Users/alice/.local/bin/keepnet-agent</string>
        <string>--</string>
        <string>run</string>
        <string>--config</string>
        <string>/Users/alice/Library/Application Support/keepnet/agent.toml</string>
    </array>
</dict>
</plist>
"#;

    const DIRECT_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>keepnet.agent</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Users/alice/.local/bin/keepnet-agent</string>
        <string>run</string>
        <string>--config</string>
        <string>/Users/alice/Library/Application Support/keepnet/agent.toml</string>
    </array>
</dict>
</plist>
"#;

    fn no_launcher(_: &Path) -> Option<u32> {
        None
    }
    fn older_launcher(_: &Path) -> Option<u32> {
        Some(LAUNCHER_VERSION - 1)
    }
    fn current_launcher(_: &Path) -> Option<u32> {
        Some(LAUNCHER_VERSION)
    }
    fn newer_launcher(_: &Path) -> Option<u32> {
        Some(LAUNCHER_VERSION + 1)
    }
    fn launcher_plist(_: &Path) -> Option<String> {
        Some(LAUNCHER_PLIST.to_string())
    }
    fn direct_plist(_: &Path) -> Option<String> {
        Some(DIRECT_PLIST.to_string())
    }

    /// `no_launcher` here means there is no launcher file at all.
    fn with(launcher: fn(&Path) -> Option<u32>) -> Context {
        let mut ctx = mac();
        ctx.launcher_version = launcher;
        ctx.exists = |p| p != Path::new(LAUNCHER);
        ctx
    }

    fn upgrade_ctx(
        launcher: fn(&Path) -> Option<u32>,
        plist: fn(&Path) -> Option<String>,
    ) -> Context {
        let mut ctx = with(launcher);
        ctx.read_text = plist;
        ctx
    }

    fn up_req() -> UpgradeRequest {
        UpgradeRequest {
            binary: PathBuf::from(NEW_BINARY),
            start: true,
            ..UpgradeRequest::default()
        }
    }

    fn copy(from: &str, to: &str) -> PlannedCopy {
        PlannedCopy {
            from: PathBuf::from(from),
            to: PathBuf::from(to),
            mode: Some(0o755),
        }
    }

    fn scheme_of(plan: &Plan) -> LaunchScheme {
        let args = plist_program_arguments(text_of(plan)).unwrap();
        parse_scheme(&args).unwrap()
    }

    #[test]
    fn the_plist_runs_the_launcher_with_the_agent_as_its_argument() {
        let plan = plan_install(&mac(), &unix_req()).unwrap();
        assert_eq!(
            scheme_of(&plan),
            LaunchScheme::Launcher {
                launcher: LAUNCHER.into(),
                agent: "/usr/local/bin/keepnet-agent".into(),
                config: Some(CONFIG.into()),
            }
        );
        let args = plist_program_arguments(text_of(&plan)).unwrap();
        assert_eq!(
            args[1..5],
            ["launch", "--agent", "/usr/local/bin/keepnet-agent", "--"]
        );
        assert_eq!(args[5..], ["run", "--config", CONFIG]);
    }

    #[test]
    fn the_launcher_is_copied_when_missing_or_older() {
        for launcher in [no_launcher, older_launcher] {
            let plan = plan_install(&with(launcher), &unix_req()).unwrap();
            assert_eq!(
                plan.copies,
                [copy("/usr/local/bin/keepnet-agent", LAUNCHER)]
            );
        }
        let out = render(&plan_install(&mac(), &unix_req()).unwrap(), true);
        assert!(
            out.contains(&format!(
                "Would copy /usr/local/bin/keepnet-agent to {LAUNCHER}"
            )),
            "{out}"
        );
    }

    #[test]
    fn a_current_or_newer_launcher_is_left_alone() {
        for launcher in [current_launcher, newer_launcher] {
            let plan = plan_install(&with(launcher), &unix_req()).unwrap();
            assert!(plan.copies.is_empty(), "{:?}", plan.copies);
            // The plist still runs it.
            assert!(matches!(
                scheme_of(&plan),
                LaunchScheme::Launcher { launcher, .. } if launcher == LAUNCHER
            ));
        }
    }

    #[test]
    fn a_fresh_install_says_the_launcher_holds_the_grant() {
        let plan = plan_install(&with(no_launcher), &unix_req()).unwrap();
        let notes = plan.notes.join("\n");
        assert!(
            notes.contains(&format!("goes to the launcher, {LAUNCHER}")),
            "{notes}"
        );
        assert!(
            notes.contains(&format!("paste {LAUNCHER}, click Open")),
            "{notes}"
        );
        assert!(notes.contains("Cmd+Shift+G"), "{notes}");
        assert!(notes.contains("keepnet-agent-launcher"), "{notes}");
        assert!(!notes.contains("Moving to the launcher"), "{notes}");
        assert!(!notes.contains("Replacing the binary"), "{notes}");
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn moving_from_a_direct_install_asks_for_the_grant_once_more() {
        let mut ctx = with(no_launcher);
        ctx.read_text = direct_plist;
        let plan = plan_install(&ctx, &unix_req()).unwrap();
        let notes = plan.notes.join("\n");
        assert!(
            notes.contains(&format!(
                "Moving to the launcher: grant Full Disk Access once more, to {LAUNCHER}; you can remove the old keepnet-agent entry"
            )),
            "{notes}"
        );
        assert_eq!(plan.copies.len(), 1);
        // An earlier launcher plist is not a migration.
        ctx.read_text = launcher_plist;
        let notes = plan_install(&ctx, &unix_req()).unwrap().notes.join("\n");
        assert!(!notes.contains("Moving to the launcher"), "{notes}");
    }

    #[test]
    fn a_replaced_launcher_warns_that_the_grant_is_gone() {
        let plan = plan_install(&with(older_launcher), &unix_req()).unwrap();
        let warnings = plan.warnings.join("\n");
        assert!(warnings.contains(LAUNCHER), "{warnings}");
        assert!(warnings.contains("was replaced"), "{warnings}");
        assert!(warnings.contains("granted again"), "{warnings}");
        assert!(warnings.contains("remove the old"), "{warnings}");
        assert_eq!(plan.copies.len(), 1);
    }

    #[test]
    fn a_kept_launcher_says_the_grant_stays() {
        let plan = plan_install(&with(current_launcher), &unix_req()).unwrap();
        let notes = plan.notes.join("\n");
        assert!(notes.contains("is current"), "{notes}");
        assert!(notes.contains("grant stays"), "{notes}");
        assert!(notes.contains("nothing to do"), "{notes}");
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn no_start_still_copies_the_launcher_but_runs_no_launchctl() {
        let mut r = unix_req();
        r.start = false;
        let plan = plan_install(&with(no_launcher), &r).unwrap();
        assert!(plan.commands.is_empty() && plan.before.is_empty());
        assert_eq!(plan.copies.len(), 1);
    }

    #[test]
    fn uninstall_removes_the_launcher() {
        let plan = plan_uninstall(&mac(), &UninstallRequest::default()).unwrap();
        assert!(plan.remove.contains(&PathBuf::from(LAUNCHER)));
        assert!(plan.remove.contains(&PathBuf::from(PLIST)));
        let notes = plan.notes.join("\n");
        assert!(notes.contains("Full Disk Access"), "{notes}");
        assert!(notes.contains(LAUNCHER), "{notes}");
    }

    #[test]
    fn upgrade_from_a_launcher_install_replaces_only_the_agent() {
        let ctx = upgrade_ctx(current_launcher, launcher_plist);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert!(
            plan.summary.starts_with("Upgraded the Keepnet agent"),
            "{}",
            plan.summary
        );
        assert_eq!(plan.copies, [copy(NEW_BINARY, INSTALLED)]);
        assert_eq!(
            scheme_of(&plan),
            LaunchScheme::Launcher {
                launcher: LAUNCHER.into(),
                agent: INSTALLED.into(),
                config: Some(CONFIG.into()),
            }
        );
        assert_eq!(lines(&plan)[0], "launchctl bootout gui/501/keepnet.agent");
        assert_eq!(plan.commands.len(), 2);
        let notes = plan.notes.join("\n");
        assert!(notes.contains("grant stays"), "{notes}");
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    }

    #[test]
    fn upgrade_copies_the_launcher_from_the_new_binary_when_it_is_older() {
        let ctx = upgrade_ctx(older_launcher, launcher_plist);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        // The installed agent still holds the old version while plans are
        // made, so the launcher must come from this binary. The agent is copied
        // first: if that fails, the launcher (and its grant) is untouched.
        assert_eq!(
            plan.copies,
            [copy(NEW_BINARY, INSTALLED), copy(NEW_BINARY, LAUNCHER)]
        );
        assert!(plan.warnings.join("\n").contains("granted again"));
    }

    #[test]
    fn upgrade_from_a_direct_install_moves_to_the_launcher() {
        let ctx = upgrade_ctx(no_launcher, direct_plist);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert_eq!(
            plan.copies,
            [copy(NEW_BINARY, INSTALLED), copy(NEW_BINARY, LAUNCHER)]
        );
        assert_eq!(
            scheme_of(&plan),
            LaunchScheme::Launcher {
                launcher: LAUNCHER.into(),
                agent: INSTALLED.into(),
                config: Some(CONFIG.into()),
            }
        );
        let notes = plan.notes.join("\n");
        assert!(notes.contains("Moving to the launcher"), "{notes}");
        assert!(plan.summary.starts_with("Upgraded the Keepnet agent"));
    }

    #[test]
    fn upgrade_keeps_a_custom_config_and_falls_back_to_the_default() {
        let custom = |_: &Path| {
            Some(LAUNCHER_PLIST.replace(
                "/Users/alice/Library/Application Support/keepnet/agent.toml",
                "/Users/alice/work/agent.toml",
            ))
        };
        let ctx = upgrade_ctx(current_launcher, custom);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert_eq!(
            scheme_of(&plan).config(),
            Some("/Users/alice/work/agent.toml")
        );

        let no_config = |_: &Path| {
            Some(DIRECT_PLIST.replace(
                "        <string>--config</string>\n        <string>/Users/alice/Library/Application Support/keepnet/agent.toml</string>\n",
                "",
            ))
        };
        let ctx = upgrade_ctx(current_launcher, no_config);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert_eq!(scheme_of(&plan).config(), Some(CONFIG));
    }

    #[test]
    fn upgrade_without_a_launch_agent_says_to_install() {
        let err = err_text(plan_upgrade(&with(current_launcher), &up_req()));
        assert!(
            err.contains(&format!(
                "no LaunchAgent from `keepnet-agent install` was found at {PLIST}"
            )),
            "{err}"
        );
        assert!(err.contains("run `keepnet-agent install`"), "{err}");

        let ctx = upgrade_ctx(current_launcher, |_| Some("<plist/>".to_string()));
        let err = err_text(plan_upgrade(&ctx, &up_req()));
        assert!(err.contains("doesn't look like one"), "{err}");
    }

    #[test]
    fn upgrade_run_from_the_installed_path_copies_no_agent() {
        let ctx = upgrade_ctx(current_launcher, launcher_plist);
        let mut r = up_req();
        r.binary = PathBuf::from(INSTALLED);
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert!(plan.copies.is_empty(), "{:?}", plan.copies);
        // An older launcher is still replaced, from this binary.
        let ctx = upgrade_ctx(older_launcher, launcher_plist);
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert_eq!(plan.copies, [copy(INSTALLED, LAUNCHER)]);
    }

    #[test]
    fn upgrade_without_start_stops_the_agent_and_does_not_start_it() {
        let ctx = upgrade_ctx(current_launcher, launcher_plist);
        let mut r = up_req();
        r.start = false;
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert!(plan.commands.is_empty());
        // The job is booted out first (it may not be loaded: failure is fine),
        // so the files are replaced under a stopped agent and the note's
        // `launchctl bootstrap` works.
        assert_eq!(
            plan.before.iter().map(cmd_line).collect::<Vec<_>>(),
            ["launchctl bootout gui/501/keepnet.agent"]
        );
        assert!(plan.before[0].ignore_failure);
        assert_eq!(plan.copies, [copy(NEW_BINARY, INSTALLED)]);
        let notes = plan.notes.join("\n");
        assert!(
            notes.contains(&format!("launchctl bootstrap gui/501 {PLIST}")),
            "{notes}"
        );
        // Started upgrades leave the job to the bootout/bootstrap commands.
        let started = plan_upgrade(&ctx, &up_req()).unwrap();
        assert!(started.before.is_empty(), "{:?}", started.before);
    }

    #[test]
    fn a_launcher_that_does_not_answer_is_replaced_with_the_grant_warning() {
        // The file is there (`exists`) but `launcher-version` gave nothing.
        let mut ctx = upgrade_ctx(no_launcher, launcher_plist);
        ctx.exists = yes;
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        let warnings = plan.warnings.join("\n");
        assert!(warnings.contains(LAUNCHER), "{warnings}");
        assert!(warnings.contains("was replaced"), "{warnings}");
        assert!(
            warnings.contains("didn't answer as a launcher"),
            "{warnings}"
        );
        assert!(
            warnings.contains(&format!("granted again to {LAUNCHER}")),
            "{warnings}"
        );
        assert!(warnings.contains("remove the old"), "{warnings}");
        assert_eq!(
            plan.copies,
            [copy(NEW_BINARY, INSTALLED), copy(NEW_BINARY, LAUNCHER)]
        );
        // A launcher that is simply missing is not a replacement.
        let ctx = upgrade_ctx(no_launcher, launcher_plist);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn upgrade_as_root_follows_an_install_made_with_allow_root() {
        let mut ctx = upgrade_ctx(current_launcher, launcher_plist);
        ctx.is_elevated = true;
        ctx.uid = Some(0);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert!(plan.warnings.join("\n").contains("for root"));
        assert_eq!(plan.copies, [copy(NEW_BINARY, INSTALLED)]);
        // Not elevated: nothing changes.
        let ctx = upgrade_ctx(current_launcher, launcher_plist);
        assert!(plan_upgrade(&ctx, &up_req()).unwrap().warnings.is_empty());
    }

    #[test]
    fn a_launcher_copied_from_a_binary_says_it_must_have_the_launcher() {
        let mut r = unix_req();
        r.binary = PathBuf::from("/opt/old/keepnet-agent");
        let plan = plan_install(&with(no_launcher), &r).unwrap();
        assert_eq!(plan.copies, [copy("/opt/old/keepnet-agent", LAUNCHER)]);
        let notes = plan.notes.join("\n");
        assert!(
            notes.contains("a copy of /opt/old/keepnet-agent"),
            "{notes}"
        );
        assert!(notes.contains("a release that has the launcher"), "{notes}");
    }

    #[test]
    fn upgrade_needs_the_new_binary_to_exist() {
        let mut ctx = upgrade_ctx(current_launcher, launcher_plist);
        ctx.exists = |p| p != Path::new(NEW_BINARY);
        let plan = plan_upgrade(&ctx, &up_req()).unwrap();
        assert!(
            plan.blockers.join("\n").contains("doesn't exist"),
            "{:?}",
            plan.blockers
        );
    }
}

// --- Linux upgrade ---

mod linux_upgrade {
    use super::*;
    use keepnet_agent::install::{PlannedCopy, UpgradeRequest, plan_upgrade};

    const USER_UNIT: &str = "/home/alice/.config/systemd/user/keepnet-agent.service";
    const SYSTEM_UNIT: &str = "/etc/systemd/system/keepnet-agent.service";
    const BOB_USER_UNIT: &str = "/home/bob/.config/systemd/user/keepnet-agent.service";

    fn user_unit_text() -> String {
        "[Unit]\nDescription=Keepnet agent\n\n[Service]\n\
         ExecStart=/home/alice/.local/bin/keepnet-agent run --config /home/alice/.config/keepnet/agent.toml\n\
         Restart=always\n\n[Install]\nWantedBy=default.target\n"
            .to_string()
    }

    fn system_unit_text() -> String {
        "[Unit]\nDescription=Keepnet agent\n\n[Service]\nUser=bob\n\
         ExecStart=\"/opt/keep net/keepnet-agent\" run --config \"/home/bob/100%%/agent.toml\"\n\
         Restart=always\n\n[Install]\nWantedBy=multi-user.target\n"
            .to_string()
    }

    /// Reads the units an earlier `install` would have written.
    fn units(p: &Path) -> Option<String> {
        match p.to_str()? {
            USER_UNIT => Some(user_unit_text()),
            SYSTEM_UNIT => Some(system_unit_text()),
            _ => None,
        }
    }

    fn no_units(_: &Path) -> Option<String> {
        None
    }

    fn upgrade_req(binary: &str) -> UpgradeRequest {
        UpgradeRequest {
            binary: PathBuf::from(binary),
            start: true,
            ..UpgradeRequest::default()
        }
    }

    #[test]
    fn user_unit_upgrade_copies_the_binary_and_restarts() {
        let mut ctx = linux();
        ctx.read_text = units;
        let plan = plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")).unwrap();
        assert!(
            plan.summary.starts_with("Upgraded the Keepnet agent"),
            "{}",
            plan.summary
        );
        assert!(
            plan.summary.contains("systemd user service"),
            "{}",
            plan.summary
        );
        assert_eq!(
            plan.copies,
            [PlannedCopy {
                from: PathBuf::from("/tmp/new/keepnet-agent"),
                to: PathBuf::from("/home/alice/.local/bin/keepnet-agent"),
                mode: Some(0o755),
            }]
        );
        // The unit keeps pointing at the installed binary and config.
        let unit = text_of(&plan);
        assert!(
            unit.contains(
                "ExecStart=/home/alice/.local/bin/keepnet-agent run --config \
                 /home/alice/.config/keepnet/agent.toml"
            ),
            "{unit}"
        );
        assert_eq!(plan.files[0].path, PathBuf::from(USER_UNIT));
        assert_eq!(
            lines(&plan),
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable keepnet-agent.service",
                "systemctl --user restart keepnet-agent.service"
            ]
        );
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    }

    #[test]
    fn user_unit_upgrade_without_start_says_how_to_restart() {
        let mut ctx = linux();
        ctx.read_text = units;
        let mut r = upgrade_req("/tmp/new/keepnet-agent");
        r.start = false;
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert!(
            !lines(&plan).iter().any(|l| l.contains("restart")),
            "{:?}",
            lines(&plan)
        );
        assert!(
            plan.notes
                .iter()
                .any(|n| n.contains("systemctl --user restart keepnet-agent.service")),
            "{:?}",
            plan.notes
        );
    }

    #[test]
    fn system_unit_upgrade_keeps_its_user_binary_and_config() {
        let mut ctx = linux_root();
        ctx.sudo_user = Some("alice".into());
        ctx.read_text = units;
        let mut r = upgrade_req("/tmp/new/keepnet-agent");
        r.system = true;
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert!(
            plan.summary.starts_with("Upgraded the Keepnet agent"),
            "{}",
            plan.summary
        );
        assert_eq!(
            plan.copies,
            [PlannedCopy {
                from: PathBuf::from("/tmp/new/keepnet-agent"),
                to: PathBuf::from("/opt/keep net/keepnet-agent"),
                mode: Some(0o755),
            }]
        );
        assert_eq!(plan.files[0].path, PathBuf::from(SYSTEM_UNIT));
        let unit = text_of(&plan);
        // Bob, not the user who ran sudo.
        assert!(unit.contains("User=bob\n"), "{unit}");
        assert!(
            unit.contains(
                "ExecStart=\"/opt/keep net/keepnet-agent\" run --config \"/home/bob/100%%/agent.toml\""
            ),
            "{unit}"
        );
        assert_eq!(
            lines(&plan),
            [
                "systemctl daemon-reload",
                "systemctl enable keepnet-agent.service",
                "systemctl restart keepnet-agent.service"
            ]
        );
    }

    #[test]
    fn running_the_installed_binary_copies_nothing() {
        let mut ctx = linux();
        ctx.read_text = units;
        let plan =
            plan_upgrade(&ctx, &upgrade_req("/home/alice/.local/bin/keepnet-agent")).unwrap();
        assert!(plan.copies.is_empty(), "{:?}", plan.copies);
        assert!(
            lines(&plan).iter().any(|l| l.contains("restart")),
            "it still restarts the agent"
        );
    }

    #[test]
    fn no_unit_is_an_error_that_says_to_install() {
        let mut ctx = linux();
        ctx.read_text = no_units;
        let e = err_text(plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")));
        assert!(
            e.contains(&format!(
                "no systemd unit from `keepnet-agent install` was found at {USER_UNIT}; run \
                 `keepnet-agent install`"
            )),
            "{e}"
        );
        let mut ctx = linux_root();
        ctx.sudo_user = Some("bob".into());
        ctx.read_text = no_units;
        let e = err_text(plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")));
        assert!(e.contains(SYSTEM_UNIT), "{e}");
    }

    /// Reads one unit at a time: the system unit when `system`, else the user's.
    fn only_system_unit(p: &Path) -> Option<String> {
        (p.to_str()? == SYSTEM_UNIT).then(system_unit_text)
    }

    fn only_bobs_user_unit(p: &Path) -> Option<String> {
        (p.to_str()? == BOB_USER_UNIT).then(user_unit_text)
    }

    #[test]
    fn upgrading_in_the_wrong_scope_says_which_scope_the_agent_is_in() {
        // A system unit, upgrade run without sudo.
        let mut ctx = linux();
        ctx.read_text = only_system_unit;
        let e = err_text(plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")));
        assert!(
            e.contains("installed as a system unit")
                && e.contains("run `sudo keepnet-agent upgrade`"),
            "{e}"
        );
        assert!(!e.contains("run `keepnet-agent install`"), "{e}");

        // A user unit (bob's), upgrade run with sudo by bob.
        let mut ctx = linux_root();
        ctx.sudo_user = Some("bob".into());
        ctx.read_text = only_bobs_user_unit;
        let e = err_text(plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")));
        assert!(
            e.contains("installed as a user unit")
                && e.contains(BOB_USER_UNIT)
                && e.contains("run `keepnet-agent upgrade` without sudo"),
            "{e}"
        );
        assert!(!e.contains("run `keepnet-agent install`"), "{e}");

        // Neither: install is the right suggestion.
        let mut ctx = linux();
        ctx.read_text = no_units;
        let e = err_text(plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")));
        assert!(e.contains("run `keepnet-agent install`"), "{e}");
    }

    #[test]
    fn a_system_upgrade_keeps_the_units_user() {
        let mut ctx = linux_root();
        ctx.sudo_user = Some("alice".into());
        ctx.read_text = units;
        let mut r = upgrade_req("/tmp/new/keepnet-agent");
        r.system = true;
        // Naming the same user is fine.
        r.user = Some("bob".into());
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert!(text_of(&plan).contains("User=bob\n"), "{}", text_of(&plan));
        // Naming someone else would change who it runs as.
        r.user = Some("carol".into());
        let e = err_text(plan_upgrade(&ctx, &r));
        assert!(
            e.contains("the unit runs as bob; `upgrade` doesn't change who it runs as")
                && e.contains("install --system --user carol"),
            "{e}"
        );
    }

    #[test]
    fn a_system_unit_without_a_user_keeps_running_as_root() {
        fn root_unit(p: &Path) -> Option<String> {
            (p.to_str()? == SYSTEM_UNIT).then(|| {
                "[Unit]\nDescription=Keepnet agent\n\n[Service]\n\
                 ExecStart=/usr/local/bin/keepnet-agent run --config /root/.config/keepnet/agent.toml\n\
                 Restart=always\n\n[Install]\nWantedBy=multi-user.target\n"
                    .to_string()
            })
        }
        // alice ran sudo, but the unit ran as root and still does.
        let mut ctx = linux_root();
        ctx.sudo_user = Some("alice".into());
        ctx.read_text = root_unit;
        let plan = plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")).unwrap();
        assert!(plan.summary.contains("running as root"), "{}", plan.summary);
        assert!(text_of(&plan).contains("User=root\n"), "{}", text_of(&plan));
        assert!(
            plan.blockers.iter().all(|b| !b.contains("alice")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn a_unit_that_install_didnt_write_is_an_error() {
        fn odd(_: &Path) -> Option<String> {
            Some("[Service]\nExecStart=/bin/sleep 100\n".into())
        }
        let mut ctx = linux();
        ctx.read_text = odd;
        let e = err_text(plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")));
        assert!(e.contains("run `keepnet-agent install`"), "{e}");
    }

    #[test]
    fn system_flag_needs_root_and_user_flag_needs_system() {
        let mut ctx = linux();
        ctx.read_text = units;
        let mut r = upgrade_req("/tmp/new/keepnet-agent");
        r.system = true;
        assert!(err_text(plan_upgrade(&ctx, &r)).contains("--system needs root"));
        let mut r = upgrade_req("/tmp/new/keepnet-agent");
        r.user = Some("bob".into());
        assert!(err_text(plan_upgrade(&ctx, &r)).contains("--user only works with --system"));
    }

    #[test]
    fn a_missing_new_binary_blocks_a_real_upgrade() {
        fn nothing_exists(_: &Path) -> bool {
            false
        }
        let mut ctx = linux();
        ctx.read_text = units;
        ctx.exists = nothing_exists;
        let plan = plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")).unwrap();
        assert!(
            plan.blockers.iter().any(|b| b.contains("doesn't exist")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn the_dry_run_shows_the_copy_before_the_restart() {
        let mut ctx = linux();
        ctx.read_text = units;
        let plan = plan_upgrade(&ctx, &upgrade_req("/tmp/new/keepnet-agent")).unwrap();
        let dry = render(&plan, true);
        let copy = "Would copy /tmp/new/keepnet-agent to /home/alice/.local/bin/keepnet-agent";
        assert!(dry.contains(copy), "{dry}");
        assert!(
            dry.find(copy).unwrap() < dry.find("Would run systemctl --user restart").unwrap(),
            "{dry}"
        );
        let done = render(&plan, false);
        assert!(
            done.contains("Copied /tmp/new/keepnet-agent to /home/alice/.local/bin/keepnet-agent"),
            "{done}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn applying_the_copy_replaces_the_binary_atomically_with_mode_755() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("new");
        let to = dir.path().join("bin").join("keepnet-agent");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(&from, "new version").unwrap();
        std::fs::write(&to, "old version").unwrap();
        keepnet_agent::install::copy_binary(&PlannedCopy {
            from: from.clone(),
            to: to.clone(),
            mode: Some(0o755),
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "new version");
        assert_eq!(
            std::fs::metadata(&to).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // No temporary file stays behind.
        assert_eq!(std::fs::read_dir(to.parent().unwrap()).unwrap().count(), 1);
    }
}

// --- Windows upgrade/stop ---

mod windows_upgrade {
    use super::*;
    use keepnet_agent::install::{PlannedCopy, UpgradeRequest, plan_upgrade};
    use std::time::Duration;

    const INSTALLED: &str = r"D:\Tools\Keepnet\keepnet-agent.exe";
    const CONFIG: &str = r"D:\Data\keepnet\agent.toml";
    const DOWNLOADED: &str = r"C:\Users\alice\Downloads\keepnet-agent.exe";
    const TASK_XML: &str = r"C:\Users\alice\AppData\Local\keepnet\keepnet-agent-task.xml";
    const SERVICE_LINE: &str = r#""D:\Tools\Keepnet\keepnet-agent.exe" service --config "D:\Data\keepnet\agent.toml" --log-file "D:\Data\keepnet\agent.log""#;

    /// The task XML `install` writes for a binary and config.
    fn task_xml(binary: &str, config: &str) -> String {
        let mut r = req(binary);
        r.config_path = Some(PathBuf::from(config));
        plan_install(&win(), &r).unwrap().files[0].contents.clone()
    }

    fn installed_task(path: &Path) -> Option<String> {
        (path == Path::new(TASK_XML)).then(|| task_xml(INSTALLED, CONFIG))
    }

    /// The same binary, spelled in capitals.
    fn installed_task_shouting(path: &Path) -> Option<String> {
        (path == Path::new(TASK_XML)).then(|| task_xml(&INSTALLED.to_uppercase(), CONFIG))
    }

    fn with_task() -> Context {
        let mut ctx = win();
        ctx.read_text = installed_task;
        ctx
    }

    fn with_service() -> Context {
        let mut ctx = elevated_win();
        ctx.service_installed = true;
        ctx.service_command_line = Some(SERVICE_LINE.to_string());
        ctx
    }

    fn upgrade_req(binary: &str) -> UpgradeRequest {
        UpgradeRequest {
            binary: PathBuf::from(binary),
            start: true,
            ..UpgradeRequest::default()
        }
    }

    fn bins(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn install_over_a_task_that_runs_another_binary_stops_both() {
        let mut ctx = win();
        ctx.read_text = installed_task;
        let plan = plan_install(&ctx, &win_req()).unwrap();
        // The task is ended first, then the agents are stopped: the other way
        // round, its restart policy would start the agent again.
        assert_eq!(lines(&plan)[0], "schtasks /End /TN Keepnet Agent");
        let stop = plan.stop.as_ref().unwrap();
        assert_eq!(
            stop.binaries,
            bins(&[r"C:\Program Files\Keepnet\keepnet-agent.exe", INSTALLED])
        );
        assert_eq!(
            stop.status_file,
            Some(PathBuf::from(
                r"C:\Users\alice\AppData\Roaming\keepnet\agent-status.json"
            ))
        );
        let out = render(&plan, true);
        assert!(out.contains("Would stop the agent named in"), "{out}");
        assert!(out.contains(&format!("every running {INSTALLED}")), "{out}");

        // The same binary (any spelling) is listed once.
        let mut ctx = win();
        ctx.read_text = installed_task_shouting;
        let plan = plan_install(&ctx, &req(INSTALLED)).unwrap();
        assert_eq!(plan.stop.as_ref().unwrap().binaries, bins(&[INSTALLED]));
    }

    #[test]
    fn uninstall_stops_the_agent_the_task_runs() {
        let plan = plan_uninstall(&with_task(), &UninstallRequest::default()).unwrap();
        assert_eq!(
            lines(&plan),
            [
                "schtasks /End /TN Keepnet Agent",
                "schtasks /Delete /TN Keepnet Agent /F"
            ]
        );
        let stop = plan.stop.as_ref().unwrap();
        assert_eq!(stop.binaries, bins(&[INSTALLED]));
        // The config the task runs, not the default one.
        assert_eq!(
            stop.status_file,
            Some(PathBuf::from(r"D:\Data\keepnet\agent-status.json"))
        );
        assert_eq!(stop.timeout, Duration::from_secs(15));
        assert_eq!(stop.grace, Duration::ZERO);
        assert!(render(&plan, true).contains("Would stop"));
    }

    #[test]
    fn service_install_and_uninstall_stop_the_agents() {
        // Reinstalling over a service that runs another binary and config.
        let plan = plan_install(&with_service(), &service_req()).unwrap();
        assert_eq!(lines(&plan)[0], "sc.exe stop keepnet-agent");
        let stop = plan.stop.as_ref().unwrap();
        assert_eq!(
            stop.binaries,
            bins(&[r"C:\Program Files\Keepnet\keepnet-agent.exe", INSTALLED])
        );
        assert_eq!(
            stop.status_file,
            Some(PathBuf::from(
                r"C:\Users\alice\AppData\Roaming\keepnet\agent-status.json"
            ))
        );
        assert_eq!(stop.grace, Duration::from_secs(20));

        let svc = UninstallRequest {
            service: true,
            ..UninstallRequest::default()
        };
        let plan = plan_uninstall(&with_service(), &svc).unwrap();
        assert_eq!(
            lines(&plan),
            ["sc.exe stop keepnet-agent", "sc.exe delete keepnet-agent"]
        );
        let stop = plan.stop.as_ref().unwrap();
        assert_eq!(stop.binaries, bins(&[INSTALLED]));
        assert_eq!(
            stop.status_file,
            Some(PathBuf::from(r"D:\Data\keepnet\agent-status.json"))
        );
        assert_eq!(stop.grace, Duration::from_secs(20));
    }

    #[test]
    fn upgrading_the_task_stops_copies_and_registers_it_again() {
        let plan = plan_upgrade(&with_task(), &upgrade_req(DOWNLOADED)).unwrap();
        assert!(
            plan.summary.starts_with("Upgraded the Keepnet agent"),
            "{}",
            plan.summary
        );
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert_eq!(
            plan.copies,
            [PlannedCopy {
                from: PathBuf::from(DOWNLOADED),
                to: PathBuf::from(INSTALLED),
                mode: None,
            }]
        );
        let stop = plan.stop.as_ref().unwrap();
        assert_eq!(stop.binaries, bins(&[INSTALLED]));
        assert_eq!(
            stop.status_file,
            Some(PathBuf::from(r"D:\Data\keepnet\agent-status.json"))
        );
        assert_eq!(stop.grace, Duration::ZERO);
        // The task is ended first, then it is registered again with the paths
        // it already had, and started.
        let l = lines(&plan);
        assert_eq!(l.len(), 3, "{l:?}");
        assert_eq!(l[0], "schtasks /End /TN Keepnet Agent");
        assert!(
            l[1].starts_with("schtasks /Create /TN Keepnet Agent /XML "),
            "{l:?}"
        );
        assert_eq!(l[2], "schtasks /Run /TN Keepnet Agent");
        assert_eq!(plan.files[0].path, PathBuf::from(TASK_XML));
        let xml = text_of(&plan);
        assert!(
            xml.contains(&format!(
                "&quot;{INSTALLED}&quot; run --config &quot;{CONFIG}&quot;"
            )),
            "{xml}"
        );
        assert!(!xml.contains("Downloads"), "{xml}");
        let notes = plan.notes.join("\n");
        assert!(
            notes.contains(&format!("{DOWNLOADED} was copied over {INSTALLED}")),
            "{notes}"
        );
        assert!(notes.contains(&format!("{INSTALLED}.old")), "{notes}");

        let out = render(&plan, true);
        assert!(out.contains("Would stop"), "{out}");
        assert!(
            out.contains(&format!("Would copy {DOWNLOADED} to {INSTALLED}")),
            "{out}"
        );
        let at = |what: &str| out.find(what).unwrap_or_else(|| panic!("{what} in {out}"));
        assert!(at("schtasks /End") < at("Would stop"), "{out}");
        assert!(at("Would stop") < at("Would copy"), "{out}");
        assert!(at("Would copy") < at("Would write"), "{out}");
        assert!(at("Would write") < at("schtasks /Create"), "{out}");

        // Without --no-start nothing runs it, and the note says so.
        let mut r = upgrade_req(DOWNLOADED);
        r.start = false;
        let plan = plan_upgrade(&with_task(), &r).unwrap();
        assert!(!lines(&plan).iter().any(|l| l.contains("/Run")));
        assert!(plan.notes.join("\n").contains("Not started"));
    }

    #[test]
    fn upgrading_the_binary_that_is_already_installed_copies_nothing() {
        for spelling in [
            INSTALLED,
            r"d:/tools/keepnet/KEEPNET-AGENT.EXE",
            r"\\?\D:\Tools\Keepnet\keepnet-agent.exe",
        ] {
            let plan = plan_upgrade(&with_task(), &upgrade_req(spelling)).unwrap();
            assert!(plan.copies.is_empty(), "{spelling}");
            assert_eq!(plan.stop.as_ref().unwrap().binaries, bins(&[INSTALLED]));
            assert!(plan.summary.starts_with("Upgraded the Keepnet agent"));
            assert!(plan.notes.join("\n").contains("nothing was copied"));
            assert!(!render(&plan, true).contains("Would copy"));
        }
    }

    #[test]
    fn upgrading_without_an_installed_task_says_to_install() {
        let err = err_text(plan_upgrade(&win(), &upgrade_req(DOWNLOADED)));
        assert!(err.contains("no startup task"), "{err}");
        assert!(err.contains("keepnet-agent install"), "{err}");
        assert!(err.contains(TASK_XML), "{err}");
        // A file that isn't one of ours says the same.
        fn junk(_: &Path) -> Option<String> {
            Some("<Task/>".to_string())
        }
        let mut ctx = win();
        ctx.read_text = junk;
        assert!(err_text(plan_upgrade(&ctx, &upgrade_req(DOWNLOADED))).contains("no startup task"));
    }

    #[test]
    fn upgrade_blocks_when_the_new_binary_is_missing() {
        fn only_the_xml(p: &Path) -> bool {
            p != Path::new(DOWNLOADED)
        }
        let mut ctx = with_task();
        ctx.exists = only_the_xml;
        let plan = plan_upgrade(&ctx, &upgrade_req(DOWNLOADED)).unwrap();
        assert!(
            plan.blockers.iter().any(|b| b.contains("doesn't exist")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn upgrading_the_service_stops_copies_and_starts_without_touching_its_settings() {
        let plan = plan_upgrade(&with_service(), &{
            let mut r = upgrade_req(DOWNLOADED);
            r.service = true;
            r
        })
        .unwrap();
        assert!(
            plan.summary.starts_with("Upgraded the Keepnet agent"),
            "{}",
            plan.summary
        );
        assert_eq!(
            lines(&plan),
            ["sc.exe stop keepnet-agent", "sc.exe start keepnet-agent"]
        );
        assert!(plan.before[0].ignore_failure);
        // The service can already be running again (error 1056) by the time
        // it is started: that is no failure.
        assert!(plan.commands[0].ignore_failure);
        // Never `sc.exe config`: it would clear the stored password.
        assert!(!lines(&plan).iter().any(|l| l.starts_with("sc.exe config")));
        assert!(plan.files.is_empty() && plan.remove.is_empty());
        let stop = plan.stop.as_ref().unwrap();
        assert_eq!(stop.binaries, bins(&[INSTALLED]));
        assert_eq!(
            stop.status_file,
            Some(PathBuf::from(r"D:\Data\keepnet\agent-status.json"))
        );
        // `sc.exe stop` is asynchronous: the service gets time to exit.
        assert_eq!(stop.grace, Duration::from_secs(20));
        assert_eq!(
            plan.copies,
            [PlannedCopy {
                from: PathBuf::from(DOWNLOADED),
                to: PathBuf::from(INSTALLED),
                mode: None,
            }]
        );
        let notes = plan.notes.join("\n");
        assert!(notes.contains("password"), "{notes}");

        // The same order in the rendered plan: stop, copy, then start.
        let out = render(&plan, true);
        let at = |what: &str| out.find(what).unwrap_or_else(|| panic!("{what} in {out}"));
        assert!(at("sc.exe stop") < at("Would stop"), "{out}");
        assert!(at("Would stop") < at("Would copy"), "{out}");
        assert!(at("Would copy") < at("sc.exe start"), "{out}");

        // --no-start leaves it stopped, and says how to start it.
        let mut r = upgrade_req(DOWNLOADED);
        r.service = true;
        r.start = false;
        let plan = plan_upgrade(&with_service(), &r).unwrap();
        assert_eq!(lines(&plan), ["sc.exe stop keepnet-agent"]);
        assert!(plan.notes.join("\n").contains("sc.exe start keepnet-agent"));

        // Already the installed binary: nothing to copy.
        let mut r = upgrade_req(INSTALLED);
        r.service = true;
        assert!(plan_upgrade(&with_service(), &r).unwrap().copies.is_empty());
    }

    #[test]
    fn upgrade_blocks_when_the_installed_binary_is_missing() {
        // The definition names a binary that isn't there (or a path that was
        // misread): nothing may be copied to a made-up place.
        fn no_installed(p: &Path) -> bool {
            p != Path::new(INSTALLED)
        }
        let mut ctx = with_task();
        ctx.exists = no_installed;
        let plan = plan_upgrade(&ctx, &upgrade_req(DOWNLOADED)).unwrap();
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.contains(INSTALLED) && b.contains("startup task")),
            "{:?}",
            plan.blockers
        );

        let mut ctx = with_service();
        ctx.exists = no_installed;
        let mut r = upgrade_req(DOWNLOADED);
        r.service = true;
        let plan = plan_upgrade(&ctx, &r).unwrap();
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.contains(INSTALLED) && b.contains("service")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn upgrading_the_service_needs_administrator_and_an_existing_service() {
        let mut r = upgrade_req(DOWNLOADED);
        r.service = true;
        let mut ctx = with_service();
        ctx.is_elevated = false;
        let err = err_text(plan_upgrade(&ctx, &r));
        assert!(err.contains("Administrator"), "{err}");

        let err = err_text(plan_upgrade(&elevated_win(), &r));
        assert!(err.contains("keepnet-agent install --service"), "{err}");
        assert!(err.contains("no Windows service"), "{err}");

        // Flags that belong to other systems are refused before any lookup.
        let mut r = upgrade_req(DOWNLOADED);
        r.system = true;
        assert!(err_text(plan_upgrade(&with_task(), &r)).contains("Linux"));
        let mut r = upgrade_req(DOWNLOADED);
        r.service = true;
        assert!(err_text(plan_upgrade(&mac(), &r)).contains("Windows"));
    }
}
