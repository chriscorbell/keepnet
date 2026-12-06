//! The static web UI, its SPA fallback and the security headers.

use crate::error::ApiErr;
use crate::state::Shared;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use keepnet_proto::ErrorCode;
use std::path::{Path, PathBuf};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

const UI_CSP: &str = "default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// Picks the directory to serve: `ui_dir`, else `./web/dist` if it has an
/// `index.html`.
pub fn resolve_ui_dir(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = configured {
        return Some(dir.to_path_buf());
    }
    let dev = PathBuf::from("web/dist");
    dev.join("index.html").is_file().then_some(dev)
}

const NOT_BUILT: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Keepnet</title>\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<style>body{background:#0f1115;color:#d7dae0;font:16px system-ui,sans-serif;display:grid;place-items:center;height:100vh;margin:0}\
main{max-width:34rem;padding:1.5rem}code{background:#1b1e25;padding:.1rem .35rem;border-radius:4px}</style></head>\
<body><main><h1>Keepnet hub is running</h1><p>The web UI isn't built yet. Build it with \
<code>pnpm --dir web build</code> and set <code>ui_dir</code> (or <code>KEEPNET_UI_DIR</code>) to the \
<code>dist</code> folder. The API is available under <code>/api/v1</code>.</p></main></body></html>";

fn add_security_headers(resp: &mut Response, is_asset: bool) {
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(UI_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    let cache =
        if is_asset && (resp.status().is_success() || resp.status() == StatusCode::NOT_MODIFIED) {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
}

/// Router fallback: unknown `/api/*` is a JSON 404; everything else is the
/// UI (files, then `index.html` for client-side routes).
pub async fn fallback(State(state): State<Shared>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path == "/api" || path.starts_with("/api/") {
        return ApiErr::new(ErrorCode::NotFound, "no such endpoint").into_response();
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let is_asset = path.starts_with("/assets/");
    let mut resp = match &state.ui_dir {
        Some(dir) => serve(dir, req, is_asset).await,
        None => (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            Body::from(NOT_BUILT),
        )
            .into_response(),
    };
    add_security_headers(&mut resp, is_asset);
    resp
}

async fn serve(dir: &Path, req: Request, is_asset: bool) -> Response {
    let result = if is_asset {
        // A missing hashed asset is a real 404, not the app shell.
        ServeDir::new(dir)
            .oneshot(req)
            .await
            .map(|r| r.map(Body::new))
    } else {
        ServeDir::new(dir)
            .fallback(ServeFile::new(dir.join("index.html")))
            .oneshot(req)
            .await
            .map(|r| r.map(Body::new))
    };
    match result {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_dir_wins() {
        assert_eq!(
            resolve_ui_dir(Some(Path::new("/srv/ui"))),
            Some(PathBuf::from("/srv/ui"))
        );
    }

    #[test]
    fn asset_headers() {
        let mut r = Response::new(Body::empty());
        add_security_headers(&mut r, true);
        assert_eq!(
            r.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(
            r.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        add_security_headers(&mut r, true);
        assert_eq!(
            r.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable",
            "a 304 keeps the asset's cache headers"
        );
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_FOUND;
        add_security_headers(&mut r, true);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
        let mut r = Response::new(Body::empty());
        add_security_headers(&mut r, false);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(r.headers()[header::REFERRER_POLICY], "same-origin");
    }
}
