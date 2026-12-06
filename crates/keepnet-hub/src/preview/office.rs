//! Word, Excel, PowerPoint and OpenDocument files converted to PDF with
//! LibreOffice (`soffice --headless --convert-to pdf`), one at a time, with
//! a fresh profile per conversion, a timeout, and the result cached.

use super::PreviewConfig;
use super::cache::{CacheKey, CachedFile, Lookup, Variant};
use super::process::{self, Limits, ToolError};
use super::source::{fetch_to_temp, too_large};
use super::tools::{self, Tool};
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use keepnet_proto::api::ToolStatus;
use keepnet_proto::{EntryKind, ErrorCode, FileEntry};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// Characters left as they are in the `file://` URL of the profile directory.
const URL_PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.');

/// The message when LibreOffice is missing.
pub const MISSING_MESSAGE: &str = "Office previews need LibreOffice, which this hub doesn't have";

/// Finds `soffice` and reads its version.
pub async fn detect(cfg: &PreviewConfig) -> (Option<Tool>, ToolStatus) {
    match process::first_line(&cfg.soffice, &["--version"]).await {
        Ok(line) => {
            // "LibreOffice 25.8.3.2 580(Build:2)"
            let version = (!line.is_empty()).then_some(line);
            let tool = Tool {
                program: PathBuf::from(&cfg.soffice),
                version,
            };
            let status = tools::found("libreoffice", &tool);
            (Some(tool), status)
        }
        Err(ToolError::Missing(_)) => (
            None,
            tools::missing("libreoffice", format!("{} not found", cfg.soffice)),
        ),
        Err(e) => (
            None,
            tools::missing("libreoffice", format!("{} doesn't run: {e}", cfg.soffice)),
        ),
    }
}

/// The extension of `name`, lower case, with a dot, if it is plain ASCII
/// letters and digits (it becomes part of a file name).
fn suffix(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext))
            if !ext.is_empty()
                && ext.len() <= 8
                && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            format!(".{}", ext.to_ascii_lowercase())
        }
        _ => String::new(),
    }
}

/// Conversions that may wait behind the running one. More than this and a
/// request is answered 429 at once, so a burst of Office previews can't tie
/// up the browser's connections for minutes.
const MAX_WAITING: usize = 4;
/// What the 429 for a full queue tells the client to wait.
const QUEUE_RETRY_AFTER_MS: u64 = 5000;
/// The error (and the remembered failure) for a file LibreOffice can't open.
const BAD_FILE_MESSAGE: &str = "couldn't convert this document to PDF";

/// Waiting conversions per hub (keyed by the address of its slot semaphore).
static WAITING: LazyLock<Mutex<HashMap<usize, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A place in the queue; released on drop (also when the request goes away).
struct Waiting(usize);

impl Waiting {
    fn enter(key: usize) -> Option<Waiting> {
        let mut map = WAITING.lock().expect("office queue poisoned");
        let n = map.entry(key).or_insert(0);
        if *n >= MAX_WAITING {
            return None;
        }
        *n += 1;
        Some(Waiting(key))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut map = WAITING.lock().expect("office queue poisoned");
        if let Some(n) = map.get_mut(&self.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.0);
            }
        }
    }
}

/// How a conversion failed.
enum Failure {
    /// LibreOffice ran and couldn't make a PDF of this file (a non-zero exit,
    /// no output, or output that isn't a PDF): the same will happen next
    /// time, so it is remembered.
    BadFile,
    /// Anything else (the machine was busy, a timeout, the node went away,
    /// the process was killed, it couldn't start): not the file's fault, so
    /// not remembered.
    Other(ApiErr),
}

impl<E: Into<ApiErr>> From<E> for Failure {
    fn from(e: E) -> Self {
        Failure::Other(e.into())
    }
}

/// The converted PDF of `entry`, from the cache or converted now.
///
/// One conversion runs at a time; up to four more wait their turn and the
/// rest get `rate_limited` (429) with `retry_after_ms`. Only a file that
/// LibreOffice itself failed on is remembered as a failure (see [`Failure`]).
pub async fn pdf(state: &Shared, node_id: &str, entry: &FileEntry) -> ApiResult<CachedFile> {
    if entry.kind == EntryKind::Dir {
        return Err(ApiErr::new(
            ErrorCode::IsADirectory,
            "that path is a folder",
        ));
    }
    let previews = &state.previews;
    let cfg = &previews.config;
    let key = CacheKey::new(
        node_id,
        &entry.path,
        entry.size,
        entry.mtime_ms,
        Variant::OfficePdf,
    );
    if let Some(done) = cached(state, &key).await? {
        return Ok(done);
    }
    let tools = previews.tools().await;
    let Some(soffice) = tools.soffice.clone() else {
        return Err(ApiErr::new(ErrorCode::Unsupported, MISSING_MESSAGE));
    };
    let limit = cfg.office_max_input_bytes();
    if entry.size > limit {
        return Err(too_large(limit));
    }

    // One conversion at a time. Whoever waited behind another request for
    // the same file finds the result in the cache.
    let slot = {
        let Some(place) = Waiting::enter(Arc::as_ptr(&previews.office_slots) as usize) else {
            let mut e = ApiErr::new(
                ErrorCode::RateLimited,
                "other documents are being converted; try again in a moment",
            );
            e.0.retry_after_ms = Some(QUEUE_RETRY_AFTER_MS);
            return Err(e);
        };
        let slot = previews
            .office_slots
            .acquire()
            .await
            .map_err(ApiErr::internal);
        drop(place);
        slot?
    };
    let _slot = slot;
    if let Some(done) = cached(state, &key).await? {
        return Ok(done);
    }

    match convert(state, &soffice, node_id, entry).await {
        // The PDF is a guard on a scratch file: if this request is dropped
        // before `put` moves the file (or `put` fails), it is deleted.
        Ok(pdf) => previews
            .cache
            .put(&key, &pdf, "application/pdf")
            .await
            .map_err(ApiErr::internal),
        Err(Failure::BadFile) => {
            previews.cache.put_failure(&key, BAD_FILE_MESSAGE).await;
            Err(ApiErr::new(ErrorCode::Io, BAD_FILE_MESSAGE))
        }
        Err(Failure::Other(e)) => Err(e),
    }
}

async fn cached(state: &Shared, key: &CacheKey) -> ApiResult<Option<CachedFile>> {
    match state.previews.cache.get(key).await {
        Lookup::Hit(f) => Ok(Some(f)),
        Lookup::Failed(reason) => Err(ApiErr::new(ErrorCode::Io, reason)),
        Lookup::Miss => Ok(None),
    }
}

/// What a throwaway profile is told:
///
/// - No macros.
/// - Never update links to other files and sheets while loading.
/// - Every HTTP, HTTPS and FTP request goes to a proxy that isn't there
///   (127.0.0.1 port 1, nothing exempt). LibreOffice has no setting that
///   stops a document's linked images or remote content from being fetched
///   (its link-update options don't cover them), but it honors its proxy
///   settings, so a document that links to a web address (the hub's
///   network is not the document's to explore) gets a refused connection and
///   converts without that content.
const PROFILE_SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop></item>
<item oor:path="/org.openoffice.Office.Writer/Content/Update"><prop oor:name="Link" oor:op="fuse"><value>2</value></prop></item>
<item oor:path="/org.openoffice.Office.Calc/Content/Update"><prop oor:name="Link" oor:op="fuse"><value>2</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetProxyType" oor:op="fuse"><value>2</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetHTTPProxyName" oor:op="fuse"><value>127.0.0.1</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetHTTPProxyPort" oor:op="fuse"><value>1</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetHTTPSProxyName" oor:op="fuse"><value>127.0.0.1</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetHTTPSProxyPort" oor:op="fuse"><value>1</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetFTPProxyName" oor:op="fuse"><value>127.0.0.1</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetFTPProxyPort" oor:op="fuse"><value>1</value></prop></item>
<item oor:path="/org.openoffice.Inet/Settings"><prop oor:name="ooInetNoProxy" oor:op="fuse"><value></value></prop></item>
</oor:items>
"#;

/// Converts the file and returns the PDF as a guard on a file in the cache's
/// scratch directory.
async fn convert(
    state: &Shared,
    soffice: &Tool,
    node_id: &str,
    entry: &FileEntry,
) -> Result<tempfile::TempPath, Failure> {
    let previews = &state.previews;
    let cfg = &previews.config;
    let scratch = previews.cache.scratch_dir();

    // Everything one conversion touches lives in one directory that goes
    // away afterwards: the downloaded file, the profile, the output.
    let work = tempfile::Builder::new()
        .prefix("office-")
        .tempdir_in(scratch)
        .map_err(ApiErr::internal)?;
    let input = fetch_to_temp(
        state,
        work.path(),
        node_id,
        &entry.path,
        &suffix(&entry.name),
        cfg.office_max_input_bytes(),
    )
    .await?;
    let out_dir = work.path().join("out");
    let profile = work.path().join("profile");
    let home = work.path().join("home");
    for d in [&out_dir, &home, &profile.join("user")] {
        std::fs::create_dir_all(d).map_err(ApiErr::internal)?;
    }
    std::fs::write(
        profile.join("user").join("registrymodifications.xcu"),
        PROFILE_SETTINGS,
    )
    .map_err(ApiErr::internal)?;

    let mut cmd = process::command(&soffice.program);
    cmd.arg("--headless")
        .arg("--norestore")
        .arg("--nolockcheck")
        .arg(format!(
            "-env:UserInstallation=file://{}",
            utf8_percent_encode(&profile.to_string_lossy(), URL_PATH)
        ))
        .arg("--convert-to")
        .arg("pdf")
        .arg("--outdir")
        .arg(&out_dir)
        .arg(&*input.path)
        .env("HOME", &home);
    // LibreOffice maps lots of address space, so no RLIMIT_AS; the process
    // group (soffice forks soffice.bin) dies with the timeout.
    let limits = Limits {
        timeout: Some(Duration::from_secs(cfg.office_timeout_secs.max(1))),
        memory_bytes: None,
        // Heap only (file mappings don't count), and a cap on the PDF it
        // writes, so a decompression bomb can't take the machine's memory or
        // fill the disk.
        data_bytes: Some(cfg.memory_limit_mb.saturating_mul(2 * 1024 * 1024)),
        file_bytes: Some(1024 * 1024 * 1024),
        cpu_secs: None,
        low_priority: true,
    };
    match process::run(cmd, &limits).await {
        Ok(_) => {}
        // soffice ran and gave up on this file.
        Err(ToolError::Failed { tool, stderr, .. }) => {
            tracing::info!("{tool} couldn't convert {}: {stderr}", entry.path);
            return Err(Failure::BadFile);
        }
        // Timeout, killed by a signal, couldn't start: say so, remember
        // nothing.
        Err(e) => return Err(Failure::Other(e.into())),
    }

    let produced = first_pdf(&out_dir).ok_or(Failure::BadFile)?;
    let bytes = std::fs::metadata(&produced)
        .map_err(ApiErr::internal)?
        .len();
    if bytes == 0 || !starts_with_pdf_magic(&produced) {
        return Err(Failure::BadFile);
    }
    // Out of the work directory (which is removed on drop), still on the
    // cache's filesystem, under a guard that deletes it unless the cache
    // takes it.
    let kept = tempfile::Builder::new()
        .prefix("office-")
        .suffix(".pdf")
        .tempfile_in(scratch)
        .map_err(ApiErr::internal)?
        .into_temp_path();
    std::fs::rename(&produced, &kept).map_err(ApiErr::internal)?;
    Ok(kept)
}

fn first_pdf(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
}

fn starts_with_pdf_magic(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 5];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && &head == b"%PDF-"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffixes() {
        assert_eq!(suffix("Report.DOCX"), ".docx");
        assert_eq!(suffix("a.b.xlsx"), ".xlsx");
        assert_eq!(suffix("noext"), "");
        assert_eq!(suffix("odd.ex t"), "");
        assert_eq!(suffix("trailing."), "");
    }
}
