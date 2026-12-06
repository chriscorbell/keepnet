//! The guard in front of every `/api/v1/*` route: CSRF header on mutations,
//! session resolution (with sliding renewal) and default-deny authentication.

use super::session::{self, Session};
use crate::error::ApiErr;
use crate::state::Shared;
use crate::util::now_ms;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use keepnet_proto::ErrorCode;
use keepnet_proto::routes::{
    CSRF_HEADER, CSRF_HEADER_VALUE, LOGIN, SESSION, SESSION_COOKIE, SETUP,
};
use std::net::SocketAddr;

fn session_cookie_prefix() -> String {
    format!("{SESSION_COOKIE}=")
}

/// Routes reachable without a session.
fn is_public(path: &str) -> bool {
    path == SESSION || path == SETUP || path == LOGIN
}

fn is_mutation(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// The session (if any) the guard resolved for this request.
#[derive(Debug, Clone)]
pub struct MaybeSession(pub Option<Session>);

/// Extractor for handlers that need the signed-in user. The guard already
/// rejected anonymous requests to non-public routes, so this only fails if a
/// public route asks for it.
pub struct AuthUser(pub Session);

impl<S: Send + Sync> FromRequestParts<S> for AuthUser {
    type Rejection = ApiErr;
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiErr> {
        parts
            .extensions
            .get::<MaybeSession>()
            .and_then(|m| m.0.clone())
            .map(AuthUser)
            .ok_or_else(ApiErr::unauthorized)
    }
}

/// The optional session, for public routes that adapt to it.
pub struct OptionalUser(pub Option<Session>);

impl<S: Send + Sync> FromRequestParts<S> for OptionalUser {
    type Rejection = ApiErr;
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiErr> {
        Ok(OptionalUser(
            parts
                .extensions
                .get::<MaybeSession>()
                .and_then(|m| m.0.clone()),
        ))
    }
}

/// Client address and user agent, for sessions and the audit log.
#[derive(Debug, Clone)]
pub struct ClientInfo {
    pub ip: String,
    pub user_agent: String,
}

/// The client IP: the socket peer, or (when the hub is configured to trust
/// its proxy) the last `X-Forwarded-For` entry, which is the one the proxy
/// itself appended.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, trust_forwarded: bool) -> String {
    if trust_forwarded
        && let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(last) = v.rsplit(',').map(str::trim).find(|s| !s.is_empty())
    {
        return last.to_string();
    }
    peer.map(|p| p.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

impl FromRequestParts<Shared> for ClientInfo {
    type Rejection = ApiErr;
    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, ApiErr> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        let ip = client_ip(&parts.headers, peer, state.config.trust_forwarded_for);
        let user_agent = parts
            .headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        Ok(ClientInfo { ip, user_agent })
    }
}

/// Middleware for the browser API.
pub async fn api_guard(State(state): State<Shared>, mut req: Request, next: Next) -> Response {
    // 1. CSRF: every mutation needs the custom header, signed in or not.
    if is_mutation(req.method()) {
        let ok = req
            .headers()
            .get(CSRF_HEADER)
            .is_some_and(|v| v.as_bytes() == CSRF_HEADER_VALUE.as_bytes());
        if !ok {
            return ApiErr::new(
                ErrorCode::CsrfRequired,
                format!("missing {CSRF_HEADER} header"),
            )
            .into_response();
        }
    }

    // 2. Resolve the session cookie, if any.
    let token = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(session::token_from_cookie_header)
        .map(str::to_string);
    let session = match token {
        Some(token) => {
            let now = now_ms();
            match state
                .db
                .call(move |c| session::lookup(c, &token, now))
                .await
            {
                Ok(s) => s,
                Err(e) => return ApiErr::from(e).into_response(),
            }
        }
        None => None,
    };

    // 3. Default deny: only session/setup/login work without a session.
    if session.is_none() && !is_public(req.uri().path()) {
        return match state.setup_done().await {
            Ok(true) => ApiErr::unauthorized().into_response(),
            Ok(false) => ApiErr::new(ErrorCode::SetupRequired, "create the owner account first")
                .into_response(),
            Err(e) => ApiErr::from(e).into_response(),
        };
    }

    let renewed_token = session
        .as_ref()
        .filter(|s| s.renewed)
        .map(|s| s.token.clone());
    req.extensions_mut().insert(MaybeSession(session));
    let mut resp = next.run(req).await;
    // A handler that already set the session cookie (logout clears it) wins:
    // never follow a clearing cookie with a renewed live one.
    let sets_session_cookie = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .any(|v| v.as_bytes().starts_with(session_cookie_prefix().as_bytes()));
    if let Some(token) = renewed_token
        && !sets_session_cookie
        && let Ok(v) = HeaderValue::from_str(&session::set_cookie(&token, state.cookie_secure))
    {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_for_is_opt_in_and_uses_the_proxy_appended_entry() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "6.6.6.6, 10.1.1.1".parse().unwrap());
        let peer: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        assert_eq!(client_ip(&h, Some(peer), false), "127.0.0.1");
        assert_eq!(client_ip(&h, Some(peer), true), "10.1.1.1");
        assert_eq!(client_ip(&HeaderMap::new(), Some(peer), true), "127.0.0.1");
        assert_eq!(client_ip(&HeaderMap::new(), None, false), "unknown");
    }

    #[test]
    fn public_routes() {
        assert!(is_public(SESSION) && is_public(SETUP) && is_public(LOGIN));
        assert!(!is_public("/api/v1/nodes"));
        assert!(!is_public("/api/v1/logout"));
    }
}
