//! Session, first-run setup, login and logout.

use super::extract::ApiJson;
use crate::audit;
use crate::auth::guard::OptionalUser;
use crate::auth::password::{dummy_hash_async, hash_password_async, verify_password_async};
use crate::auth::session;
use crate::auth::{AuthUser, ClientInfo};
use crate::config::Config;
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use crate::util::now_ms;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use keepnet_proto::ErrorCode;
use keepnet_proto::api::{LoginRequest, MIN_PASSWORD_LEN, SessionInfo, SetupRequest, UserInfo};
use keepnet_proto::routes;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::time::Duration;

/// Delay added to every failed login.
const FAILURE_DELAY: Duration = Duration::from_millis(250);
const MAX_PASSWORD_LEN: usize = 1024;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::SESSION, get(get_session))
        .route(routes::SETUP, post(setup))
        .route(routes::LOGIN, post(login))
        .route(routes::LOGOUT, post(logout))
        .route(routes::LOGOUT_ALL, post(logout_all))
}

fn info(setup_required: bool, username: Option<String>, config: &Config) -> SessionInfo {
    SessionInfo {
        setup_required,
        user: username.map(|username| UserInfo { username }),
        version: env!("CARGO_PKG_VERSION").to_string(),
        dev_mode: config.dev_mode,
        source_url: config.effective_source_url(),
    }
}

fn with_cookie(cookie: &str, body: impl IntoResponse) -> Response {
    let mut resp = body.into_response();
    if let Ok(v) = HeaderValue::from_str(cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

async fn get_session(
    State(state): State<Shared>,
    OptionalUser(user): OptionalUser,
) -> ApiResult<Json<SessionInfo>> {
    let setup_required = !state.setup_done().await?;
    Ok(Json(info(
        setup_required,
        user.map(|s| s.username),
        &state.config,
    )))
}

fn validate_username(raw: &str) -> Result<String, ApiErr> {
    let name = raw.trim();
    let len = name.chars().count();
    if len == 0 || len > 64 {
        return Err(ApiErr::invalid("username must be 1 to 64 characters"));
    }
    if name.chars().any(char::is_control) {
        return Err(ApiErr::invalid("username contains a control character"));
    }
    Ok(name.to_string())
}

pub fn validate_password(password: &str) -> Result<(), ApiErr> {
    let len = password.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(ApiErr::invalid(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if len > MAX_PASSWORD_LEN {
        return Err(ApiErr::invalid("password is too long"));
    }
    Ok(())
}

async fn setup(
    State(state): State<Shared>,
    client: ClientInfo,
    ApiJson(req): ApiJson<SetupRequest>,
) -> ApiResult<Response> {
    let username = validate_username(&req.username)?;
    validate_password(&req.password)?;
    if state.setup_done().await? {
        return Err(ApiErr::new(
            ErrorCode::AlreadySetUp,
            "the owner account already exists",
        ));
    }
    let hash = hash_password_async(req.password).await?;
    let now = now_ms();
    let (name, ua, ip) = (
        username.clone(),
        client.user_agent.clone(),
        client.ip.clone(),
    );
    let token = state
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?;
            if exists {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO users(username, password_hash, created_at) VALUES (?1, ?2, ?3)",
                params![name, hash, now],
            )?;
            let user_id = tx.last_insert_rowid();
            let token = session::create(&tx, user_id, &ua, &ip, now)?;
            audit::insert(&tx, "owner", "auth.setup", &name, "ok", &format!("ip {ip}"))?;
            tx.commit()?;
            Ok(Some(token))
        })
        .await?;
    let Some(token) = token else {
        return Err(ApiErr::new(
            ErrorCode::AlreadySetUp,
            "the owner account already exists",
        ));
    };
    state.mark_setup_done();
    Ok(with_cookie(
        &session::set_cookie(&token, state.cookie_secure),
        Json(info(false, Some(username), &state.config)),
    ))
}

async fn login(
    State(state): State<Shared>,
    client: ClientInfo,
    ApiJson(req): ApiJson<LoginRequest>,
) -> ApiResult<Response> {
    let username: String = req.username.trim().chars().take(64).collect();
    let ip_key = format!("ip:{}", client.ip);
    let user_key = format!("user:{}", username.to_lowercase());
    let keys = [ip_key.as_str(), user_key.as_str()];

    if !state.setup_done().await? {
        return Err(ApiErr::new(
            ErrorCode::SetupRequired,
            "create the owner account first",
        ));
    }
    // Check and count the attempt in one step so a parallel burst cannot all
    // pass the check before any failure is recorded; a success clears it.
    if let Err(wait) = state.limiter.reserve(&keys) {
        let mut err = ApiErr::new(
            ErrorCode::RateLimited,
            "too many failed sign-in attempts; wait before trying again",
        );
        err.0.retry_after_ms = Some(wait.as_millis().max(1) as u64);
        return Err(err);
    }

    let lookup = username.clone();
    let user: Option<(i64, String, String)> = state
        .db
        .call(move |c| {
            c.query_row(
                "SELECT id, username, password_hash FROM users WHERE username = ?1",
                [&lookup],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
        .await?;

    let (stored, found) = match &user {
        Some((_, _, hash)) => (hash.clone(), true),
        None => (dummy_hash_async().await, false),
    };
    let ok = {
        let _slot = state
            .verify_slots
            .acquire()
            .await
            .map_err(|_| ApiErr::internal("password verification unavailable"))?;
        verify_password_async(req.password, stored).await && found
    };

    let Some((user_id, canonical, _)) = user.filter(|_| ok) else {
        audit::record(
            &state.db,
            "anonymous",
            "auth.login_failed",
            &username,
            "unauthorized",
            &format!("ip {}", client.ip),
        )
        .await;
        tokio::time::sleep(FAILURE_DELAY).await;
        return Err(ApiErr::new(
            ErrorCode::Unauthorized,
            "invalid username or password",
        ));
    };

    state.limiter.reset(&keys);
    let now = now_ms();
    let (ua, ip) = (client.user_agent.clone(), client.ip.clone());
    let token = state
        .db
        .call(move |c| {
            session::purge_expired(c, now)?;
            session::create(c, user_id, &ua, &ip, now)
        })
        .await?;
    audit::record(
        &state.db,
        "owner",
        "auth.login",
        &canonical,
        "ok",
        &format!("ip {}", client.ip),
    )
    .await;
    Ok(with_cookie(
        &session::set_cookie(&token, state.cookie_secure),
        Json(info(false, Some(canonical), &state.config)),
    ))
}

async fn logout(State(state): State<Shared>, AuthUser(s): AuthUser) -> ApiResult<Response> {
    let hash = s.token_hash.clone();
    state.db.call(move |c| session::delete(c, &hash)).await?;
    audit::record(&state.db, "owner", "auth.logout", &s.username, "ok", "").await;
    Ok(with_cookie(
        &session::clear_cookie(state.cookie_secure),
        StatusCode::NO_CONTENT,
    ))
}

async fn logout_all(State(state): State<Shared>, AuthUser(s): AuthUser) -> ApiResult<Response> {
    let user_id = s.user_id;
    let n = state
        .db
        .call(move |c| session::delete_all_for_user(c, user_id))
        .await?;
    audit::record(
        &state.db,
        "owner",
        "auth.logout_all",
        &s.username,
        "ok",
        &format!("{n} sessions ended"),
    )
    .await;
    Ok(with_cookie(
        &session::clear_cookie(state.cookie_secure),
        StatusCode::NO_CONTENT,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_rules() {
        assert_eq!(validate_username("  owner ").unwrap(), "owner");
        assert!(validate_username("").is_err());
        assert!(validate_username("   ").is_err());
        assert!(validate_username(&"x".repeat(65)).is_err());
        assert!(validate_username(&"x".repeat(64)).is_ok());
        assert!(validate_username("a\nb").is_err());
    }

    #[test]
    fn password_rules() {
        assert!(validate_password("short").is_err());
        assert!(validate_password(&"x".repeat(MIN_PASSWORD_LEN)).is_ok());
        assert!(validate_password(&"x".repeat(MAX_PASSWORD_LEN + 1)).is_err());
    }
}
