//! Preview endpoints: capabilities, per-file info, thumbnails and converted
//! images.
//!
//! Thumbnails and converted images are cached on the hub, keyed by node,
//! path, size and mtime. The client passes `?v=<size>-<mtime_ms>` from the
//! listing, so a cached file is served without contacting the agent (a node
//! that is offline keeps its thumbnails) and the browser may keep it for a
//! year: a changed file has a new `v`, hence a new URL. A response is only
//! marked immutable when the content really was made from the version `v`
//! names (the file may change between the listing, the stat and the download).
//! A cached file is read from the handle taken when it was looked up, so an
//! eviction that lands a moment later can't fail the request.

use super::download::if_none_match_hits;
use super::extract::ApiQuery;
use super::nodes::{normalize_query_path, resolve_node};
use crate::agents::read::open_read;
use crate::error::{ApiErr, ApiResult};
use crate::preview::cache::{CacheKey, CachedFile, Lookup, Variant};
use crate::preview::kind::{self, ThumbSource};
use crate::preview::thumbs::{self, check_supported, failure_err};
use crate::preview::tools::{Tools, source_feature};
use crate::preview::{source, video};
use crate::state::Shared;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::StreamExt;
use keepnet_proto::api::{
    MediaInfo, PreviewCapabilities, PreviewFeature, PreviewInfo, PreviewKind,
};
use keepnet_proto::{EntryKind, ErrorCode, FileEntry, path, routes};
use serde::Deserialize;

/// How many bytes of an unknown file are read to see if it's text.
const SNIFF_BYTES: u64 = 8192;
const IMMUTABLE: &str = "private, max-age=31536000, immutable";
const REVALIDATE: &str = "private, no-cache";
const DERIVED_CSP: &str = "sandbox; default-src 'none'";

/// JSON endpoints (gzip-compressed): capabilities and info.
pub fn json_routes() -> Router<Shared> {
    Router::new()
        .route(routes::PREVIEW_CAPABILITIES, get(capabilities))
        .route(routes::NODE_PREVIEW_INFO, get(info))
}

/// Byte endpoints (never compressed): thumbnails and converted images.
pub fn stream_routes() -> Router<Shared> {
    Router::new()
        .route(routes::NODE_THUMB, get(thumb))
        .route(routes::NODE_PREVIEW_IMAGE, get(preview_image))
}

async fn capabilities(State(state): State<Shared>) -> Json<PreviewCapabilities> {
    Json(state.previews.tools().await.capabilities.clone())
}

// --- info ------------------------------------------------------------------

#[derive(Deserialize)]
struct InfoQuery {
    path: Option<String>,
}

async fn info(
    State(state): State<Shared>,
    Path(node): Path<String>,
    ApiQuery(q): ApiQuery<InfoQuery>,
) -> ApiResult<Json<PreviewInfo>> {
    let row = resolve_node(&state, &node).await?;
    if q.path.is_none() {
        return Err(ApiErr::invalid("the path query parameter is required"));
    }
    let wire = normalize_query_path(q.path.as_deref())?;
    let entry = state.agents.stat(&row.id, &wire).await?;
    let tools = state.previews.tools().await;
    let mut out = PreviewInfo {
        node: row.name,
        kind: PreviewKind::None,
        unavailable: None,
        thumbnail: false,
        media: None,
        entry,
    };
    if out.entry.kind == EntryKind::Dir {
        return Ok(Json(out));
    }
    if out.entry.unreadable {
        out.unavailable = Some("Keepnet can't read this file (permission denied)".into());
        return Ok(Json(out));
    }
    let name = out.entry.name.clone();
    out.kind = kind::classify(&name);
    if out.kind == PreviewKind::None
        && out.entry.size > 0
        && !kind::is_known_binary(&name)
        && sniff_text(&state, &row.id, &out.entry).await
    {
        out.kind = PreviewKind::Text;
    }
    describe(&state, &tools, &row.id, &mut out).await;
    Ok(Json(out))
}

/// Fills in `unavailable`, `thumbnail` and `media` for the kind.
async fn describe(state: &Shared, tools: &Tools, node_id: &str, out: &mut PreviewInfo) {
    let cfg = &state.previews.config;
    let size = out.entry.size;
    let src = kind::thumb_source(&out.entry.name);
    // Whether a thumbnail can be made with these tools, for this size.
    let can_thumb = |src: Option<ThumbSource>| {
        src.is_some_and(|s| {
            tools.enabled(source_feature(s))
                && (matches!(s, ThumbSource::Video | ThumbSource::Audio)
                    || size <= cfg.max_input_bytes())
        })
    };
    match out.kind {
        PreviewKind::Image | PreviewKind::Pdf => out.thumbnail = can_thumb(src),
        PreviewKind::ConvertedImage => {
            if let Some(s) = src {
                if let Some(reason) = tools.disabled_reason(source_feature(s)) {
                    out.unavailable = Some(reason.to_string());
                } else if size > cfg.max_input_bytes() {
                    out.unavailable = Some(source::too_large(cfg.max_input_bytes()).0.message);
                }
            }
            out.thumbnail = out.unavailable.is_none() && can_thumb(src);
        }
        PreviewKind::Video | PreviewKind::Audio => {
            out.thumbnail = can_thumb(src);
            out.media = Some(media_info(state, tools, node_id, &out.entry).await);
        }
        PreviewKind::Office => {
            if let Some(reason) = tools.disabled_reason(PreviewFeature::Office) {
                out.unavailable = Some(reason.to_string());
            } else if size > cfg.office_max_input_bytes() {
                out.unavailable = Some(source::too_large(cfg.office_max_input_bytes()).0.message);
            }
        }
        _ => {}
    }
}

/// ffprobe's findings, or a guess from the extension when ffprobe is
/// missing or can't read the file.
async fn media_info(state: &Shared, tools: &Tools, node_id: &str, entry: &FileEntry) -> MediaInfo {
    if tools.video.ffprobe.is_some() {
        match video::probe(state, tools, node_id, entry).await {
            Ok(m) => return m,
            Err(e) => tracing::debug!("couldn't probe {}: {e}", entry.path),
        }
    }
    MediaInfo {
        direct_play: guess_direct_play(&entry.name),
        transcode: false,
        ..MediaInfo::default()
    }
}

/// Whether browsers very likely play files with this extension as they are.
fn guess_direct_play(name: &str) -> bool {
    kind::extension(name).is_some_and(|e| {
        matches!(
            e.as_str(),
            "mp4"
                | "m4v"
                | "mov"
                | "webm"
                | "ogv"
                | "mp3"
                | "m4a"
                | "wav"
                | "flac"
                | "aac"
                | "ogg"
                | "oga"
                | "opus"
        )
    })
}

/// Reads the start of a file and says whether it looks like text.
async fn sniff_text(state: &Shared, node_id: &str, entry: &FileEntry) -> bool {
    let Ok(open) = open_read(state, node_id, &entry.path, 0, Some(SNIFF_BYTES)).await else {
        return false;
    };
    let mut head = Vec::new();
    let mut body = open.body;
    while let Some(chunk) = body.next().await {
        let Ok(chunk) = chunk else {
            return false;
        };
        head.extend_from_slice(&chunk);
        if head.len() as u64 >= SNIFF_BYTES {
            break;
        }
    }
    head.truncate(SNIFF_BYTES as usize);
    !head.is_empty() && kind::looks_like_text(&head)
}

// --- thumbnails and converted images ----------------------------------------

#[derive(Deserialize)]
struct VersionQuery {
    v: Option<String>,
}

async fn thumb(
    State(state): State<Shared>,
    Path((node, tail)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<VersionQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    derived(
        &state,
        &node,
        &tail,
        q.v.as_deref(),
        &headers,
        Variant::Thumb,
    )
    .await
}

async fn preview_image(
    State(state): State<Shared>,
    Path((node, tail)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<VersionQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    derived(
        &state,
        &node,
        &tail,
        q.v.as_deref(),
        &headers,
        Variant::Image,
    )
    .await
}

/// `v=<size>-<mtime_ms>` as `(size, mtime_ms)`, with -1 for "no mtime".
fn parse_version(v: Option<&str>) -> Option<(u64, i64)> {
    let (size, mtime) = v?.split_once('-')?;
    let size = size.parse().ok()?;
    let mtime = if mtime.is_empty() {
        -1
    } else {
        mtime.parse().ok()?
    };
    Some((size, mtime))
}

async fn derived(
    state: &Shared,
    node: &str,
    tail: &str,
    v: Option<&str>,
    req_headers: &HeaderMap,
    variant: Variant,
) -> ApiResult<Response> {
    let row = resolve_node(state, node).await?;
    let wire = keepnet_proto::path::normalize(&format!("/{tail}"))
        .map_err(|e| ApiErr::invalid(e.to_string()))?;
    let name = path::file_name(&wire);
    let src = kind::thumb_source(name);
    if variant == Variant::Image {
        if kind::classify(name) != PreviewKind::ConvertedImage {
            return Err(ApiErr::invalid(
                "only HEIC, camera RAW, TIFF and PSD files are converted for display",
            ));
        }
    } else if src.is_none() {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "there is no thumbnail for this kind of file",
        ));
    }
    let src = src.ok_or_else(|| ApiErr::internal("a convertible image has no source"))?;

    // A cached file for the version the client names needs no agent.
    let wanted = parse_version(v);
    if let Some((size, mtime)) = wanted {
        let key = CacheKey::new(&row.id, &wire, size, Some(mtime), variant);
        match state.previews.cache.get(&key).await {
            Lookup::Hit(f) => return serve_cached(&f, true, req_headers).await,
            Lookup::Failed(reason) => return Err(failure_err(&reason)),
            Lookup::Miss => {}
        }
    }

    let tools = state.previews.tools().await;
    check_supported(&tools, src)?;
    let entry = state.agents.stat(&row.id, &wire).await?;
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder",
        ));
    }
    let current = (entry.size, entry.mtime_ms.unwrap_or(-1));
    if wanted != Some(current) {
        // The file isn't the version the client had (or it named none).
        let key = CacheKey::new(&row.id, &entry.path, entry.size, entry.mtime_ms, variant);
        match state.previews.cache.get(&key).await {
            Lookup::Hit(f) => return serve_cached(&f, false, req_headers).await,
            Lookup::Failed(reason) => return Err(failure_err(&reason)),
            Lookup::Miss => {}
        }
    }
    let made = thumbs::get_or_create(state, &row.id, &entry, variant).await?;
    // Immutable only if the content is what `v` says: the file may have
    // changed since the stat, and the preview is of the copy that was read.
    serve_cached(&made.file, made.is_version(wanted), req_headers).await
}

fn set(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(name, v);
    }
}

/// Serves a cached file with the preview headers.
async fn serve_cached(file: &CachedFile, immutable: bool, req: &HeaderMap) -> ApiResult<Response> {
    let etag = file
        .path
        .file_stem()
        .map(|s| format!("\"{}\"", s.to_string_lossy()))
        .ok_or_else(|| ApiErr::new(ErrorCode::Io, "couldn't read the preview"))?;
    let mut headers = HeaderMap::new();
    set(&mut headers, header::ETAG, &etag);
    set(
        &mut headers,
        header::CACHE_CONTROL,
        if immutable { IMMUTABLE } else { REVALIDATE },
    );
    set(&mut headers, header::CONTENT_SECURITY_POLICY, DERIVED_CSP);
    set(&mut headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    let not_modified = req
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|inm| if_none_match_hits(inm, &etag));
    if not_modified {
        return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
    }
    let bytes = file
        .read()
        .await
        .map_err(|_| ApiErr::new(ErrorCode::Io, "couldn't read the preview"))?;
    set(&mut headers, header::CONTENT_TYPE, &file.mime);
    set(
        &mut headers,
        header::CONTENT_LENGTH,
        &bytes.len().to_string(),
    );
    Ok((StatusCode::OK, headers, Body::from(bytes)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parameter() {
        assert_eq!(
            parse_version(Some("1234-1700000000000")),
            Some((1234, 1_700_000_000_000))
        );
        assert_eq!(parse_version(Some("0-0")), Some((0, 0)));
        assert_eq!(parse_version(Some("77-")), Some((77, -1)));
        assert_eq!(parse_version(Some("77--1")), Some((77, -1)));
        assert_eq!(parse_version(Some("abc-1")), None);
        assert_eq!(parse_version(Some("12")), None);
        assert_eq!(parse_version(Some("-5-1")), None);
        assert_eq!(parse_version(None), None);
    }

    #[test]
    fn direct_play_guess() {
        for n in [
            "a.mp4", "a.M4V", "a.webm", "a.mp3", "a.flac", "a.opus", "a.mov",
        ] {
            assert!(guess_direct_play(n), "{n}");
        }
        for n in [
            "a.mkv", "a.avi", "a.wmv", "a.mts", "a.wma", "a.ape", "noext",
        ] {
            assert!(!guess_direct_play(n), "{n}");
        }
    }
}
