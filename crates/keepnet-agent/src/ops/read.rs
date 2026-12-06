//! `ReadRange`: open a file, answer `ReadStarted`, then upload the bytes to
//! the hub's transfer URL.

use super::gate::{Class, Gate, Scope};
use super::io_error;
use crate::paths::{self, Target};
use keepnet_proto::{ErrorBody, ErrorCode};
use std::io::{Seek, SeekFrom};
use std::path::PathBuf;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

/// Upload chunk size.
pub const CHUNK_BYTES: usize = 256 * 1024;

/// An opened file and the range to send.
#[derive(Debug)]
pub struct OpenRange {
    pub file: tokio::fs::File,
    /// The whole file's size.
    pub size: u64,
    /// How many bytes will be sent.
    pub length: u64,
    pub mtime_ms: Option<i64>,
    pub wire: String,
}

/// Opens `path` for a ranged read. Fails with `IsADirectory`, `NotFound`,
/// `RangeNotSatisfiable` (offset past the end) and friends.
pub async fn open_range(
    wire: &str,
    offset: u64,
    length: Option<u64>,
) -> Result<OpenRange, ErrorBody> {
    open_range_in(Gate::system(), wire, offset, length).await
}

async fn open_range_in(
    gate: &Gate,
    wire: &str,
    offset: u64,
    length: Option<u64>,
) -> Result<OpenRange, ErrorBody> {
    // Everything that touches the disk (the protected-place check, which looks
    // at links, the looks at the file, the open and the seek) can hang on a
    // dead network mount, so it all runs in one call on the blocking pool,
    // on a quick slot of the mount the file is on. The bytes are read later,
    // a chunk at a time, by the upload.
    let requested = wire.to_string();
    let scope = Scope::paths_on(gate, Class::Quick, &[wire]);
    let opened = gate
        .run(&scope, "open", move || {
            open_blocking(&requested, offset, length)
        })
        .await??;
    Ok(OpenRange {
        file: tokio::fs::File::from_std(opened.file),
        size: opened.size,
        length: opened.length,
        mtime_ms: opened.mtime_ms,
        wire: opened.wire,
    })
}

struct Opened {
    file: std::fs::File,
    size: u64,
    length: u64,
    mtime_ms: Option<i64>,
    wire: String,
}

fn open_blocking(requested: &str, offset: u64, length: Option<u64>) -> Result<Opened, ErrorBody> {
    let (wire, native): (String, PathBuf) = match paths::resolve_checked(requested)? {
        Target::VirtualRoot => {
            return Err(ErrorBody::new(ErrorCode::IsADirectory, "is a folder: /"));
        }
        Target::Path { wire, native } => (wire, native),
    };
    // Look before opening: opening a FIFO or device could block forever, and
    // opening a folder fails differently per OS.
    let meta = std::fs::metadata(&native).map_err(|e| io_error(&e, &wire))?;
    if meta.is_dir() {
        return Err(ErrorBody::new(
            ErrorCode::IsADirectory,
            format!("is a folder: {wire}"),
        ));
    }
    if !meta.is_file() {
        return Err(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!("not a regular file: {wire}"),
        ));
    }
    let mut file = std::fs::File::open(&native).map_err(|e| io_error(&e, &wire))?;
    let meta = file.metadata().map_err(|e| io_error(&e, &wire))?;
    // Known limitation: special files that report a size of 0 but produce
    // data when read (procfs, sysfs, some FUSE files) are served as empty,
    // because the range is clamped to this reported size. That is deliberate:
    // the hub needs an exact length up front, and these files have none.
    let size = meta.len();
    if offset > size {
        return Err(ErrorBody::new(
            ErrorCode::RangeNotSatisfiable,
            format!("offset {offset} is past the end of {wire} ({size} bytes)"),
        ));
    }
    let length = length.unwrap_or(u64::MAX).min(size - offset);
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| io_error(&e, &wire))?;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok());
    Ok(Opened {
        file,
        size,
        length,
        mtime_ms,
        wire,
    })
}

/// The request body for the upload: exactly `range.length` bytes (fewer if
/// the file shrank, which the hub detects as a short body).
pub fn body(range: OpenRange) -> reqwest::Body {
    let stream = ReaderStream::with_capacity(range.file.take(range.length), CHUNK_BYTES);
    reqwest::Body::wrap_stream(stream)
}

/// How an upload ended.
#[derive(Debug, PartialEq, Eq)]
pub enum UploadOutcome {
    /// The hub consumed the body (204).
    Done,
    /// The hub no longer wants the bytes (410).
    Abandoned,
}

/// POSTs the range to `url`.
pub async fn upload(
    client: &reqwest::Client,
    url: reqwest::Url,
    credential: &str,
    range: OpenRange,
) -> anyhow::Result<UploadOutcome> {
    let length = range.length;
    let response = client
        .post(url)
        .bearer_auth(credential)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::CONTENT_LENGTH, length)
        .body(body(range))
        .send()
        .await?;
    match response.status().as_u16() {
        200..=299 => Ok(UploadOutcome::Done),
        300..=399 => Err(crate::tls::redirect_error(response.status(), &response)),
        410 => Ok(UploadOutcome::Abandoned),
        other => anyhow::bail!("the hub answered the transfer with HTTP {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &tempfile::TempDir, bytes: &[u8]) -> String {
        let p = dir.path().join("f.bin");
        std::fs::write(&p, bytes).unwrap();
        crate::paths::wire(&p)
    }

    async fn read_all(r: OpenRange) -> Vec<u8> {
        let mut out = Vec::new();
        r.file.take(r.length).read_to_end(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn ranges() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let p = write(&dir, &data);

        let r = open_range(&p, 0, None).await.unwrap();
        assert_eq!((r.size, r.length), (1000, 1000));
        assert_eq!(read_all(r).await, data);

        let r = open_range(&p, 100, Some(50)).await.unwrap();
        assert_eq!((r.size, r.length), (1000, 50));
        assert_eq!(read_all(r).await, &data[100..150]);

        // Longer than what's left: clamped.
        let r = open_range(&p, 990, Some(500)).await.unwrap();
        assert_eq!(r.length, 10);
        assert_eq!(read_all(r).await, &data[990..]);

        // Exactly at EOF: allowed, empty.
        let r = open_range(&p, 1000, None).await.unwrap();
        assert_eq!(r.length, 0);
        assert!(read_all(r).await.is_empty());

        // Past EOF.
        let e = open_range(&p, 1001, None).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeNotSatisfiable);
    }

    #[tokio::test]
    async fn errors() {
        let dir = tempfile::tempdir().unwrap();
        let e = open_range(&crate::paths::wire(dir.path()), 0, None)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::IsADirectory);
        let missing = dir.path().join("nope");
        let e = open_range(&crate::paths::wire(&missing), 0, None)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        let e = open_range("relative", 0, None).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest);
        let e = open_range("/dev/null", 0, None).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn opening_on_a_mount_with_every_slot_stuck_fails_fast_and_other_mounts_open() {
        use super::super::gate::{Limits, Mounts, hang::Hang};
        let dir = tempfile::tempdir().unwrap();
        let mut mounts = Vec::new();
        for name in ["mount-a", "mount-b"] {
            let m = dir.path().join(name);
            std::fs::create_dir(&m).unwrap();
            std::fs::write(m.join("f"), b"hello").unwrap();
            mounts.push(m.to_str().unwrap().to_string());
        }
        let gate = Gate::new(
            Mounts::fixed(crate::paths::Flavor::Unix, &["/", &mounts[0], &mounts[1]]),
            Limits {
                quick: 1,
                long: 1,
                global: 100,
            },
        );
        let hang = Hang::new();
        let scope = Scope::paths_on(&gate, Class::Quick, &[&mounts[0]]);
        let stuck = gate.spawn(&scope, hang.work()).unwrap();
        hang.started(1).await;
        let err = open_range_in(&gate, &format!("{}/f", mounts[0]), 0, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
        let r = open_range_in(&gate, &format!("{}/f", mounts[1]), 1, Some(3))
            .await
            .unwrap();
        assert_eq!((r.size, r.length), (5, 3));
        assert_eq!(read_all(r).await, b"ell");
        hang.release_all().await;
        stuck.await.unwrap();
    }
}
