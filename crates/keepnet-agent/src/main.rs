//! `keepnet-agent` command line. All logic lives in the library.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use keepnet_agent::{container, doctor, install, status};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "keepnet-agent",
    about = "Serves this machine's files to a Keepnet hub",
    disable_version_flag = true
)]
struct Cli {
    /// Path of the agent config file.
    #[arg(long, global = true, env = "KEEPNET_AGENT_CONFIG", value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Enroll this machine with a hub using a one-time join token.
    Join {
        /// Base URL of the hub, for example https://hub.example.lan
        hub_url: String,
        /// Join token created in the hub's admin page.
        #[arg(long, env = "KEEPNET_JOIN_TOKEN", hide_env_values = true)]
        token: String,
        /// Allow plain http, only for a loopback hub (127.0.0.1, localhost, ::1).
        #[arg(long)]
        allow_insecure_http: bool,
        /// PEM file with the CA certificate that signed the hub's certificate.
        #[arg(long, value_name = "PEM")]
        ca_cert: Option<PathBuf>,
    },
    /// Connect to the hub and serve files until stopped.
    ///
    /// Without a config file, and with KEEPNET_HUB_URL and KEEPNET_JOIN_TOKEN
    /// set (container images), enrolls first. Once enrolled, those variables
    /// are ignored.
    Run {
        /// Append the log to this file instead of standard error.
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,
    },
    /// Install the agent as a service that starts at login or boot.
    ///
    /// Linux: a systemd user unit (or, run as root, a system unit that runs
    /// as --user). macOS: a LaunchAgent. Windows: a startup task for the
    /// current user, or a Windows service with --service.
    Install {
        /// Print the files and commands without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Linux: install a system unit (needs root) that runs as --user.
        #[arg(long)]
        system: bool,
        /// The user the agent runs as (Linux system unit). Default: the
        /// user who ran sudo.
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
        /// Windows: install a Windows service (needs Administrator).
        #[arg(long)]
        service: bool,
        /// Windows service mode: the account the service logs on as, for
        /// example .\alice
        #[arg(long, value_name = "ACCOUNT")]
        service_account: Option<String>,
        /// Allow the agent to run as root or Administrator (not recommended).
        #[arg(long)]
        allow_root: bool,
        /// The agent binary the service runs (default: this one).
        #[arg(long, value_name = "PATH")]
        binary: Option<PathBuf>,
        /// Install without starting the agent now.
        #[arg(long)]
        no_start: bool,
    },
    /// Replace the installed agent with this binary and restart it.
    ///
    /// Run the new binary (for example straight from the download): it finds
    /// the existing install, stops the running agent, copies itself over the
    /// installed binary and starts it again. The config file stays. On macOS
    /// the Full Disk Access grant stays too.
    Upgrade {
        /// Print the files and commands without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Linux: upgrade the system unit (needs root).
        #[arg(long)]
        system: bool,
        /// The user the system unit runs as (Linux).
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
        /// Windows: upgrade the Windows service (needs Administrator).
        #[arg(long)]
        service: bool,
        /// Replace the binary without starting the agent again.
        #[arg(long)]
        no_start: bool,
    },
    /// Stop the agent and remove what `install` set up. The config file stays.
    Uninstall {
        /// Print the files and commands without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Linux: remove the system unit (needs root).
        #[arg(long)]
        system: bool,
        /// The user the system unit ran as (Linux).
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
        /// Windows: remove the Windows service (needs Administrator).
        #[arg(long)]
        service: bool,
    },
    /// Check the setup (config, permissions, hub connection, watch limits,
    /// macOS Full Disk Access) and say how to fix each problem.
    Doctor {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Time limit for each network step, in seconds.
        #[arg(long, default_value_t = 10, value_name = "SECS")]
        timeout: u64,
    },
    /// Exit 0 when the running agent is connected (or reconnecting), 1 when
    /// not. Reads the status file the agent keeps next to its config; for
    /// container health checks.
    Healthcheck,
    /// Print the version.
    Version,
    /// Run as a Windows service (started by the service manager).
    #[command(hide = true)]
    Service {
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,
    },
    /// macOS launcher: run the agent as a child (the LaunchAgent runs this from
    /// the launcher copy; see `keepnet_agent::launcher`).
    #[command(hide = true)]
    Launch {
        /// The agent binary to run.
        #[arg(long, value_name = "PATH")]
        agent: PathBuf,
        /// The agent's arguments, after `--`.
        #[arg(last = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Print the launcher version this binary would install (macOS launcher).
    #[command(hide = true, name = "launcher-version")]
    LauncherVersion,
}

fn main() {
    let cli = Cli::parse();
    let log_file = match &cli.command {
        Command::Run { log_file } | Command::Service { log_file } => log_file.clone(),
        _ => None,
    };
    if let Err(err) = init_logging(log_file.as_deref()) {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
    match real_main(cli) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    }
}

/// Log files are rotated once at startup: a file over this size is renamed
/// to `<name>.old` (replacing the previous one).
const LOG_ROTATE_BYTES: u64 = 10 << 20;

fn init_logging(log_file: Option<&Path>) -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    match log_file {
        None => builder
            .with_writer(std::io::stderr)
            .with_ansi(std::io::stderr().is_terminal())
            .init(),
        Some(path) => {
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("cannot create {}", dir.display()))?;
            }
            if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
                let mut old = path.as_os_str().to_owned();
                old.push(".old");
                let _ = std::fs::rename(path, PathBuf::from(old));
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("cannot open the log file {}", path.display()))?;
            builder
                .with_writer(std::sync::Mutex::new(file))
                .with_ansi(false)
                .init();
        }
    }
    Ok(())
}

fn real_main(cli: Cli) -> Result<i32> {
    let explicit_config = cli.config.is_some();
    let config_path = cli
        .config
        .unwrap_or_else(keepnet_agent::default_config_path);
    let config_path = std::path::absolute(&config_path).unwrap_or(config_path);
    match cli.command {
        Command::Version => {
            println!(
                "keepnet-agent {} (protocol {}, {}-{})",
                keepnet_proto::VERSION,
                keepnet_proto::PROTOCOL_VERSION,
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            Ok(0)
        }
        Command::Join {
            hub_url,
            token,
            allow_insecure_http,
            ca_cert,
        } => run_async(async {
            let opts = keepnet_agent::JoinOptions {
                allow_insecure_http,
                ca_cert,
            };
            let joined = keepnet_agent::join(&hub_url, &token, &config_path, opts).await?;
            println!(
                "Enrolled as node \"{}\". Config written to {}.",
                joined.node_name,
                config_path.display()
            );
            println!(
                "Start the agent with `keepnet-agent run`, or install it as a service with \
                 `keepnet-agent install`."
            );
            Ok(0)
        }),
        Command::Run { .. } => run_async(async {
            match container::bootstrap(&config_path, |k| std::env::var(k).ok()).await? {
                container::Bootstrap::Enrolled { node_name } => tracing::info!(
                    "enrolled as node {node_name:?}; config written to {}",
                    config_path.display()
                ),
                container::Bootstrap::AlreadyEnrolled {
                    token_ignored: true,
                } => tracing::info!(
                    "already enrolled ({} exists); ignoring {}",
                    config_path.display(),
                    container::ENV_JOIN_TOKEN
                ),
                _ => {}
            }
            let shutdown = CancellationToken::new();
            tokio::spawn(wait_for_signal(shutdown.clone()));
            keepnet_agent::run(&config_path, shutdown).await?;
            Ok(0)
        }),
        Command::Install {
            dry_run,
            system,
            user,
            service,
            service_account,
            allow_root,
            binary,
            no_start,
        } => {
            let binary = match binary {
                Some(b) => std::path::absolute(&b)
                    .with_context(|| format!("bad binary path {}", b.display()))?,
                None => current_binary()?,
            };
            let ctx = install::Context::detect()?;
            let req = install::InstallRequest {
                binary,
                config_path: explicit_config.then(|| config_path.clone()),
                system,
                user,
                service,
                service_account,
                allow_root,
                start: !no_start,
            };
            let plan = install::plan_install(&ctx, &req)?;
            finish_plan(&plan, dry_run)
        }
        Command::Upgrade {
            dry_run,
            system,
            user,
            service,
            no_start,
        } => {
            let ctx = install::Context::detect()?;
            let req = install::UpgradeRequest {
                binary: current_binary()?,
                system,
                user,
                service,
                start: !no_start,
            };
            let plan = install::plan_upgrade(&ctx, &req)?;
            finish_plan(&plan, dry_run)
        }
        Command::Launch { agent, args } => keepnet_agent::launcher::launch(&agent, &args),
        Command::LauncherVersion => {
            println!("{}", keepnet_agent::launcher::LAUNCHER_VERSION);
            Ok(0)
        }
        Command::Uninstall {
            dry_run,
            system,
            user,
            service,
        } => {
            let ctx = install::Context::detect()?;
            let req = install::UninstallRequest {
                system,
                user,
                service,
            };
            let plan = install::plan_uninstall(&ctx, &req)?;
            finish_plan(&plan, dry_run)
        }
        Command::Doctor { json, timeout } => run_async(async {
            let opts = doctor::DoctorOptions {
                config_path: config_path.clone(),
                timeout: Duration::from_secs(timeout.max(1)),
                env: doctor::DoctorEnv::detect(),
            };
            let report = doctor::run(&opts).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", doctor::render_text(&report, use_color()));
            }
            Ok(if report.failed() { 1 } else { 0 })
        }),
        Command::Healthcheck => {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let current = status::read_status(&config_path);
            match status::health(current.as_ref(), now_ms) {
                status::Health::Healthy(why) => {
                    println!("healthy: {why}");
                    Ok(0)
                }
                status::Health::Unhealthy(why) => {
                    println!("unhealthy: {why}");
                    Ok(1)
                }
            }
        }
        Command::Service { log_file } => {
            #[cfg(windows)]
            {
                install::run_windows_service(config_path, log_file)?;
                Ok(0)
            }
            #[cfg(not(windows))]
            {
                let _ = log_file;
                anyhow::bail!("`service` is only used by the Windows service manager")
            }
        }
    }
}

/// Prints the plan, then applies it unless this is a dry run.
fn finish_plan(plan: &install::Plan, dry_run: bool) -> Result<i32> {
    if !dry_run {
        install::apply(plan)?;
    }
    print!("{}", install::render(plan, dry_run));
    Ok(0)
}

/// ANSI colors in `doctor` output: only on a terminal, never with
/// `NO_COLOR` set, and not on Windows, whose classic console prints the
/// escape codes literally.
fn use_color() -> bool {
    std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
        && !cfg!(windows)
}

/// The running binary's absolute path. On Unix symlinks are resolved; on
/// Windows `canonicalize` would return a `\\?\` path that service managers
/// don't handle well, so the path is only made absolute.
fn current_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find the path of this program")?;
    if cfg!(windows) {
        Ok(std::path::absolute(&exe).unwrap_or(exe))
    } else {
        Ok(std::fs::canonicalize(&exe).unwrap_or(exe))
    }
}

/// A small runtime: the agent is idle most of the time. The blocking pool is
/// generous because file system calls on a hung network mount block their
/// thread until the OS gives up; a few dead mounts must not starve everything
/// else. Idle threads exit after a few seconds, so the cap costs nothing when
/// unused.
fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(128)
        .thread_keep_alive(Duration::from_secs(5))
        .enable_all()
        .build()?)
}

/// Runs `fut` to completion on a fresh runtime, then shuts the runtime down
/// without waiting more than 2 s for blocking tasks: dropping a runtime waits
/// for them, and one stuck on a dead mount would hang the exit forever.
fn run_async<T, F: std::future::Future<Output = Result<T>>>(fut: F) -> Result<T> {
    let rt = runtime()?;
    let result = rt.block_on(fut);
    rt.shutdown_timeout(Duration::from_secs(2));
    result
}

#[cfg(unix)]
async fn wait_for_signal(shutdown: CancellationToken) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    tracing::info!("shutting down");
    shutdown.cancel();
}

#[cfg(not(unix))]
async fn wait_for_signal(shutdown: CancellationToken) {
    if tokio::signal::ctrl_c().await.is_ok() {
        tracing::info!("shutting down");
        shutdown.cancel();
    }
}
