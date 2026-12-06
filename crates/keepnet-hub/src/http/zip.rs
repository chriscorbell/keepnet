//! `GET /api/v1/nodes/{node}/zip?path=..&path=..&name=..`: files and folders
//! streamed as one zip, built on the fly with no temporary file.

use super::download::content_disposition;
use super::extract::ApiQuery;
use super::nodes::resolve_node;
use crate::agents::read::open_read;
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use crate::zipstream::{ZipWriter, needs_zip64};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use futures_util::StreamExt;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileEntry, path};
use serde::Deserialize;
use std::collections::HashSet;
use tokio::sync::mpsc;

/// Most selections one request may name.
const MAX_SELECTION: usize = 10_000;
/// Name of the entry that lists files that could not be added.
pub const ERRORS_ENTRY: &str = "KEEPNET-ERRORS.txt";

/// The name for the errors entry: [`ERRORS_ENTRY`] unless a selected
/// top-level item already uses it (then `KEEPNET-ERRORS (2).txt`, ...).
pub fn errors_entry_name(top_names: &HashSet<String>) -> String {
    let taken = |n: &str| top_names.contains(n) || top_names.contains(&format!("{n}/"));
    if !taken(ERRORS_ENTRY) {
        return ERRORS_ENTRY.to_string();
    }
    let stem = ERRORS_ENTRY.trim_end_matches(".txt");
    (2..)
        .map(|n| format!("{stem} ({n}).txt"))
        .find(|n| !taken(n))
        .expect("an unused name exists")
}

pub fn routes() -> Router<Shared> {
    Router::new().route(keepnet_proto::routes::NODE_ZIP, get(zip))
}

#[derive(Deserialize)]
struct ZipQuery {
    #[serde(default)]
    path: Vec<String>,
    name: Option<String>,
}

/// One top-level selection, stat'ed and named.
struct Work {
    wire: String,
    zip_name: String,
    entry: FileEntry,
    top: bool,
}

/// Work for the zip walk: visit an item, or finish a folder once everything
/// inside it has been handled.
enum Task {
    Visit(Work),
    Close {
        zip_name: String,
        mtime_ms: Option<i64>,
        /// Entries in the archive when the folder was expanded.
        mark: usize,
    },
}

type Chunk = Result<Bytes, std::io::Error>;

/// Makes top-level names unique: `a.txt`, `a (2).txt`, `a (3).txt`; folders
/// get the suffix at the end.
pub fn unique_names(names: &[String], dirs: &[bool]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(names.len());
    for (name, is_dir) in names.iter().zip(dirs) {
        let mut candidate = name.clone();
        let mut n = 2;
        while !seen.insert(candidate.clone()) {
            candidate = match (is_dir, name.rsplit_once('.')) {
                (false, Some((stem, ext))) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
                _ => format!("{name} ({n})"),
            };
            n += 1;
        }
        out.push(candidate);
    }
    out
}

fn clean_zip_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '"') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        return "download.zip".to_string();
    }
    if cleaned.to_ascii_lowercase().ends_with(".zip") {
        cleaned
    } else {
        format!("{cleaned}.zip")
    }
}

async fn zip(
    State(state): State<Shared>,
    Path(node): Path<String>,
    method: Method,
    ApiQuery(q): ApiQuery<ZipQuery>,
) -> ApiResult<Response> {
    if q.path.is_empty() {
        return Err(ApiErr::invalid("at least one path is required"));
    }
    if q.path.len() > MAX_SELECTION {
        return Err(ApiErr::invalid("too many paths selected"));
    }
    let row = resolve_node(&state, &node).await?;
    if !state.agents.is_online(&row.id) {
        return Err(ApiErr::new(
            ErrorCode::NodeOffline,
            "the node's agent is not connected",
        ));
    }

    // Stat everything first so a bad selection fails with a real status.
    let mut entries = Vec::with_capacity(q.path.len());
    for p in &q.path {
        let wire = path::normalize(p).map_err(|e| ApiErr::invalid(format!("{p}: {e}")))?;
        let entry = state.agents.stat(&row.id, &wire).await?;
        entries.push((wire, entry));
    }
    let raw_names: Vec<String> = entries
        .iter()
        .map(|(wire, _)| {
            let n = path::file_name(wire).trim_end_matches(':');
            if n.is_empty() {
                row.name.clone()
            } else {
                n.to_string()
            }
        })
        .collect();
    let dirs: Vec<bool> = entries
        .iter()
        .map(|(_, e)| e.kind == EntryKind::Dir)
        .collect();
    let names = unique_names(&raw_names, &dirs);
    let archive_name = match q.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => clean_zip_name(n),
        None if entries.len() == 1 => clean_zip_name(&raw_names[0]),
        None => format!("{}-files.zip", row.name),
    };
    let top_names: HashSet<String> = names.iter().cloned().collect();
    let work: Vec<Work> = entries
        .into_iter()
        .zip(names)
        .map(|((wire, entry), zip_name)| Work {
            wire,
            zip_name,
            entry,
            top: true,
        })
        .collect();

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let (tx, rx) = mpsc::channel::<Chunk>(4);
        tokio::spawn(produce(state.clone(), row.id.clone(), work, top_names, tx));
        Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        }))
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&content_disposition(true, &archive_name)) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok((StatusCode::OK, headers, body).into_response())
}

/// Why the producer stopped early.
enum Stop {
    /// The browser went away.
    Closed,
    /// The archive can no longer be completed; fail the download.
    Fatal(String),
}

fn fatal_code(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::NodeOffline | ErrorCode::Timeout | ErrorCode::Cancelled | ErrorCode::Internal
    )
}

async fn send(tx: &mpsc::Sender<Chunk>, bytes: impl Into<Bytes>) -> Result<(), Stop> {
    tx.send(Ok(bytes.into())).await.map_err(|_| Stop::Closed)
}

async fn produce(
    state: Shared,
    node_id: String,
    items: Vec<Work>,
    top_names: HashSet<String>,
    tx: mpsc::Sender<Chunk>,
) {
    let mut zip = ZipWriter::new();
    let mut errors: Vec<String> = Vec::new();
    let result = walk(&state, &node_id, items, &tx, &mut zip, &mut errors).await;
    match result {
        Ok(()) => {
            let tail = async {
                if !errors.is_empty() {
                    let mut text =
                        String::from("These items could not be added to the archive:\r\n\r\n");
                    for e in &errors {
                        text.push_str(e);
                        text.push_str("\r\n");
                    }
                    let h = zip
                        .start_file(&errors_entry_name(&top_names), None, false)
                        .map_err(|e| Stop::Fatal(e.to_string()))?;
                    send(&tx, h).await?;
                    zip.data_written(text.len() as u64);
                    let crc = crc32fast::hash(text.as_bytes());
                    let len = text.len() as u64;
                    send(&tx, text.into_bytes()).await?;
                    let d = zip
                        .finish_file(crc, len)
                        .map_err(|e| Stop::Fatal(e.to_string()))?;
                    send(&tx, d).await?;
                }
                send(&tx, zip.finish()).await
            };
            if let Err(Stop::Fatal(msg)) = tail.await {
                let _ = tx.send(Err(std::io::Error::other(msg))).await;
            }
        }
        Err(Stop::Closed) => {}
        Err(Stop::Fatal(msg)) => {
            tracing::warn!("zip download aborted: {msg}");
            let _ = tx.send(Err(std::io::Error::other(msg))).await;
        }
    }
}

async fn walk(
    state: &Shared,
    node_id: &str,
    items: Vec<Work>,
    tx: &mpsc::Sender<Chunk>,
    zip: &mut ZipWriter,
    errors: &mut Vec<String>,
) -> Result<(), Stop> {
    let mut stack: Vec<Task> = items.into_iter().rev().map(Task::Visit).collect();
    while let Some(task) = stack.pop() {
        if tx.is_closed() {
            return Err(Stop::Closed);
        }
        let w = match task {
            Task::Visit(w) => w,
            Task::Close {
                zip_name,
                mtime_ms,
                mark,
            } => {
                // Every child was skipped or failed: keep the folder itself.
                if zip.entry_count() == mark {
                    let h = zip
                        .add_dir(&zip_name, mtime_ms)
                        .map_err(|e| Stop::Fatal(e.to_string()))?;
                    send(tx, h).await?;
                }
                continue;
            }
        };
        match w.entry.kind {
            EntryKind::Dir => {
                if w.entry.is_symlink && !w.top {
                    continue; // never descend into symlinked folders
                }
                match state.agents.list_dir(node_id, &w.wire).await {
                    Ok(children) if children.is_empty() => {
                        let h = zip
                            .add_dir(&w.zip_name, w.entry.mtime_ms)
                            .map_err(|e| Stop::Fatal(e.to_string()))?;
                        send(tx, h).await?;
                    }
                    Ok(mut children) => {
                        stack.push(Task::Close {
                            zip_name: w.zip_name.clone(),
                            mtime_ms: w.entry.mtime_ms,
                            mark: zip.entry_count(),
                        });
                        children.sort_by(|a, b| a.name.cmp(&b.name));
                        for c in children.into_iter().rev() {
                            if !path::is_valid_name(&c.name) {
                                errors.push(format!(
                                    "{}: skipped, invalid name {:?}",
                                    w.wire, c.name
                                ));
                                continue;
                            }
                            stack.push(Task::Visit(Work {
                                wire: path::join(&w.wire, &c.name),
                                zip_name: format!("{}/{}", w.zip_name, c.name),
                                entry: c,
                                top: false,
                            }));
                        }
                    }
                    Err(e) if fatal_code(e.code) => return Err(Stop::Fatal(e.message)),
                    Err(e) => errors.push(format!("{}: {}", w.wire, e.message)),
                }
            }
            EntryKind::File => {
                add_file(state, node_id, &w, tx, zip, errors).await?;
            }
            _ => errors.push(format!("{}: skipped, not a regular file or folder", w.wire)),
        }
    }
    Ok(())
}

async fn add_file(
    state: &Shared,
    node_id: &str,
    w: &Work,
    tx: &mpsc::Sender<Chunk>,
    zip: &mut ZipWriter,
    errors: &mut Vec<String>,
) -> Result<(), Stop> {
    let fatal = |e: &dyn std::fmt::Display| Stop::Fatal(e.to_string());
    if w.entry.size == 0 {
        let h = zip
            .start_file(&w.zip_name, w.entry.mtime_ms, false)
            .map_err(|e| fatal(&e))?;
        send(tx, h).await?;
        let d = zip.finish_file(0, 0).map_err(|e| fatal(&e))?;
        return send(tx, d).await;
    }
    let open = match open_read(state, node_id, &w.wire, 0, Some(w.entry.size)).await {
        Ok(o) => o,
        Err(e) if fatal_code(e.code) => return Err(Stop::Fatal(e.message)),
        Err(ErrorBody { message, .. }) => {
            errors.push(format!("{}: {message}", w.wire));
            return Ok(());
        }
    };
    let header = zip
        .start_file(&w.zip_name, w.entry.mtime_ms, needs_zip64(open.length))
        .map_err(|e| fatal(&e))?;
    send(tx, header).await?;
    let mut crc = crc32fast::Hasher::new();
    let mut total = 0u64;
    let mut body = open.body;
    loop {
        let next = tokio::select! {
            n = body.next() => n,
            _ = tx.closed() => return Err(Stop::Closed),
        };
        match next {
            None => break,
            Some(Ok(chunk)) => {
                crc.update(&chunk);
                total += chunk.len() as u64;
                zip.data_written(chunk.len() as u64);
                send(tx, chunk).await?;
            }
            Some(Err(e)) => {
                return Err(Stop::Fatal(format!("{}: transfer failed: {e}", w.wire)));
            }
        }
    }
    let desc = zip
        .finish_file(crc.finalize(), total)
        .map_err(|e| fatal(&e))?;
    send(tx, desc).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn duplicate_names_get_suffixes() {
        let out = unique_names(
            &v(&["a.txt", "a.txt", "a.txt", "dir", "dir", "noext", "noext"]),
            &[false, false, false, true, true, false, false],
        );
        assert_eq!(
            out,
            v(&[
                "a.txt",
                "a (2).txt",
                "a (3).txt",
                "dir",
                "dir (2)",
                "noext",
                "noext (2)"
            ])
        );
    }

    #[test]
    fn errors_entry_avoids_selected_names() {
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        assert_eq!(errors_entry_name(&set(&["a.txt"])), "KEEPNET-ERRORS.txt");
        assert_eq!(
            errors_entry_name(&set(&["KEEPNET-ERRORS.txt"])),
            "KEEPNET-ERRORS (2).txt"
        );
        assert_eq!(
            errors_entry_name(&set(&["KEEPNET-ERRORS.txt", "KEEPNET-ERRORS (2).txt"])),
            "KEEPNET-ERRORS (3).txt"
        );
    }

    #[test]
    fn archive_names() {
        assert_eq!(clean_zip_name("photos"), "photos.zip");
        assert_eq!(clean_zip_name("photos.ZIP"), "photos.ZIP");
        assert_eq!(clean_zip_name("../../etc"), "_.._etc.zip");
        assert_eq!(clean_zip_name("  "), "download.zip");
    }
}
