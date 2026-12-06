//! `keepnet-agent` command line. All logic lives in the library.

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::io::IsTerminal;
use std::path::PathBuf;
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
    Run,
    /// Print the version.
    Version,
    // `install` and `doctor` arrive with M6.
}

fn main() {
    let cli = Cli::parse();
    init_logging();
    if let Err(err) = real_main(cli) {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
}

fn real_main(cli: Cli) -> Result<()> {
    let config_path = cli
        .config
        .unwrap_or_else(keepnet_agent::default_config_path);
    match cli.command {
        Command::Version => {
            println!(
                "keepnet-agent {} (protocol {}, {}-{})",
                env!("CARGO_PKG_VERSION"),
                keepnet_proto::PROTOCOL_VERSION,
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            Ok(())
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
            println!("Start the agent with: keepnet-agent run");
            Ok(())
        }),
        Command::Run => run_async(async {
            let shutdown = CancellationToken::new();
            tokio::spawn(wait_for_signal(shutdown.clone()));
            keepnet_agent::run(&config_path, shutdown).await
        }),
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
fn run_async<F: std::future::Future<Output = Result<()>>>(fut: F) -> Result<()> {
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
