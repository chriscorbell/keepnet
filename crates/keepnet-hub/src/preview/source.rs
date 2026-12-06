//! Getting a file's bytes to a preview tool.
//!
//! - [`fetch_to_temp`] downloads a file from its agent into a temporary file
//!   (for tools that need a seekable local file: vips, ImageMagick, pdfium,
//!   LibreOffice), refusing files over a size limit.
//! - [`SourceServer`] serves files to ffmpeg over loopback HTTP with Range
//!   support, so ffmpeg can seek in a video (`-ss`, MP4 indexes at the end)
//!   without the hub downloading the whole file first. Each URL carries an
//!   unguessable token that lives only as long as its [`SourceLease`].
//!
//! Both reuse the relay in [`crate::agents::read`]; agents need no new
//! operations.

use crate::agents::read::open_read;
use crate::error::{ApiErr, ApiResult};
use crate::http::download::{RangeSpec, parse_range};
use crate::state::{AppState, Shared};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::StreamExt;
use keepnet_proto::{EntryKind, ErrorCode, FileEntry};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use tokio::io::AsyncWriteExt;
use tokio::sync::OnceCell;

/// A downloaded copy of a file. The temporary file is deleted on drop.
pub struct TempSource {
    pub path: tempfile::TempPath,
    /// Size and mtime as the agent reported them when the read started.
    pub size: u64,
    pub mtime_ms: Option<i64>,
}

/// Start of the message of [`too_large`].
const TOO_LARGE: &str = "this file is too large to preview";

/// The error for a file over a preview size limit.
pub fn too_large(limit: u64) -> ApiErr {
    ApiErr::new(
        ErrorCode::Unsupported,
        format!("{TOO_LARGE} (the limit is {} MB)", limit / (1024 * 1024)),
    )
}

/// Whether `e` is a [`too_large`] error.
pub fn is_too_large(e: &ApiErr) -> bool {
    e.code() == ErrorCode::Unsupported && e.0.message.starts_with(TOO_LARGE)
}

/// Downloads `path` on `node_id` into a new temporary file in `dir`, with
/// `suffix` (e.g. `.heic`; some tools pick a decoder by extension).
/// Refuses files larger than `max_bytes`, before and during the download.
pub async fn fetch_to_temp(
    state: &AppState,
    dir: &Path,
    node_id: &str,
    path: &str,
    suffix: &str,
    max_bytes: u64,
) -> ApiResult<TempSource> {
    let entry = state.agents.stat(node_id, path).await?;
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder",
        ));
    }
    if entry.size > max_bytes {
        return Err(too_large(max_bytes));
    }
    let tmp = tempfile::Builder::new()
        .prefix("src-")
        .suffix(suffix)
        .tempfile_in(dir)
        .map_err(ApiErr::internal)?;
    let (std_file, tmp_path) = tmp.into_parts();
    let mut file = tokio::fs::File::from_std(std_file);
    let open = open_read(
        state,
        node_id,
        &entry.path,
        0,
        Some(max_bytes.saturating_add(1)),
    )
    .await?;
    if open.size > max_bytes {
        return Err(too_large(max_bytes));
    }
    let mut body = open.body;
    let mut written: u64 = 0;
    while let Some(chunk) = body.next().await {
        let chunk =
            chunk.map_err(|e| ApiErr::new(ErrorCode::Io, format!("reading the file: {e}")))?;
        written += chunk.len() as u64;
        if written > max_bytes {
            return Err(too_large(max_bytes));
        }
        file.write_all(&chunk).await.map_err(ApiErr::internal)?;
    }
    file.flush().await.map_err(ApiErr::internal)?;
    drop(file);
    Ok(TempSource {
        path: tmp_path,
        size: open.size,
        mtime_ms: open.mtime_ms,
    })
}

#[derive(Clone)]
struct Lease {
    node_id: String,
    path: String,
    size: u64,
}

/// Loopback HTTP server for tools that read by URL (ffmpeg).
pub struct SourceServer {
    addr: OnceCell<SocketAddr>,
    leases: Mutex<HashMap<String, Lease>>,
}

/// A loopback URL for one file, valid until dropped.
pub struct SourceLease {
    pub url: String,
    token: String,
    server: Arc<SourceServer>,
}

impl Drop for SourceLease {
    fn drop(&mut self) {
        self.server
            .leases
            .lock()
            .expect("source leases poisoned")
            .remove(&self.token);
    }
}

#[derive(Clone)]
struct SourceState {
    server: Arc<SourceServer>,
    app: Weak<AppState>,
}

impl SourceServer {
    pub fn new() -> Arc<SourceServer> {
        Arc::new(SourceServer {
            addr: OnceCell::new(),
            leases: Mutex::new(HashMap::new()),
        })
    }

    /// Number of live leases (tests check that streams clean up).
    pub fn lease_count(&self) -> usize {
        self.leases.lock().expect("source leases poisoned").len()
    }

    /// A URL ffmpeg can read `entry` from, with Range support. Starts the
    /// loopback listener on first use.
    pub async fn lease(
        self: &Arc<Self>,
        app: &Shared,
        node_id: &str,
        entry: &FileEntry,
    ) -> ApiResult<SourceLease> {
        let addr = self
            .addr
            .get_or_try_init(|| self.clone().bind(app))
            .await
            .map_err(ApiErr::internal)?;
        let token = crate::util::random_token(32);
        self.leases.lock().expect("source leases poisoned").insert(
            token.clone(),
            Lease {
                node_id: node_id.to_string(),
                path: entry.path.clone(),
                size: entry.size,
            },
        );
        Ok(SourceLease {
            url: format!("http://{addr}/src/{token}"),
            token,
            server: self.clone(),
        })
    }

    async fn bind(self: Arc<Self>, app: &Shared) -> std::io::Result<SocketAddr> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let router = Router::new()
            .route("/src/{token}", get(serve))
            .with_state(SourceState {
                server: self,
                app: Arc::downgrade(app),
            });
        let shutdown = app.shutdown.clone();
        tokio::spawn(async move {
            let serve = axum::serve(listener, router)
                .with_graceful_shutdown(async move { shutdown.cancelled().await });
            if let Err(e) = serve.await {
                tracing::error!("preview source server: {e}");
            }
        });
        Ok(addr)
    }
}

fn set(h: &mut HeaderMap, name: header::HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        h.insert(name, v);
    }
}

async fn serve(
    State(st): State<SourceState>,
    AxPath(token): AxPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let lease = st
        .server
        .leases
        .lock()
        .expect("source leases poisoned")
        .get(&token)
        .cloned();
    let (Some(lease), Some(app)) = (lease, st.app.upgrade()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, length) = match parse_range(range, lease.size) {
        RangeSpec::Full => (StatusCode::OK, 0, lease.size),
        RangeSpec::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeSpec::Unsatisfiable => {
            let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            set(
                r.headers_mut(),
                header::CONTENT_RANGE,
                &format!("bytes */{}", lease.size),
            );
            return r;
        }
    };
    let mut out = HeaderMap::new();
    set(&mut out, header::ACCEPT_RANGES, "bytes");
    set(&mut out, header::CONTENT_TYPE, "application/octet-stream");
    if method == Method::HEAD || length == 0 {
        set(&mut out, header::CONTENT_LENGTH, &length.to_string());
        if status == StatusCode::PARTIAL_CONTENT {
            set(
                &mut out,
                header::CONTENT_RANGE,
                &format!("bytes {start}-{}/{}", start + length - 1, lease.size),
            );
        }
        return (status, out, Body::empty()).into_response();
    }
    let open = match open_read(&app, &lease.node_id, &lease.path, start, Some(length)).await {
        Ok(o) => o,
        Err(e) => return ApiErr::from(e).into_response(),
    };
    set(&mut out, header::CONTENT_LENGTH, &open.length.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        let end = (start + open.length).saturating_sub(1);
        set(
            &mut out,
            header::CONTENT_RANGE,
            &format!("bytes {start}-{end}/{}", open.size),
        );
    }
    (status, out, Body::from_stream(open.body)).into_response()
}
