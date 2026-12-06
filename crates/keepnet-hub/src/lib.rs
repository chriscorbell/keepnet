//! Keepnet hub: web UI, login, agent connections and the file relay.
//!
//! The binary is a thin CLI over this library; tests (and the end-to-end
//! suite) start a hub in-process with [`start`].

pub mod agents;
pub mod audit;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod http;
pub mod index;
pub mod nodes;
pub mod preview;
pub mod state;
pub mod user;
pub mod util;
pub mod zipstream;

pub use config::Config;

use anyhow::{Context, Result};
use state::{AppState, Shared};
use std::net::SocketAddr;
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
}

impl RunningHub {
    /// The shared state, for tests that want to look inside.
    pub fn state(&self) -> &Shared {
        &self.state
    }

    /// Resolves when the server stops on its own (e.g. a fatal error).
    pub async fn wait(&mut self) {
        let _ = (&mut self.server).await;
    }

    /// Stops accepting connections, closes agent connections and waits (a
    /// few seconds at most) for in-flight requests.
    pub async fn shutdown(self) {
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
        tracing::warn!("dev_mode is on: /api/v1/dev/* is enabled");
    }

    auth::password::warm_dummy_hash();
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
    let addr = listener.local_addr()?;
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

    let shutdown = state.shutdown.clone();
    let server = tokio::spawn(async move {
        let serve = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move { shutdown.cancelled().await });
        if let Err(e) = serve.await {
            tracing::error!("server error: {e}");
        }
    });
    tracing::info!("keepnet hub listening on {addr}");
    Ok(RunningHub {
        addr,
        state,
        server,
    })
}
