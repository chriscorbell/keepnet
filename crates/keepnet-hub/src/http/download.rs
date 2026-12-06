//! `GET /api/v1/nodes/{node}/raw/{*path}`: file bytes with Range support,
//! relayed from the agent without buffering the file.

use super::extract::ApiQuery;
use super::nodes::resolve_node;
use crate::agents::read::open_read;
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use keepnet_proto::{EntryKind, ErrorCode, FileEntry, path};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Deserialize;
use std::time::{Duration, UNIX_EPOCH};

pub fn routes() -> Router<Shared> {
    Router::new().route(keepnet_proto::routes::NODE_RAW, get(raw))
}

#[derive(Deserialize)]
struct RawQuery {
    download: Option<String>,
}

/// What a `Range` header asks for, resolved against the file size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    /// Send the whole file (no header, or one we ignore).
    Full,
    /// Send bytes `start..=end`.
    Partial { start: u64, end: u64 },
    /// 416.
    Unsatisfiable,
}

/// Parses a `Range` header value against a file of `size` bytes. Anything
/// that isn't a single, well-formed `bytes` range is ignored (full body), as
/// RFC 9110 allows.
pub fn parse_range(header: Option<&str>, size: u64) -> RangeSpec {
    let Some(h) = header else {
        return RangeSpec::Full;
    };
    let h = h.trim();
    let Some((unit, spec)) = h.split_once('=') else {
        return RangeSpec::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return RangeSpec::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return RangeSpec::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        // Suffix: the last n bytes.
        let Ok(n) = b.parse::<u64>() else {
            return RangeSpec::Full;
        };
        if n == 0 || size == 0 {
            return RangeSpec::Unsatisfiable;
        }
        return RangeSpec::Partial {
            start: size.saturating_sub(n),
            end: size - 1,
        };
    }
    let Ok(start) = a.parse::<u64>() else {
        return RangeSpec::Full;
    };
    let end = if b.is_empty() {
        u64::MAX
    } else {
        match b.parse::<u64>() {
            Ok(e) if e >= start => e,
            _ => return RangeSpec::Full,
        }
    };
    if start >= size {
        return RangeSpec::Unsatisfiable;
    }
    RangeSpec::Partial {
        start,
        end: end.min(size - 1),
    }
}

/// Weak validator from size and mtime.
pub fn etag(entry: &FileEntry) -> String {
    format!("W/\"{:x}-{:x}\"", entry.size, entry.mtime_ms.unwrap_or(0))
}

fn http_date(mtime_ms: i64) -> Option<String> {
    let ms = u64::try_from(mtime_ms).ok()?;
    let t = UNIX_EPOCH + Duration::from_millis(ms);
    // HTTP dates have second resolution.
    let t = UNIX_EPOCH + Duration::from_secs(t.duration_since(UNIX_EPOCH).ok()?.as_secs());
    Some(httpdate::fmt_http_date(t))
}

fn weak_strip(tag: &str) -> &str {
    tag.trim().trim_start_matches("W/")
}

/// Does `If-None-Match` match `etag` (weak comparison; `*` matches)?
pub fn if_none_match_hits(header: &str, etag: &str) -> bool {
    let ours = weak_strip(etag);
    header
        .split(',')
        .map(str::trim)
        .any(|t| t == "*" || weak_strip(t) == ours)
}

/// MIME types a browser may run script from when it renders them.
pub fn is_script_capable(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    // Any `+xml` type (xhtml, svg, xslt, ...) can carry script when rendered.
    mime.ends_with("+xml")
        || matches!(
            mime.as_str(),
            "text/html"
                | "text/xml"
                | "text/xsl"
                | "application/xml"
                | "application/javascript"
                | "text/javascript"
        )
}

const ATTR_CHAR_ESCAPES: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'{')
    .add(b'}');

/// `Content-Disposition` with an ASCII `filename` fallback and an RFC 6266
/// `filename*` for the real name.
pub fn content_disposition(attachment: bool, name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' && c != '%' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ascii = if ascii.trim_matches('_').is_empty() {
        "download".to_string()
    } else {
        ascii
    };
    format!(
        "{}; filename=\"{}\"; filename*=UTF-8''{}",
        if attachment { "attachment" } else { "inline" },
        ascii,
        utf8_percent_encode(name, ATTR_CHAR_ESCAPES)
    )
}

fn set(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(name, v);
    }
}

const RAW_CSP: &str = "sandbox; default-src 'none'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'unsafe-inline'";

/// 416 with `Content-Range: bytes */size`.
fn range_not_satisfiable(size: u64) -> Response {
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
    set(resp.headers_mut(), header::ACCEPT_RANGES, "bytes");
    resp
}

async fn raw(
    State(state): State<Shared>,
    Path((node, tail)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<RawQuery>,
    method: Method,
    req_headers: HeaderMap,
) -> ApiResult<Response> {
    let row = resolve_node(&state, &node).await?;
    let wire = path::normalize(&format!("/{tail}")).map_err(|e| ApiErr::invalid(e.to_string()))?;
    let entry = state.agents.stat(&row.id, &wire).await?;
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder; use the zip endpoint",
        ));
    }

    let name = path::file_name(&entry.path).to_string();
    let mime = mime_guess::from_path(&name)
        .first_raw()
        .unwrap_or("application/octet-stream");
    let force_attachment = is_script_capable(mime);
    let attachment = force_attachment || matches!(q.download.as_deref(), Some("1" | "true"));
    let etag = etag(&entry);
    let last_modified = entry.mtime_ms.and_then(http_date);

    let mut headers = HeaderMap::new();
    set(&mut headers, header::ACCEPT_RANGES, "bytes");
    set(&mut headers, header::ETAG, &etag);
    if let Some(lm) = &last_modified {
        set(&mut headers, header::LAST_MODIFIED, lm);
    }
    set(&mut headers, header::CONTENT_TYPE, mime);
    set(&mut headers, header::CACHE_CONTROL, "private, no-cache");
    set(
        &mut headers,
        header::CONTENT_DISPOSITION,
        &content_disposition(attachment, &name),
    );
    set(&mut headers, header::CONTENT_SECURITY_POLICY, RAW_CSP);
    set(&mut headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");

    let header_str = |n: HeaderName| req_headers.get(n).and_then(|v| v.to_str().ok());

    // Conditional requests: 304.
    let not_modified = match header_str(header::IF_NONE_MATCH) {
        Some(inm) => if_none_match_hits(inm, &etag),
        None => match (header_str(header::IF_MODIFIED_SINCE), entry.mtime_ms) {
            (Some(since), Some(ms)) => httpdate::parse_http_date(since)
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .is_some_and(|t| ms >= 0 && (ms as u64) / 1000 <= t.as_secs()),
            _ => false,
        },
    };
    if not_modified {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        for n in [
            header::ETAG,
            header::LAST_MODIFIED,
            header::CACHE_CONTROL,
            header::CONTENT_SECURITY_POLICY,
            header::X_CONTENT_TYPE_OPTIONS,
        ] {
            if let Some(v) = headers.get(&n) {
                resp.headers_mut().insert(n, v.clone());
            }
        }
        return Ok(resp);
    }

    // Range, honoring If-Range (against the Last-Modified date only).
    let mut range_header = header_str(header::RANGE);
    if let (Some(_), Some(if_range)) = (range_header, header_str(header::IF_RANGE)) {
        // Our ETags are weak, which If-Range may not match against (RFC 9110
        // section 13.1.5), so only the Last-Modified date can validate it.
        let if_range = if_range.trim();
        if last_modified.as_deref() != Some(if_range) {
            range_header = None;
        }
    }
    let size = entry.size;
    let (status, start, length) = match parse_range(range_header, size) {
        RangeSpec::Full => (StatusCode::OK, 0, size),
        RangeSpec::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeSpec::Unsatisfiable => return Ok(range_not_satisfiable(size)),
    };

    if method == Method::HEAD || length == 0 {
        set(&mut headers, header::CONTENT_LENGTH, &length.to_string());
        if status == StatusCode::PARTIAL_CONTENT {
            set(
                &mut headers,
                header::CONTENT_RANGE,
                &format!("bytes {start}-{}/{size}", start + length - 1),
            );
        }
        return Ok((status, headers, Body::empty()).into_response());
    }

    let open = open_read(&state, &row.id, &entry.path, start, Some(length)).await?;
    // The agent's answer is the truth if the file changed since the stat.
    let actual = open.length;
    if actual == 0 && status == StatusCode::PARTIAL_CONTENT {
        // The file shrank after the stat: the range now lies past its end.
        return Ok(range_not_satisfiable(open.size));
    }
    set(&mut headers, header::CONTENT_LENGTH, &actual.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        let end = (start + actual).saturating_sub(1);
        set(
            &mut headers,
            header::CONTENT_RANGE,
            &format!("bytes {start}-{end}/{}", open.size),
        );
    }
    Ok((status, headers, Body::from_stream(open.body)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing() {
        use RangeSpec::*;
        let p = |s, e| Partial { start: s, end: e };
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(parse_range(Some("bytes=0-"), 100), p(0, 99));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), p(10, 19));
        assert_eq!(
            parse_range(Some("bytes=90-999"), 100),
            p(90, 99),
            "end is clamped"
        );
        assert_eq!(
            parse_range(Some("bytes=99-99"), 100),
            p(99, 99),
            "last byte"
        );
        assert_eq!(parse_range(Some("bytes=-10"), 100), p(90, 99), "suffix");
        assert_eq!(
            parse_range(Some("bytes=-500"), 100),
            p(0, 99),
            "suffix longer than file"
        );
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=500-600"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 100), Unsatisfiable);
        assert_eq!(
            parse_range(Some("bytes=0-"), 0),
            Unsatisfiable,
            "empty file"
        );
        assert_eq!(
            parse_range(Some("bytes=0-5, 10-15"), 100),
            Full,
            "multiple ranges"
        );
        assert_eq!(parse_range(Some("bytes=abc"), 100), Full);
        assert_eq!(
            parse_range(Some("bytes=9-3"), 100),
            Full,
            "inverted is invalid"
        );
        assert_eq!(parse_range(Some("items=0-5"), 100), Full, "unknown unit");
        assert_eq!(parse_range(Some("BYTES=0-0"), 100), p(0, 0));
    }

    #[test]
    fn validators() {
        let mut e = FileEntry::new("a.txt", "/a.txt", EntryKind::File, 255);
        e.mtime_ms = Some(4096);
        let tag = etag(&e);
        assert_eq!(tag, "W/\"ff-1000\"");
        assert!(if_none_match_hits(&tag, &tag));
        assert!(if_none_match_hits("\"ff-1000\"", &tag), "weak comparison");
        assert!(if_none_match_hits("\"x\", W/\"ff-1000\"", &tag));
        assert!(if_none_match_hits("*", &tag));
        assert!(!if_none_match_hits("\"other\"", &tag));
        assert_eq!(
            http_date(1_700_000_000_123).unwrap(),
            "Tue, 14 Nov 2023 22:13:20 GMT"
        );
    }

    #[test]
    fn disposition_has_ascii_fallback_and_utf8_name() {
        let d = content_disposition(true, "résumé \"v2\".pdf");
        assert!(
            d.starts_with("attachment; filename=\"r_sum_ _v2_.pdf\""),
            "{d}"
        );
        assert!(
            d.contains("filename*=UTF-8''r%C3%A9sum%C3%A9%20%22v2%22.pdf"),
            "{d}"
        );
        assert!(content_disposition(false, "a.txt").starts_with("inline; "));
        assert!(content_disposition(true, "日本").contains("filename=\"download\""));
    }

    #[test]
    fn script_capable_types() {
        for m in [
            "text/html",
            "image/svg+xml",
            "application/xml",
            "text/javascript",
            "text/xsl",
            "application/xslt+xml",
            "application/rss+xml",
            "application/vnd.example+xml",
            "IMAGE/SVG+XML",
        ] {
            assert!(is_script_capable(m), "{m}");
        }
        for m in ["text/plain", "image/png", "video/mp4", "application/pdf"] {
            assert!(!is_script_capable(m), "{m}");
        }
    }
}
