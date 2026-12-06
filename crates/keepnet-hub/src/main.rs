//! `keepnet-hub`: command-line entry point.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use keepnet_hub::{Config, start, user};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "keepnet-hub", version, about = "Keepnet hub")]
struct Cli {
    /// Path to the TOML config file.
    #[arg(long, global = true, env = "KEEPNET_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the hub (the default).
    Serve,
    /// Check that the hub is answering on its listen port, for container
    /// and service health checks. Exits 0 when it is, 1 (with the reason) when not.
    Healthcheck,
    /// Manage the owner account.
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    /// Create the owner, or change the owner's password and sign out every session.
    SetPassword {
        /// Username (default: the existing owner, or "owner" for a new one).
        #[arg(long)]
        username: Option<String>,
        /// Read the password from stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
}

fn main() -> Result<()> {
    // `keepnet-hub preview-worker ...`: a sandboxed subprocess for preview
    // libraries (see keepnet_hub::preview::pdf). No config, no logging setup.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("preview-worker") {
        std::process::exit(keepnet_hub::preview::pdf::worker_main(&args[2..]));
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let config = Config::load(cli.config.as_deref())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => runtime.block_on(serve(config)),
        Command::Healthcheck => match runtime.block_on(keepnet_hub::tls::probe_session(&config)) {
            Ok(()) => Ok(()),
            Err(e) => {
                eprintln!("unhealthy: {e:#}");
                std::process::exit(1);
            }
        },
        Command::User {
            command:
                UserCommand::SetPassword {
                    username,
                    password_stdin,
                },
        } => {
            let password = read_password(password_stdin)?;
            let out = runtime.block_on(user::set_owner_password(
                &config,
                username.as_deref(),
                &password,
            ))?;
            if out.created {
                eprintln!("Created owner {:?}.", out.username);
            } else {
                eprintln!(
                    "Updated the password for {:?} and signed out {} session(s).",
                    out.username, out.sessions_ended
                );
            }
            Ok(())
        }
    }
}

async fn serve(config: Config) -> Result<()> {
    let hub = start(config).await?;
    let state = hub.state().clone();
    let mut hub = hub;
    let mut reload = reload_signal();
    loop {
        tokio::select! {
            _ = shutdown_signal() => {
                tracing::info!("shutting down");
                hub.shutdown().await;
                return Ok(());
            }
            _ = hub.wait() => {
                state.shutdown.cancel();
                bail!("the server stopped unexpectedly");
            }
            _ = reload.recv() => match hub.reload_tls() {
                Ok(true) => tracing::info!("reloaded the TLS certificate (SIGHUP)"),
                Ok(false) => tracing::info!("SIGHUP ignored: the hub isn't serving TLS"),
                Err(e) => tracing::error!(
                    "reloading the TLS certificate failed; still serving the previous one: {e:#}"
                ),
            },
        }
    }
}

/// SIGHUP on Unix; never fires elsewhere.
struct ReloadSignal(#[cfg(unix)] Option<tokio::signal::unix::Signal>);

fn reload_signal() -> ReloadSignal {
    #[cfg(unix)]
    {
        let sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
            .map_err(|e| tracing::warn!("cannot listen for SIGHUP: {e}"))
            .ok();
        ReloadSignal(sig)
    }
    #[cfg(not(unix))]
    {
        ReloadSignal()
    }
}

impl ReloadSignal {
    async fn recv(&mut self) {
        #[cfg(unix)]
        if let Some(sig) = &mut self.0 {
            sig.recv().await;
            return;
        }
        std::future::pending::<()>().await
    }
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = ctrl_c.await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = ctrl_c.await;
    }
}

/// Reads a password from stdin, prompting twice without echo on a terminal.
fn read_password(from_stdin: bool) -> Result<String> {
    let stdin = std::io::stdin();
    if from_stdin || !stdin.is_terminal() {
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        let password = line.trim_end_matches(['\r', '\n']).to_string();
        if password.is_empty() {
            bail!("no password on stdin");
        }
        return Ok(password);
    }
    let first = prompt_hidden("New password: ")?;
    let second = prompt_hidden("Repeat password: ")?;
    if first != second {
        bail!("the passwords don't match");
    }
    Ok(first)
}

fn prompt_hidden(prompt: &str) -> Result<String> {
    let mut err = std::io::stderr();
    write!(err, "{prompt}")?;
    err.flush()?;
    let _guard = EchoGuard::off();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .context("reading password")?;
    writeln!(err)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Turns terminal echo off (via `stty`) until dropped. Does nothing where
/// `stty` isn't available.
struct EchoGuard(bool);

impl EchoGuard {
    fn off() -> Self {
        let ok = std::process::Command::new("stty")
            .arg("-echo")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        EchoGuard(ok)
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        if self.0 {
            let _ = std::process::Command::new("stty").arg("echo").status();
        }
    }
}
