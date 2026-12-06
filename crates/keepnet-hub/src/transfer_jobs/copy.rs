//! Copying one file: the source's hashed read and the destination's chunk
//! run side by side, with the bytes piped through the hub, and the two
//! BLAKE3 digests are compared at the end.

use super::errors::{
    Class, MAX_FILE_FAILURES, MAX_STALE_RESTARTS, backoff, classify, ends_item, more_specific,
};
use super::model::*;
use super::relay::{self, RelaySource};
use super::runner::{FileOutcome, Flow, Run, Stopped};
use super::store;
use crate::agents::read::RelayBody;
use crate::agents::registry::AgentHandle;
use crate::agents::transfers::{Delivery, TRANSFER_WAIT, TransferWaiter};
use axum::body::Body;
use keepnet_proto::agent::hash::{HashRequest, HashResponse, valid_digest};
use keepnet_proto::agent::write::{FileBaseline, WriteRequest, WriteResponse};
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::api::TransferPhase;
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;

/// How long a destination may take to claim its bytes, however little it
/// has to rehash.
const PULL_TTL_BASE: Duration = Duration::from_secs(10 * 60);
/// The slowest disk the claim deadline allows for: a destination that
/// resumes rehashes what it already holds before it pulls.
const REHASH_FLOOR_BYTES_PER_SEC: u64 = 20 * 1024 * 1024;

/// How long the offer for a pull stays claimable when the destination
/// resumes at `offset`: a fixed allowance plus the time to read `offset`
/// bytes from a slow disk. (The offer is withdrawn the moment the attempt
/// ends, so a long deadline never holds anything back.)
fn pull_ttl(offset: u64) -> Duration {
    PULL_TTL_BASE + Duration::from_secs(offset / REHASH_FLOOR_BYTES_PER_SEC)
}
/// When one side of a copy fails, how long the other gets to report the
/// real cause.
const GRACE: Duration = Duration::from_millis(1500);

/// What one attempt needs to know.
struct Attempt<'a> {
    item: &'a ItemData,
    target: &'a str,
    rel: &'a str,
    src_path: &'a str,
    size: u64,
    mtime_ms: Option<i64>,
    offset: u64,
}

/// A verified file.
struct Verified {
    digest: String,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
}

enum AttemptErr {
    /// The source changed while (or before) it was read.
    Stale,
    /// The two digests differ.
    Mismatch,
    Failed(ErrorBody),
}

enum Side {
    Source,
    Dest,
}

struct SideErr {
    side: Side,
    err: ErrorBody,
}

struct SourceOut {
    digest: String,
    size: u64,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
}

/// Runs both sides of a copy. The first failure ends it, after a short
/// grace period in which the other side may say what really went wrong
/// (when one end breaks, the other usually fails too, with a vaguer error).
async fn join_sides<A, B>(
    a: impl Future<Output = Result<A, ErrorBody>>,
    b: impl Future<Output = Result<B, ErrorBody>>,
) -> Result<(A, B), SideErr> {
    tokio::pin!(a);
    tokio::pin!(b);
    let (mut ra, mut rb) = (None, None);
    while ra.is_none() || rb.is_none() {
        tokio::select! {
            r = &mut a, if ra.is_none() => match r {
                Ok(v) => ra = Some(v),
                Err(e) => {
                    if rb.is_none()
                        && let Ok(Err(e2)) = tokio::time::timeout(GRACE, &mut b).await
                    {
                        return Err(pick(Side::Source, e, Side::Dest, e2));
                    }
                    return Err(SideErr { side: Side::Source, err: e });
                }
            },
            r = &mut b, if rb.is_none() => match r {
                Ok(v) => rb = Some(v),
                Err(e) => {
                    if ra.is_none()
                        && let Ok(Err(e2)) = tokio::time::timeout(GRACE, &mut a).await
                    {
                        return Err(pick(Side::Dest, e, Side::Source, e2));
                    }
                    return Err(SideErr { side: Side::Dest, err: e });
                }
            },
        }
    }
    match (ra, rb) {
        (Some(a), Some(b)) => Ok((a, b)),
        _ => unreachable!("both sides finished"),
    }
}

fn pick(first_side: Side, first: ErrorBody, second_side: Side, second: ErrorBody) -> SideErr {
    let keep_first = more_specific(first.clone(), second.clone()) == first;
    if keep_first {
        SideErr {
            side: first_side,
            err: first,
        }
    } else {
        SideErr {
            side: second_side,
            err: second,
        }
    }
}

fn offline(name: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::NodeOffline, format!("{name} is offline."))
}

impl Run {
    async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        self.state
            .db
            .call(f)
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))
    }

    /// The length the destination holds of a file (0 when it has none).
    async fn receive_status(
        &self,
        item: &ItemData,
        target: &str,
        rel: &str,
    ) -> Result<u64, ErrorBody> {
        let req = WriteRequest::ReceiveStatus {
            receive_id: item.receive_id.clone(),
            path: target.to_string(),
            rel: rel.to_string(),
        };
        match self.write(&self.dst_id, req).await {
            Ok(WriteResponse::ReceiveState { offset }) => Ok(offset),
            Ok(other) => Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("unexpected answer to a status request: {other:?}"),
            )),
            Err(e) if e.code == ErrorCode::NotFound => Ok(0),
            Err(e) => Err(e),
        }
    }

    async fn discard(
        &self,
        item: &ItemData,
        target: &str,
        rel: &str,
    ) -> Flow<Result<(), ErrorBody>> {
        let req = WriteRequest::ReceiveDiscard {
            receive_id: item.receive_id.clone(),
            path: target.to_string(),
            rel: rel.to_string(),
        };
        Ok(self
            .retry(|| self.write(&self.dst_id, req.clone()))
            .await?
            .map(|_| ()))
    }

    /// Removes the item's stage on the destination. The stage only counts as
    /// gone when the destination said so (or never had it): a stage that
    /// couldn't be removed stays marked open, so a cancel still cleans it up.
    async fn drop_stage(
        &self,
        idx: usize,
        item: &ItemData,
        target: &str,
    ) -> Flow<Result<(), ErrorBody>> {
        let req = WriteRequest::ReceiveAbort {
            receive_id: item.receive_id.clone(),
            path: target.to_string(),
        };
        match self.retry(|| self.write(&self.dst_id, req.clone())).await? {
            Ok(_) => {}
            Err(e) if e.code == ErrorCode::NotFound => {}
            Err(e) => return Ok(Err(e)),
        }
        self.rt.edit_item(idx, |i| {
            i.stage_open = false;
            i.dirs_made = false;
        });
        Ok(Ok(()))
    }

    /// Copies one file of an item, however many attempts it takes.
    pub(super) async fn copy_file(
        &self,
        idx: usize,
        item: &ItemData,
        file: FileRow,
    ) -> Flow<FileOutcome> {
        let target = item.target(&self.dest_dir);
        let src_path = self.source_path(item, &file.rel);
        let (mut size, mut mtime, mut mode) = (file.size, file.mtime_ms, file.mode);
        let mut failures = 0usize;
        let mut stale_restarts = 0usize;
        let mut last_offset: Option<u64> = None;
        let name = rel_name(&item.name, &file.rel).to_string();
        loop {
            self.ensure_nodes().await?;
            let found = self
                .retry(|| self.receive_status(item, &target, &file.rel))
                .await?;
            let mut offset = match found {
                Ok(o) => o,
                Err(e) => return self.file_failed(idx, &file, e).await,
            };
            if offset > size {
                // More than the source has now: start over.
                if let Err(e) = self.discard(item, &target, &file.rel).await? {
                    return self.file_failed(idx, &file, e).await;
                }
                offset = 0;
            }
            if last_offset.is_some_and(|prev| offset > prev) {
                // It got further since the last failure: not stuck.
                failures = 0;
            }
            last_offset = Some(offset);
            self.rt.live.store(offset, Ordering::Relaxed);
            {
                let (job, seq) = (self.id.clone(), file.seq);
                let _ = self
                    .db(move |c| store::note_attempt(c, &job, idx, seq, offset))
                    .await;
            }
            let slot = self.acquire_slot().await?;
            let attempt = Attempt {
                item,
                target: &target,
                rel: &file.rel,
                src_path: &src_path,
                size,
                mtime_ms: mtime,
                offset,
            };
            let result = self.attempt(&attempt).await;
            drop(slot);
            match result? {
                Ok(ok) => {
                    mtime = ok.mtime_ms.or(mtime);
                    mode = ok.mode.or(mode);
                    if file.rel.is_empty() {
                        // The item's time and permissions go with
                        // `ReceiveFinish`.
                        self.rt.edit_item(idx, |i| {
                            i.mtime_ms = mtime;
                            i.mode = mode;
                        });
                    } else {
                        let req = WriteRequest::ReceiveMeta {
                            receive_id: item.receive_id.clone(),
                            path: target.clone(),
                            rel: file.rel.clone(),
                            mtime_ms: mtime,
                            mode: if self.keep_modes { mode } else { None },
                        };
                        if let Err(e) = self.retry(|| self.write(&self.dst_id, req.clone())).await?
                        {
                            return self.file_failed(idx, &file, e).await;
                        }
                    }
                    return self.file_done(idx, &file, size, &ok.digest).await;
                }
                Err(AttemptErr::Mismatch) => {
                    // The bad copy goes; the file fails (retry starts it over).
                    // If it can't be removed, that is the problem to report:
                    // the bad bytes are still there and a retry would resume
                    // from them.
                    match self.discard(item, &target, &file.rel).await? {
                        Ok(()) => {}
                        Err(e) if e.code == ErrorCode::NotFound => {}
                        Err(e) => return self.file_failed(idx, &file, e).await,
                    }
                    if file.rel.is_empty() {
                        // Nothing else lives in this stage: remove it, so a
                        // retry starts from a clean one.
                        if let Err(e) = self.drop_stage(idx, item, &target).await? {
                            return self.file_failed(idx, &file, e).await;
                        }
                    }
                    let e = ErrorBody::new(
                        ErrorCode::HashMismatch,
                        format!(
                            "{} received a different copy of {name} than {} sent; the bad copy was discarded.",
                            self.dst_name, self.src_name
                        ),
                    );
                    return self.file_failed(idx, &file, e).await;
                }
                Err(AttemptErr::Stale) => {
                    stale_restarts += 1;
                    if stale_restarts > MAX_STALE_RESTARTS {
                        let e = ErrorBody::new(
                            ErrorCode::Stale,
                            format!("“{name}” kept changing while it was copied."),
                        );
                        return self.file_failed(idx, &file, e).await;
                    }
                    if let Err(e) = self.discard(item, &target, &file.rel).await? {
                        return self.file_failed(idx, &file, e).await;
                    }
                    let entry = match self
                        .retry(|| self.state.agents.stat(&self.src_id, &src_path))
                        .await?
                    {
                        Ok(e) => e,
                        Err(e) => return self.file_failed(idx, &file, e).await,
                    };
                    if entry.kind != EntryKind::File {
                        let e = ErrorBody::new(
                            ErrorCode::InvalidRequest,
                            format!("“{name}” is no longer a file."),
                        );
                        return self.file_failed(idx, &file, e).await;
                    }
                    self.source_changed(idx, &file, size, entry.size, entry.mtime_ms)
                        .await;
                    size = entry.size;
                    mtime = entry.mtime_ms;
                    last_offset = None;
                }
                Err(AttemptErr::Failed(e)) => match classify(&e) {
                    Class::Offline => {
                        self.note_error(&e);
                        self.sleep(Duration::from_millis(500)).await?;
                    }
                    Class::Transient => {
                        failures += 1;
                        if failures >= MAX_FILE_FAILURES {
                            return self.file_failed(idx, &file, e).await;
                        }
                        self.note_error(&e);
                        self.sleep(backoff(failures)).await?;
                    }
                    Class::Permanent => {
                        return if ends_item(&e) {
                            Ok(FileOutcome::ItemFailed(e))
                        } else {
                            self.file_failed(idx, &file, e).await
                        };
                    }
                },
            }
        }
    }

    async fn file_done(
        &self,
        idx: usize,
        file: &FileRow,
        size: u64,
        digest: &str,
    ) -> Flow<FileOutcome> {
        let (job, seq, digest) = (self.id.clone(), file.seq, digest.to_string());
        let saved = self
            .db(move |c| {
                store::set_file_state(
                    c,
                    &job,
                    idx,
                    seq,
                    FileState::Done,
                    Some(&digest),
                    None,
                    size,
                )
            })
            .await;
        if let Err(e) = saved {
            // The copy is fine; the runner will find the file pending after
            // a restart and verify it again.
            tracing::warn!("transfers: could not record a finished file: {e}");
        }
        self.rt.edit_item(idx, |i| {
            i.bytes_done += size;
            i.files_done += 1;
            i.partial = 0;
        });
        self.rt.live.store(0, Ordering::Relaxed);
        self.rt.edit(|d| d.error = None);
        Ok(FileOutcome::Done)
    }

    /// A file that can't be copied: recorded, and the item goes on with the
    /// others.
    async fn file_failed(&self, idx: usize, file: &FileRow, e: ErrorBody) -> Flow<FileOutcome> {
        let (job, seq, err) = (self.id.clone(), file.seq, e.clone());
        let _ = self
            .db(move |c| {
                store::set_file_state(c, &job, idx, seq, FileState::Failed, None, Some(&err), 0)
            })
            .await;
        self.rt.live.store(0, Ordering::Relaxed);
        self.rt.edit(|d| d.error = None);
        Ok(FileOutcome::Failed)
    }

    /// The source file changed size or time: the totals follow.
    async fn source_changed(
        &self,
        idx: usize,
        file: &FileRow,
        old_size: u64,
        size: u64,
        mtime_ms: Option<i64>,
    ) {
        let (job, seq) = (self.id.clone(), file.seq);
        let _ = self
            .db(move |c| store::set_file_source(c, &job, idx, seq, size, mtime_ms, None))
            .await;
        let is_item = file.rel.is_empty();
        self.rt.edit_item(idx, |i| {
            i.bytes_total = (i.bytes_total + size).saturating_sub(old_size);
            if is_item {
                i.size = size;
                i.mtime_ms = mtime_ms;
            }
        });
    }

    /// One try at copying a file from `offset`.
    async fn attempt(&self, a: &Attempt<'_>) -> Flow<Result<Verified, AttemptErr>> {
        let (Some(src), Some(dst)) = (
            self.state.agents.get(&self.src_id),
            self.state.agents.get(&self.dst_id),
        ) else {
            let name = if self.state.agents.is_online(&self.src_id) {
                &self.dst_name
            } else {
                &self.src_name
            };
            return Ok(Err(AttemptErr::Failed(offline(name))));
        };
        let length = a.size - a.offset;
        let (transfer_id, waiter) = self.state.transfers.expect(&self.src_id);
        let request = AgentRequest::Hash(HashRequest::Read {
            transfer_id,
            path: a.src_path.to_string(),
            offset: a.offset,
            expect: Some(FileBaseline {
                size: a.size,
                mtime_ms: a.mtime_ms,
            }),
        });
        self.set_phase(Some(if a.offset > 0 {
            TransferPhase::Checking
        } else {
            TransferPhase::Copying
        }));

        // The pipe between them (a file with nothing left to send has none).
        let mut pipe = None;
        if length > 0 {
            let rt = self.rt.clone();
            let mut first = a.offset == 0;
            pipe = Some(relay::start(
                self.engine.throttle.clone(),
                self.engine.stats.clone(),
                self.engine.faults.clone(),
                move |n| {
                    rt.live.fetch_add(n, Ordering::Relaxed);
                    if !first {
                        first = true;
                        rt.edit(|d| d.phase = Some(TransferPhase::Copying));
                    }
                },
            ));
        }
        let (relay_tx, body, _pump) = match pipe {
            Some(p) => (Some(p.source), Some(p.body), Some(p.pump)),
            None => (None, None, None),
        };

        let source = source_side(
            self.rt.clone(),
            src,
            request,
            waiter,
            a.size,
            length,
            relay_tx,
        );
        let dest = dest_side(&self.state, dst, a, body, length);
        let joined = self.guard(join_sides(source, dest)).await?;
        let (s, (offset, digest)) = match joined {
            Ok(v) => v,
            Err(SideErr { side, err }) => {
                return Ok(Err(match side {
                    Side::Source
                        if matches!(
                            err.code,
                            ErrorCode::Stale | ErrorCode::RangeNotSatisfiable
                        ) =>
                    {
                        AttemptErr::Stale
                    }
                    _ => AttemptErr::Failed(err),
                }));
            }
        };
        if offset != a.size || s.size != a.size {
            return Ok(Err(AttemptErr::Failed(ErrorBody::new(
                ErrorCode::Internal,
                format!(
                    "the copy of a file ended at {offset} of {} bytes (source: {})",
                    a.size, s.size
                ),
            ))));
        }
        if !valid_digest(&s.digest) || !valid_digest(&digest) {
            return Ok(Err(AttemptErr::Failed(ErrorBody::new(
                ErrorCode::Internal,
                "an agent sent a hash that isn't a BLAKE3 digest",
            ))));
        }
        if s.digest != digest {
            return Ok(Err(AttemptErr::Mismatch));
        }
        Ok(Ok(Verified {
            digest,
            mtime_ms: s.mtime_ms,
            mode: s.mode,
        }))
    }
}

/// The source agent's side: hash the prefix, announce, upload through the
/// pipe, report the digest.
async fn source_side(
    rt: Arc<super::JobRt>,
    handle: Arc<AgentHandle>,
    request: AgentRequest,
    waiter: TransferWaiter,
    expected_size: u64,
    length: u64,
    relay_tx: Option<oneshot::Sender<RelaySource>>,
) -> Result<SourceOut, ErrorBody> {
    let mut stream = handle.request_stream(request)?;
    let (mtime_ms, mode) = loop {
        match stream.next().await? {
            (AgentResponse::Hash(HashResponse::Progress { .. }), _) => {}
            (
                AgentResponse::Hash(HashResponse::Started {
                    size,
                    length: promised,
                    mtime_ms,
                    mode,
                }),
                _,
            ) => {
                if size != expected_size {
                    return Err(ErrorBody::new(
                        ErrorCode::Stale,
                        "the file changed since it was listed",
                    ));
                }
                if promised != length {
                    return Err(ErrorBody::new(
                        ErrorCode::Internal,
                        "the source promised a different number of bytes than asked for",
                    ));
                }
                break (mtime_ms, mode);
            }
            (other, _) => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("unexpected answer to a hashed read: {other:?}"),
                ));
            }
        }
    };
    if length > 0 {
        let delivery = wait_for_post(&mut stream, &handle, waiter).await?;
        let body = RelayBody::new(
            delivery,
            length,
            stream.cancel_guard(),
            handle.cancel.clone(),
        );
        if let Some(tx) = relay_tx {
            let _ = tx.send(Box::new(body));
        }
    }
    loop {
        match stream.next().await? {
            (AgentResponse::Hash(HashResponse::Progress { .. }), _) => {}
            (
                AgentResponse::Hash(HashResponse::Digest {
                    blake3,
                    size,
                    mtime_ms: end_mtime,
                }),
                _,
            ) => {
                rt.edit(|d| d.phase = Some(TransferPhase::Verifying));
                return Ok(SourceOut {
                    digest: blake3,
                    size,
                    mtime_ms: end_mtime.or(mtime_ms),
                    mode,
                });
            }
            (other, _) => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("unexpected answer to a hashed read: {other:?}"),
                ));
            }
        }
    }
}

/// Waits for the source's POST while still watching its answers (an error
/// frame ends the wait at once).
async fn wait_for_post(
    stream: &mut crate::agents::ResponseStream,
    handle: &Arc<AgentHandle>,
    waiter: TransferWaiter,
) -> Result<Delivery, ErrorBody> {
    let wait = waiter.wait(TRANSFER_WAIT);
    tokio::pin!(wait);
    loop {
        tokio::select! {
            d = &mut wait => return d,
            _ = handle.cancel.cancelled() => {
                return Err(ErrorBody::new(
                    ErrorCode::NodeOffline,
                    "the node's agent disconnected",
                ));
            }
            frame = stream.next() => match frame {
                Ok(_) => {}
                Err(e) => return Err(e),
            },
        }
    }
}

/// The destination agent's side: pull the bytes, hash them, say what the
/// file holds now.
async fn dest_side(
    state: &crate::state::AppState,
    handle: Arc<AgentHandle>,
    a: &Attempt<'_>,
    body: Option<Body>,
    length: u64,
) -> Result<(u64, String), ErrorBody> {
    // The offer is withdrawn when `_ticket` drops, whatever happens.
    let (pull_id, _ticket) = match body {
        Some(body) => {
            let (id, ticket) =
                state
                    .pulls
                    .offer_for(&handle.node_id, body, length, pull_ttl(a.offset));
            (id, Some(ticket))
        }
        None => (String::new(), None),
    };
    let mut stream = handle.request_stream(AgentRequest::Write(WriteRequest::ReceiveChunk {
        receive_id: a.item.receive_id.clone(),
        path: a.target.to_string(),
        rel: a.rel.to_string(),
        transfer_id: pull_id,
        offset: a.offset,
        length,
    }))?;
    loop {
        match stream.next().await? {
            (AgentResponse::Write(WriteResponse::Progress { .. }), _) => {}
            (AgentResponse::Write(WriteResponse::ReceiveHashed { offset, blake3 }), _) => {
                return Ok((offset, blake3));
            }
            (other, _) => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("unexpected answer to a receive request: {other:?}"),
                ));
            }
        }
    }
}

#[allow(dead_code)]
fn _unused(_: Stopped) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claim_deadline_grows_with_what_the_destination_must_rehash() {
        assert_eq!(pull_ttl(0), PULL_TTL_BASE);
        // 1 TiB at the floor rate is about 14.5 hours on top.
        let ttl = pull_ttl(1 << 40);
        assert!(ttl > Duration::from_secs(14 * 3600), "{ttl:?}");
        assert!(ttl < Duration::from_secs(16 * 3600), "{ttl:?}");
        // 20 GB (the case that used to time out) gets at least 16 more minutes.
        assert!(pull_ttl(20_000_000_000) > PULL_TTL_BASE + Duration::from_secs(900));
    }
}
