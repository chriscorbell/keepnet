//! Preview byte endpoints for video/audio transcodes and Office PDFs:
//!
//! - `GET /api/v1/nodes/{node}/preview/stream/{*path}?start=<seconds>`
//! - `GET /api/v1/nodes/{node}/preview/pdf/{*path}?v=<size>-<mtime_ms>`

use super::download::{RangeSpec, content_disposition, parse_range};
use super::extract::ApiQuery;
use super::nodes::resolve_node;
use crate::error::{ApiErr, ApiResult};
use crate::preview::cache::{CacheKey, CachedFile, Lookup, Variant};
use crate::preview::{kind, office, video};
use crate::state::Shared;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use keepnet_proto::api::PreviewKind;
use keepnet_proto::{EntryKind, ErrorCode, routes};
use serde::Deserialize;
use std::io::SeekFrom;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

const CSP: &str = "sandbox; default-src 'none'";
/// Largest `start` (seconds) the stream endpoint accepts: about 115 days, far
/// beyond any media file, and keeps the number sane.
const MAX_START_SECS: f64 = 1e7;
const IMMUTABLE: &str = "private, max-age=31536000, immutable";

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::NODE_PREVIEW_PDF, get(office_pdf))
        .route(routes::NODE_PREVIEW_STREAM, get(stream))
}

fn set(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(name, v);
    }
}

fn wire_path(tail: &str) -> ApiResult<String> {
    keepnet_proto::path::normalize(&format!("/{tail}")).map_err(|e| ApiErr::invalid(e.to_string()))
}

// --- transcoded streams -----------------------------------------------------

#[derive(Deserialize)]
struct StreamQuery {
    /// Seconds into the file to start at.
    start: Option<f64>,
}

/// Transcodes to fragmented MP4. `start` (seconds, `0..=1e7`, default 0) is
/// an input seek; a `start` outside that range or not a number is
/// `invalid_request` (400), and one at or past the end of a file whose
/// duration is known is `range_not_satisfiable` (416). Only files that
/// classify as video or audio are served (`invalid_request` otherwise).
async fn stream(
    State(state): State<Shared>,
    Path((node, tail)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<StreamQuery>,
) -> ApiResult<Response> {
    let start = q.start.unwrap_or(0.0);
    if !start.is_finite() || !(0.0..=MAX_START_SECS).contains(&start) {
        return Err(ApiErr::invalid(
            "start must be a number of seconds, 0 or more",
        ));
    }
    let row = resolve_node(&state, &node).await?;
    let wire = wire_path(&tail)?;
    let entry = state.agents.stat(&row.id, &wire).await?;
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder",
        ));
    }
    // Only files that look like video or audio by name: ffmpeg can read many
    // other things, and none of them should be reachable from here.
    if !matches!(
        kind::classify(&entry.name),
        PreviewKind::Video | PreviewKind::Audio
    ) {
        return Err(ApiErr::invalid("this file isn't a video or audio file"));
    }
    let tools = state.previews.tools().await;
    if tools.video.ffmpeg.is_none() {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "Playing this format needs ffmpeg, which this hub doesn't have",
        ));
    }
    let body = video::transcode(&state, &tools, &row.id, &entry, start).await?;
    let mut headers = HeaderMap::new();
    set(&mut headers, header::CONTENT_TYPE, body.mime());
    set(&mut headers, header::CACHE_CONTROL, "no-store");
    set(&mut headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(&mut headers, header::CONTENT_SECURITY_POLICY, CSP);
    // The body owns ffmpeg, the slot and the source lease: when the client
    // goes away, hyper drops it and all three are released.
    Ok((StatusCode::OK, headers, Body::from_stream(body)).into_response())
}

// --- Office documents as PDF ----------------------------------------------

#[derive(Deserialize)]
struct PdfQuery {
    /// `<size>-<mtime_ms>` from the listing.
    v: Option<String>,
}

/// `(size, mtime_ms)` from `v=<size>-<mtime_ms>`.
fn parse_version(v: &str) -> Option<(u64, i64)> {
    let (size, mtime) = v.split_once('-')?;
    Some((size.parse().ok()?, mtime.parse().ok()?))
}

async fn office_pdf(
    State(state): State<Shared>,
    Path((node, tail)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<PdfQuery>,
    req_headers: HeaderMap,
) -> ApiResult<Response> {
    let row = resolve_node(&state, &node).await?;
    let wire = wire_path(&tail)?;
    let name = keepnet_proto::path::file_name(&wire).to_string();
    let version = q.v.as_deref().and_then(parse_version);

    // A converted file for this exact version needs no agent (so it keeps
    // working while the node is offline).
    if let Some((size, mtime)) = version {
        let key = CacheKey::new(&row.id, &wire, size, Some(mtime), Variant::OfficePdf);
        if let Lookup::Hit(file) = state.previews.cache.get(&key).await {
            return serve_pdf(&file, &name, true, &req_headers).await;
        }
    }

    if kind::classify(&name) != PreviewKind::Office {
        return Err(ApiErr::invalid("this file isn't an Office document"));
    }
    let entry = state.agents.stat(&row.id, &wire).await?;
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder",
        ));
    }
    let matched = version == Some((entry.size, entry.mtime_ms.unwrap_or(-1)));
    let file = office::pdf(&state, &row.id, &entry).await?;
    serve_pdf(&file, &name, matched, &req_headers).await
}

/// The cached PDF with Range support.
async fn serve_pdf(
    file: &CachedFile,
    name: &str,
    immutable: bool,
    req: &HeaderMap,
) -> ApiResult<Response> {
    let mut f = tokio::fs::File::open(&file.path)
        .await
        .map_err(|_| ApiErr::new(ErrorCode::Io, "the converted file is gone; try again"))?;
    let size = f.metadata().await.map_err(ApiErr::internal)?.len();

    let mut headers = HeaderMap::new();
    set(&mut headers, header::ACCEPT_RANGES, "bytes");
    set(&mut headers, header::CONTENT_TYPE, "application/pdf");
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    set(
        &mut headers,
        header::CONTENT_DISPOSITION,
        &content_disposition(false, &format!("{stem}.pdf")),
    );
    set(
        &mut headers,
        header::CACHE_CONTROL,
        if immutable {
            IMMUTABLE
        } else {
            "private, no-cache"
        },
    );
    set(&mut headers, header::CONTENT_SECURITY_POLICY, CSP);
    set(&mut headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");

    let range = req.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, length) = match parse_range(range, size) {
        RangeSpec::Full => (StatusCode::OK, 0, size),
        RangeSpec::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeSpec::Unsatisfiable => {
            let mut resp = ApiErr::new(
                ErrorCode::RangeNotSatisfiable,
                "the requested range is outside the file",
            )
            .into_response();
            set(
                resp.headers_mut(),
                header::CONTENT_RANGE,
                &format!("bytes */{size}"),
            );
            return Ok(resp);
        }
    };
    set(&mut headers, header::CONTENT_LENGTH, &length.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        set(
            &mut headers,
            header::CONTENT_RANGE,
            &format!("bytes {start}-{}/{size}", start + length - 1),
        );
    }
    if start > 0 {
        f.seek(SeekFrom::Start(start))
            .await
            .map_err(ApiErr::internal)?;
    }
    let body = Body::from_stream(ReaderStream::new(f.take(length)));
    Ok((status, headers, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parameter() {
        assert_eq!(
            parse_version("1234-1700000000000"),
            Some((1234, 1_700_000_000_000))
        );
        assert_eq!(parse_version("12--1"), Some((12, -1)));
        assert_eq!(parse_version("12"), None);
        assert_eq!(parse_version("x-1"), None);
    }
}
