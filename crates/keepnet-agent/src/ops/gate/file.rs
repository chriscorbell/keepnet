//! An open file whose every read and write goes through the [`Gate`].
//!
//! Opening a file through the gate is not enough: a mount can hang after the
//! open (or answer the open from a cache), and `tokio::fs::File` runs each
//! read and write as an ungated `spawn_blocking`. Every retry would then open
//! again (quick, gated, released at once) and park one more thread in a read
//! or write, until the shared blocking pool is full.
//!
//! So each read and write here is one call in the long class of the mount the
//! file is on. The slot moves into the blocking thread and comes back only
//! when the thread returns, so stuck reads and writes count against the
//! mount's slots, and a mount whose slots are all stuck fails the next read
//! or write at once with `Timeout`.

use super::{Class, Gate, Scope};
use crate::ops::io_error;
use bytes::Bytes;
use futures_util::Stream;
use keepnet_proto::{ErrorBody, ErrorCode};
use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

/// The most one read asks for (the size of the chunks the transfers use).
pub const READ_CHUNK: usize = 256 * 1024;

/// How long a read, write or sync waits for a slot of its mount before it
/// fails with `Timeout`. The file is already open, so the mount answered a
/// moment ago: a full pool most likely means a busy mount (many transfers at
/// once), and queueing briefly is better than cutting a download or upload
/// short. Waiting holds no thread.
pub const SLOT_WAIT: Duration = Duration::from_secs(10);

/// The most one write call writes at once. Longer buffers are split.
const WRITE_CHUNK: usize = 1024 * 1024;

/// A file read and written through the gate. Writes overlap the caller's next
/// step (one is in flight at a time, like `tokio::fs::File`); an error shows
/// up on the next call, and [`Self::sync_all`] waits for the last one.
pub struct GatedFile {
    gate: Arc<Gate>,
    scope: Scope,
    /// Always `Some` until the drop.
    file: Option<Arc<File>>,
    /// Names the file in errors.
    wire: String,
    /// The write in flight.
    pending: Option<JoinHandle<io::Result<()>>>,
}

impl GatedFile {
    /// `file` is on the mount of `wire` (the path it was opened by).
    pub fn new(gate: Arc<Gate>, wire: &str, file: File) -> GatedFile {
        let scope = Scope::paths_on(&gate, Class::Long, &[wire]);
        GatedFile {
            gate,
            scope,
            file: Some(Arc::new(file)),
            wire: wire.to_string(),
            pending: None,
        }
    }

    /// Names the file in errors by `wire` instead of the path it is keyed by
    /// (they differ when a link was followed).
    pub fn named(mut self, wire: &str) -> GatedFile {
        self.wire = wire.to_string();
        self
    }

    /// [`Self::new`] on this machine's gate.
    pub fn on_system(wire: &str, file: File) -> GatedFile {
        GatedFile::new(Gate::system_shared(), wire, file)
    }

    fn file(&self) -> Arc<File> {
        Arc::clone(
            self.file
                .as_ref()
                .expect("the file is there until the drop"),
        )
    }

    /// Waits for the write in flight and returns its error, if any.
    async fn settle(&mut self) -> Result<(), ErrorBody> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        match pending.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(io_error(&e, &self.wire)),
            Err(e) => Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("the write task failed: {e}"),
            )),
        }
    }

    /// Reads up to `max` bytes from the current position, as many as the file
    /// has (a short answer only at its end); empty at the end.
    pub async fn read(&mut self, max: usize) -> Result<Bytes, ErrorBody> {
        self.settle().await?;
        let file = self.file();
        let task = self
            .gate
            .spawn_waiting(&self.scope, self.gate.file_wait(), move || {
                let mut buf = Vec::with_capacity(max);
                let mut reader = (&*file).take(max as u64);
                reader.read_to_end(&mut buf)?;
                Ok::<_, io::Error>(buf)
            })
            .await?;
        match task.await {
            Ok(Ok(buf)) => Ok(Bytes::from(buf)),
            Ok(Err(e)) => Err(io_error(&e, &self.wire)),
            Err(e) => Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("the read task failed: {e}"),
            )),
        }
    }

    /// Writes `bytes` at the current position. It may still be running when
    /// this returns; the next call (or [`Self::sync_all`]) reports how it went.
    pub async fn write(&mut self, bytes: Bytes) -> Result<(), ErrorBody> {
        self.settle().await?;
        if bytes.is_empty() {
            return Ok(());
        }
        let file = self.file();
        let task = self
            .gate
            .spawn_waiting(&self.scope, self.gate.file_wait(), move || {
                for part in bytes.chunks(WRITE_CHUNK) {
                    (&*file).write_all(part)?;
                }
                Ok(())
            })
            .await?;
        self.pending = Some(task);
        Ok(())
    }

    /// Waits for the last write, then asks the OS to put the file on disk.
    pub async fn sync_all(&mut self) -> Result<(), ErrorBody> {
        self.settle().await?;
        let file = self.file();
        let task = self
            .gate
            .spawn_waiting(&self.scope, self.gate.file_wait(), move || file.sync_all())
            .await?;
        match task.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(io_error(&e, &self.wire)),
            Err(e) => Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("the sync task failed: {e}"),
            )),
        }
    }

    /// A stream of the next `length` bytes (fewer if the file ends first), in
    /// chunks of [`READ_CHUNK`], each read gated.
    pub fn into_stream(self, length: u64) -> impl Stream<Item = io::Result<Bytes>> {
        futures_util::stream::unfold((self, length), |(mut file, left)| async move {
            if left == 0 {
                return None;
            }
            let ask = usize::try_from(left).map_or(READ_CHUNK, |n| n.min(READ_CHUNK));
            match file.read(ask).await {
                Ok(bytes) if bytes.is_empty() => None,
                Ok(bytes) => {
                    let left = left - bytes.len() as u64;
                    Some((Ok(bytes), (file, left)))
                }
                Err(e) => Some((Err(io::Error::other(e.message)), (file, 0))),
            }
        })
    }
}

impl std::fmt::Debug for GatedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatedFile")
            .field("wire", &self.wire)
            .finish_non_exhaustive()
    }
}

impl Drop for GatedFile {
    fn drop(&mut self) {
        // Closing a file on a hung network mount can wait too, so the last
        // handle is closed on the blocking pool (through the gate when it has
        // room), never on the async worker that dropped it.
        let Some(file) = self.file.take() else {
            return;
        };
        if Arc::strong_count(&file) > 1 || tokio::runtime::Handle::try_current().is_err() {
            // A write in flight holds the file and closes it when it ends.
            return;
        }
        if let Ok(done) = self.gate.spawn(&self.scope, move || drop(file)) {
            drop(done);
        }
    }
}
