//! Keepnet hub: web UI, login, agent connections and the file relay.
//!
//! The binary is a thin CLI over this library; tests (and the end-to-end
//! suite) start a hub in-process with [`start`].

pub mod agents;
pub mod audit;
pub mod auth;
pub mod cli;
pub mod config;
pub mod db;
pub mod error;
pub mod fileops;
pub mod http;
pub mod index;
pub mod nodes;
pub mod preview;
pub mod state;
pub mod tls;
pub mod transfer_jobs;
pub mod user;
pub mod util;
pub mod work;
pub mod zipstream;

pub use config::Config;

use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use state::{AppState, Shared};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// A hub that is serving. Drop-safe: call [`RunningHub::shutdown`] to stop
/// it cleanly.
pub struct RunningHub {
    /// The address actually bound (useful with port 0).
    pub addr: SocketAddr,
    state: Shared,
    server: JoinHandle<()>,
    tls: Option<Arc<tls::TlsServer>>,
}

impl RunningHub {
    /// The shared state, for tests that want to look inside.
    pub fn state(&self) -> &Shared {
        &self.state
    }

    /// Re-reads the TLS certificate and key files and serves the new pair
    /// to new connections (connections already open keep theirs). `Ok(false)`
    /// when the hub isn't serving TLS. On error the previous certificate stays
    /// in use.
    pub fn reload_tls(&self) -> Result<bool> {
        match &self.tls {
            None => Ok(false),
            Some(tls) => tls.reload().map(|()| true),
        }
    }

    /// Resolves when the server stops on its own (e.g. a fatal error).
    pub async fn wait(&mut self) {
        let _ = (&mut self.server).await;
    }

    /// Stops the hub cleanly: first no new requests and no new file changes
    /// (transfer jobs stop at their next safe point); then it waits, at most
    /// `shutdown_grace_secs`, for the file changes already running to finish
    /// with the nodes still connected (so their audit rows and library
    /// updates are written); then it closes the agent connections and waits
    /// (a few seconds at most) for in-flight requests.
    pub async fn shutdown(self) {
        let grace = Duration::from_secs(self.state.config.shutdown_grace_secs);
        self.state.begin_drain();
        let running = self.state.work.running();
        if running > 0 {
            tracing::info!("waiting for {running} running file change(s) to finish");
            if !self.state.work.wait_idle(grace).await {
                tracing::warn!(
                    "{} file change(s) were still running after {}s; stopping them (they can \
                     be repeated: the audit log shows what completed)",
                    self.state.work.running(),
                    grace.as_secs()
                );
            }
        }
        self.state.shutdown.cancel();
        self.state.agents.close_all();
        let abort = self.server.abort_handle();
        if tokio::time::timeout(Duration::from_secs(5), self.server)
            .await
            .is_err()
        {
            abort.abort();
        }
    }
}

/// Opens and migrates the database, binds `config.listen` (port 0 allowed)
/// and serves until [`RunningHub::shutdown`].
pub async fn start(config: Config) -> Result<RunningHub> {
    config.validate()?;
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("creating data dir {}", config.data_dir.display()))?;
    let db = db::Db::open(&config.db_path())
        .with_context(|| format!("opening database {}", config.db_path().display()))?;
    // Built-in ignore patterns that arrived with this version reach a hub
    // that saved its list earlier.
    match db.call(index::settings::offer_new_defaults).await {
        Ok(added) if !added.is_empty() => tracing::info!(
            "added {} new default pattern(s) to the index ignore list; agents rescan on connect",
            added.len()
        ),
        Ok(_) => {}
        Err(e) => tracing::warn!("could not add the new default ignore patterns: {e}"),
    }
    let index_path = config.index_db_path();
    let index = index::IndexStore::open(&index_path)
        .with_context(|| format!("opening index database {}", index_path.display()))?;

    if !config.cookie_secure() {
        tracing::warn!(
            "session cookies are sent without the Secure attribute (loopback http or insecure_cookies); \
             serve the hub over HTTPS for anything but local use"
        );
    }
    if config.dev_mode {
        tracing::warn!("dev_mode is on: development-only behavior is enabled");
    }

    // Load the certificate before binding anything: a bad pair is a startup error.
    let tls = match &config.tls {
        Some(paths) => Some(Arc::new(tls::TlsServer::load(paths)?)),
        None => None,
    };

    auth::password::warm_dummy_hash();
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
    let addr = listener.local_addr()?;
    let scheme = if tls.is_some() { "https" } else { "http" };
    let state = AppState::new(config, db, index);
    match &state.ui_dir {
        Some(d) => tracing::info!("serving the web UI from {}", d.display()),
        None => tracing::info!("no web UI directory found; serving a placeholder page"),
    }
    let app = http::router(state.clone());

    // Find the preview tools in the background, so the first preview
    // doesn't wait for it.
    {
        let state = state.clone();
        tokio::spawn(async move {
            state.previews.tools().await;
        });
    }

    // Housekeeping: drop expired sessions and stale join tokens (also once
    // at startup, since the first interval tick fires immediately).
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            loop {
                tokio::select! {
                    _ = state.shutdown.cancelled() => return,
                    _ = tick.tick() => {
                        let now = util::now_ms();
                        let _ = state
                            .db
                            .call(move |c| {
                                auth::session::purge_expired(c, now)?;
                                nodes::purge_join_tokens(c, now)
                            })
                            .await;
                    }
                }
            }
        });
    }

    if let Some(tls) = &tls {
        tls::spawn_reloader(tls.clone(), tls::RELOAD_POLL, state.shutdown.clone());
    }

    // File management housekeeping: purge expired trash, drop abandoned
    // upload sessions.
    http::trash::spawn_auto_purge(state.clone());
    http::upload::spawn_cleanup(state.clone());
    // Copies and moves between nodes: resume what was left unfinished.
    transfer_jobs::TransferJobs::spawn(state.clone());

    // The server stops taking requests when the shutdown *begins*; the rest
    // (agent connections, running jobs) stops when it ends.
    let shutdown = state.draining.clone();
    let make_service = app.into_make_service_with_connect_info::<SocketAddr>();
    let server = match &tls {
        Some(tls) => {
            // `tap_io` gives axum's connect-info (the client's address, for
            // rate limiting) a listener type it knows how to read.
            let listener = tls.listener(listener).tap_io(|_| {});
            tokio::spawn(async move {
                let serve = axum::serve(listener, make_service)
                    .with_graceful_shutdown(async move { shutdown.cancelled().await });
                if let Err(e) = serve.await {
                    tracing::error!("server error: {e}");
                }
            })
        }
        None => tokio::spawn(async move {
            let serve = axum::serve(listener, make_service)
                .with_graceful_shutdown(async move { shutdown.cancelled().await });
            if let Err(e) = serve.await {
                tracing::error!("server error: {e}");
            }
        }),
    };
    tracing::info!("keepnet hub listening on {scheme}://{addr}");
    Ok(RunningHub {
        addr,
        state,
        server,
        tls,
    })
}
