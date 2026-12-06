//! Reading a byte range of a file through an agent.
//!
//! [`open_read`] registers a transfer, asks the agent to `ReadRange`, waits
//! for `ReadStarted` and for the agent's POST, and returns a [`RelayBody`]: a
//! stream of exactly the promised bytes. Dropping the body early cancels the
//! read on the agent and answers its POST with 410. The body also ends (with
//! an error) when the agent's connection goes away or the upload stalls.

use super::registry::CancelGuard;
use super::transfers::{Delivery, TRANSFER_WAIT};
use crate::state::AppState;
use axum::body::BodyDataStream;
use bytes::Bytes;
use futures_util::Stream;
use keepnet_proto::agent::{AgentRequest, AgentResponse};
use keepnet_proto::{ErrorBody, ErrorCode};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Sleep;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

/// How long the relay waits for the next chunk of an agent's upload.
pub const RELAY_IDLE: Duration = Duration::from_secs(60);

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
    // Don't sit out the whole wait if the agent's connection drops meanwhile.
    let delivery = tokio::select! {
        d = waiter.wait(TRANSFER_WAIT) => d?,
        _ = handle.cancel.cancelled() => {
            return Err(ErrorBody::new(
                ErrorCode::NodeOffline,
                "the node's agent disconnected",
            ));
        }
    };
    Ok(OpenRead {
        size,
        length: promised,
        mtime_ms,
        body: RelayBody::new(delivery, promised, guard, handle.cancel.clone()),
    })
}

/// Streams exactly `remaining` bytes of an agent's upload to a consumer.
///
/// Extra bytes are dropped; a short upload, a stalled upload or a lost agent
/// connection ends in an I/O error, so the browser sees a failed download
/// instead of a silently truncated file. The agent's POST is answered 204 as
/// soon as the last promised byte has been handed on (hyper drops a
/// `Content-Length` body right after its final byte without polling for the
/// end, so completion cannot wait for the stream to report `None`).
pub struct RelayBody {
    inner: Option<BodyDataStream>,
    remaining: u64,
    done: Option<oneshot::Sender<()>>,
    guard: Option<CancelGuard>,
    cancelled: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    idle: Option<Pin<Box<Sleep>>>,
    idle_for: Duration,
    /// The last poll returned `Pending` on the upload. While false, the
    /// reader (browser) was the slow side, so the idle clock restarts on the
    /// next poll: it measures only how long the agent is silent.
    waiting: bool,
}

impl RelayBody {
    pub fn new(
        delivery: Delivery,
        length: u64,
        guard: CancelGuard,
        connection: CancellationToken,
    ) -> Self {
        Self::build(delivery, length, Some(guard), connection, RELAY_IDLE)
    }

    fn build(
        delivery: Delivery,
        length: u64,
        guard: Option<CancelGuard>,
        connection: CancellationToken,
        idle_for: Duration,
    ) -> Self {
        RelayBody {
            inner: Some(delivery.body.into_data_stream()),
            remaining: length,
            done: Some(delivery.done),
            guard,
            cancelled: Some(Box::pin(connection.cancelled_owned())),
            idle: Some(Box::pin(tokio::time::sleep(idle_for))),
            idle_for,
            // Counting from creation: the first chunk is owed by the agent.
            waiting: true,
        }
    }

    pub fn empty() -> Self {
        RelayBody {
            inner: None,
            remaining: 0,
            done: None,
            guard: None,
            cancelled: None,
            idle: None,
            idle_for: RELAY_IDLE,
            waiting: false,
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
        self.cancelled = None;
        self.idle = None;
    }

    /// Gives up: the agent's POST gets 410 and the read is cancelled.
    fn abort(&mut self) {
        self.inner = None;
        self.done = None;
        self.cancelled = None;
        self.idle = None;
    }
}

impl Drop for RelayBody {
    fn drop(&mut self) {
        // Everything was delivered but nobody polled again to see the end.
        if self.remaining == 0 {
            self.complete();
        }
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
        if let Some(c) = this.cancelled.as_mut()
            && c.as_mut().poll(cx).is_ready()
        {
            this.abort();
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "the agent disconnected during the transfer",
            ))));
        }
        if !this.waiting
            && let Some(idle) = this.idle.as_mut()
        {
            // The reader is back after a pause of its own; only time spent
            // waiting on the agent counts toward the stall timeout.
            idle.as_mut()
                .reset(tokio::time::Instant::now() + this.idle_for);
        }
        loop {
            match Pin::new(&mut *inner).poll_next(cx) {
                Poll::Pending => {
                    this.waiting = true;
                    if let Some(idle) = this.idle.as_mut()
                        && idle.as_mut().poll(cx).is_ready()
                    {
                        this.abort();
                        return Poll::Ready(Some(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "the agent stopped sending data",
                        ))));
                    }
                    return Poll::Pending;
                }
                Poll::Ready(Some(Ok(mut chunk))) => {
                    this.waiting = false;
                    if chunk.is_empty() {
                        continue;
                    }
                    if chunk.len() as u64 > this.remaining {
                        chunk.truncate(this.remaining as usize);
                    }
                    this.remaining -= chunk.len() as u64;
                    if this.remaining == 0 {
                        this.complete();
                    } else if let Some(idle) = this.idle.as_mut() {
                        idle.as_mut()
                            .reset(tokio::time::Instant::now() + this.idle_for);
                    }
                    return Poll::Ready(Some(Ok(chunk)));
                }
                Poll::Ready(Some(Err(e))) => {
                    this.abort();
                    return Poll::Ready(Some(Err(std::io::Error::other(e))));
                }
                Poll::Ready(None) => {
                    // The agent finished before sending everything it promised.
                    this.abort();
                    return Poll::Ready(Some(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the agent sent fewer bytes than expected",
                    ))));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use futures_util::StreamExt;

    fn delivery(body: Body) -> (Delivery, oneshot::Receiver<()>) {
        let (tx, rx) = oneshot::channel();
        (Delivery { body, done: tx }, rx)
    }

    #[tokio::test]
    async fn completes_when_the_last_byte_is_delivered() {
        let (d, done) = delivery(Body::from("hello"));
        let mut b = RelayBody::build(d, 5, None, CancellationToken::new(), RELAY_IDLE);
        assert_eq!(b.next().await.unwrap().unwrap(), "hello");
        // Dropped without polling for the end, like hyper does.
        drop(b);
        assert!(done.await.is_ok(), "done signalled, not dropped");
    }

    #[tokio::test]
    async fn dropping_early_does_not_complete() {
        let (d, done) = delivery(Body::from("hello"));
        let b = RelayBody::build(d, 5, None, CancellationToken::new(), RELAY_IDLE);
        drop(b);
        assert!(done.await.is_err(), "an unfinished read is not a success");
    }

    #[tokio::test]
    async fn stalled_upload_times_out() {
        let stream = futures_util::stream::pending::<Result<Bytes, std::io::Error>>();
        let (d, done) = delivery(Body::from_stream(stream));
        let mut b = RelayBody::build(
            d,
            10,
            None,
            CancellationToken::new(),
            Duration::from_millis(50),
        );
        let err = b.next().await.unwrap().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(done.await.is_err(), "the POST handler sees 410");
    }

    #[tokio::test]
    async fn a_paused_reader_does_not_trip_the_stall_timeout() {
        // The browser stops reading for longer than the idle limit (paused
        // video); the agent then sends promptly once reading resumes.
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        let (d, done) = delivery(Body::from_stream(stream));
        let mut b = RelayBody::build(
            d,
            10,
            None,
            CancellationToken::new(),
            Duration::from_millis(50),
        );
        tx.send(Ok(Bytes::from_static(b"hello"))).await.unwrap();
        assert_eq!(b.next().await.unwrap().unwrap(), "hello");
        tokio::time::sleep(Duration::from_millis(150)).await;
        let sender = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            tx.send(Ok(Bytes::from_static(b"world"))).await.unwrap();
        });
        assert_eq!(b.next().await.unwrap().unwrap(), "world");
        assert!(b.next().await.is_none());
        sender.await.unwrap();
        assert!(done.await.is_ok(), "the POST handler sees 204");
    }

    #[tokio::test]
    async fn agent_connection_loss_ends_the_body() {
        let stream = futures_util::stream::pending::<Result<Bytes, std::io::Error>>();
        let (d, done) = delivery(Body::from_stream(stream));
        let conn = CancellationToken::new();
        let mut b = RelayBody::build(d, 10, None, conn.clone(), RELAY_IDLE);
        let reader = tokio::spawn(async move { b.next().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        conn.cancel();
        let err = reader.await.unwrap().unwrap().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionAborted);
        assert!(done.await.is_err());
    }
}
