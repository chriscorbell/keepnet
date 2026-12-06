//! The static web UI, its SPA fallback and the security headers.

use crate::error::ApiErr;
use crate::state::Shared;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use keepnet_proto::ErrorCode;
use std::path::{Path, PathBuf};
use tower::{Layer, ServiceExt};
use tower_http::compression::CompressionLayer;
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

/// Serves a file from the UI folder, gzip-compressed when the browser accepts
/// it: a `<file>.gz` next to the file (the web build writes them) is sent as
/// is, anything else is compressed on the fly. Without this the 420 KB entry
/// script would go over the wire at its full size.
async fn serve(dir: &Path, req: Request, is_asset: bool) -> Response {
    let files = ServeDir::new(dir).precompressed_gzip();
    let result = if is_asset {
        // A missing hashed asset is a real 404, not the app shell.
        CompressionLayer::new()
            .layer(files)
            .oneshot(req)
            .await
            .map(|r| r.map(Body::new))
    } else {
        let shell = ServeFile::new(dir.join("index.html")).precompressed_gzip();
        CompressionLayer::new()
            .layer(files.fallback(shell))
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

    fn get(path: &str, gzip: bool) -> Request {
        let mut b = Request::builder().uri(path);
        if gzip {
            b = b.header(header::ACCEPT_ENCODING, "gzip");
        }
        b.body(Body::empty()).unwrap()
    }

    async fn body(r: Response) -> Vec<u8> {
        axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    #[tokio::test]
    async fn the_ui_is_gzipped_for_browsers_that_accept_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("assets")).unwrap();
        let script = "console.log('keepnet');\n".repeat(400);
        std::fs::write(dir.path().join("assets/app-abc123.js"), &script).unwrap();
        std::fs::write(dir.path().join("index.html"), script.replace("log", "info")).unwrap();

        // Compressed on the fly.
        let r = serve(dir.path(), get("/assets/app-abc123.js", true), true).await;
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");
        let packed = body(r).await;
        assert_eq!(&packed[..2], &[0x1f, 0x8b]);
        assert!(packed.len() < script.len() / 5);
        // The app shell too.
        let r = serve(dir.path(), get("/n/node-a/x", true), false).await;
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");

        // Not asked for: the file as it is.
        let r = serve(dir.path(), get("/assets/app-abc123.js", false), true).await;
        assert!(r.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(body(r).await, script.as_bytes());

        // A precompressed sibling is sent untouched.
        std::fs::write(
            dir.path().join("assets/app-abc123.js.gz"),
            b"\x1f\x8bprepacked",
        )
        .unwrap();
        let r = serve(dir.path(), get("/assets/app-abc123.js", true), true).await;
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(body(r).await, b"\x1f\x8bprepacked");

        // A missing asset stays a 404.
        let r = serve(dir.path(), get("/assets/nope.js", true), true).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }
}
