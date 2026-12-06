//! Reading a byte range of a file through an agent.
//!
//! [`open_read`] registers a transfer, asks the agent to `ReadRange`, waits
//! for `ReadStarted` and for the agent's POST, and returns a [`RelayBody`]: a
//! stream of exactly the promised bytes. Dropping the body early cancels the
//! read on the agent and answers its POST with 410.

use super::registry::CancelGuard;
use super::transfers::{Delivery, TRANSFER_WAIT};
use crate::state::AppState;
use axum::body::BodyDataStream;
use bytes::Bytes;
use futures_util::Stream;
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::{ErrorBody, ErrorCode};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::oneshot;

/// An opened read: what the agent said and the byte stream.
pub struct OpenRead {
    pub size: u64,
    pub length: u64,
    pub mtime_ms: Option<i64>,
    pub body: RelayBody,
}

pub async fn open_read(
    state: &AppState,
    node_id: &str,
    path: &str,
    offset: u64,
    length: Option<u64>,
) -> Result<OpenRead, ErrorBody> {
    let handle = state.agents.get(node_id).ok_or_else(|| {
        ErrorBody::new(ErrorCode::NodeOffline, "the node's agent is not connected")
    })?;
    let (transfer_id, waiter) = state.transfers.expect(node_id);
    let mut stream = handle.request_stream(AgentRequest::ReadRange {
        transfer_id,
        path: path.to_string(),
        offset,
        length,
    })?;
    let (first, _more) = stream.next().await?;
    let AgentResponse::ReadStarted {
        size,
        length: promised,
        mtime_ms,
    } = first
    else {
        return Err(ErrorBody::new(
            ErrorCode::Internal,
            "unexpected response to a read request",
        ));
    };
    let guard = stream.cancel_guard();
    drop(stream);
    if promised == 0 {
        // Nothing to send; the agent may not POST at all.
        let mut guard = guard;
        guard.disarm();
        return Ok(OpenRead {
            size,
            length: 0,
            mtime_ms,
            body: RelayBody::empty(),
        });
    }
    let delivery = waiter.wait(TRANSFER_WAIT).await?;
    Ok(OpenRead {
        size,
        length: promised,
        mtime_ms,
        body: RelayBody::new(delivery, promised, guard),
    })
}

/// Streams exactly `remaining` bytes of an agent's upload to a consumer.
///
/// Extra bytes are dropped; a short upload ends in an I/O error, so the
/// browser sees a failed download instead of a silently truncated file.
pub struct RelayBody {
    inner: Option<BodyDataStream>,
    remaining: u64,
    done: Option<oneshot::Sender<()>>,
    guard: Option<CancelGuard>,
}

impl RelayBody {
    pub fn new(delivery: Delivery, length: u64, guard: CancelGuard) -> Self {
        RelayBody {
            inner: Some(delivery.body.into_data_stream()),
            remaining: length,
            done: Some(delivery.done),
            guard: Some(guard),
        }
    }

    pub fn empty() -> Self {
        RelayBody {
            inner: None,
            remaining: 0,
            done: None,
            guard: None,
        }
    }

    fn complete(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
        if let Some(g) = self.guard.as_mut() {
            g.disarm();
        }
        self.inner = None;
    }
}

impl Stream for RelayBody {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if this.remaining == 0 {
            this.complete();
            return Poll::Ready(None);
        }
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(None);
        };
        loop {
            match Pin::new(&mut *inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(mut chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    if chunk.len() as u64 > this.remaining {
                        chunk.truncate(this.remaining as usize);
                    }
                    this.remaining -= chunk.len() as u64;
                    return Poll::Ready(Some(Ok(chunk)));
                }
                Poll::Ready(Some(Err(e))) => {
                    this.inner = None;
                    return Poll::Ready(Some(Err(std::io::Error::other(e))));
                }
                Poll::Ready(None) => {
                    // The agent finished before sending everything it promised.
                    this.complete();
                    return Poll::Ready(Some(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the agent sent fewer bytes than expected",
                    ))));
                }
            }
        }
    }
}
