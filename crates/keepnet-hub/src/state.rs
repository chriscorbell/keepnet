//! Shared application state.

use crate::agents::{AgentRegistry, Transfers};
use crate::auth::ratelimit::RateLimiter;
use crate::config::Config;
use crate::db::{Db, DbError};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_util::sync::CancellationToken;

pub struct AppState {
    pub config: Config,
    /// Whether session cookies carry `Secure` (decided once at startup).
    pub cookie_secure: bool,
    pub db: Db,
    pub limiter: RateLimiter,
    pub agents: AgentRegistry,
    pub transfers: Transfers,
    /// Cancelled when the hub is shutting down.
    pub shutdown: CancellationToken,
    /// Directory the web UI is served from, if any.
    pub ui_dir: Option<std::path::PathBuf>,
    setup_done: AtomicBool,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(config: Config, db: Db) -> Shared {
        let cookie_secure = config.cookie_secure();
        let ui_dir = crate::http::ui::resolve_ui_dir(config.ui_dir.as_deref());
        Arc::new(AppState {
            config,
            cookie_secure,
            db,
            limiter: RateLimiter::new(),
            agents: AgentRegistry::new(),
            transfers: Transfers::new(),
            shutdown: CancellationToken::new(),
            ui_dir,
            setup_done: AtomicBool::new(false),
        })
    }

    /// True once an owner account exists (cached after the first yes).
    pub async fn setup_done(&self) -> Result<bool, DbError> {
        if self.setup_done.load(Ordering::Relaxed) {
            return Ok(true);
        }
        let exists: bool = self
            .db
            .call(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0)))
            .await?;
        if exists {
            self.setup_done.store(true, Ordering::Relaxed);
        }
        Ok(exists)
    }

    pub fn mark_setup_done(&self) {
        self.setup_done.store(true, Ordering::Relaxed);
    }
}
