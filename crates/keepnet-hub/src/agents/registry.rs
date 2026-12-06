//! Online agents and request/response correlation.
//!
//! Each connected agent has an [`AgentHandle`]: a sender into its WebSocket
//! writer task and a table of in-flight requests. A request returns a
//! [`ResponseStream`]; dropping it before the final response sends `Cancel`.

use keepnet_proto::agent::{
    AgentRequest, AgentResponse, Hello, HubMessage, RequestFrame, ResponseFrame,
};
use keepnet_proto::fs::EntryDetails;
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// How long the hub waits for one response frame from an agent.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Most entries the hub will collect for one folder listing, so a pathological
/// folder can't exhaust memory.
pub const MAX_LISTING_ENTRIES: usize = 2_000_000;

/// Something for the connection's writer task to put on the wire.
#[derive(Debug)]
pub enum Outbound {
    Text(String),
    Close { code: u16, reason: String },
}

type Frame = (Result<AgentResponse, ErrorBody>, bool);

#[derive(Default)]
struct Pending {
    closed: bool,
    map: HashMap<u64, mpsc::UnboundedSender<Frame>>,
}

/// One live agent connection.
pub struct AgentHandle {
    pub node_id: String,
    pub node_name: String,
    pub conn_id: u64,
    pub hello: Hello,
    tx: mpsc::UnboundedSender<Outbound>,
    pending: Mutex<Pending>,
    next_id: AtomicU64,
    /// Cancelled when this connection ends.
    pub cancel: CancellationToken,
}

impl AgentHandle {
    pub fn new(
        node_id: String,
        node_name: String,
        conn_id: u64,
        hello: Hello,
        tx: mpsc::UnboundedSender<Outbound>,
    ) -> Arc<Self> {
        Arc::new(AgentHandle {
            node_id,
            node_name,
            conn_id,
            hello,
            tx,
            pending: Mutex::new(Pending::default()),
            next_id: AtomicU64::new(0),
            cancel: CancellationToken::new(),
        })
    }

    fn send(&self, msg: &HubMessage) -> bool {
        match serde_json::to_string(msg) {
            Ok(text) => self.tx.send(Outbound::Text(text)).is_ok(),
            Err(e) => {
                tracing::error!("encoding hub message: {e}");
                false
            }
        }
    }

    /// Sends a request and returns the stream of its responses.
    pub fn request_stream(
        self: &Arc<Self>,
        request: AgentRequest,
    ) -> Result<ResponseStream, ErrorBody> {
        let cap = request.capability();
        if !self.hello.capabilities.iter().any(|c| c == cap) {
            return Err(ErrorBody::new(
                ErrorCode::Unsupported,
                format!("the agent on this node doesn't support {cap}"),
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut p = self.pending.lock().expect("pending poisoned");
            if p.closed {
                return Err(offline());
            }
            p.map.insert(id, tx);
        }
        if !self.send(&HubMessage::Request(RequestFrame { id, request })) {
            self.forget(id);
            return Err(offline());
        }
        Ok(ResponseStream {
            handle: self.clone(),
            id,
            rx,
            finished: false,
            timeout: REQUEST_TIMEOUT,
        })
    }

    /// Routes a response frame to whoever is waiting for it.
    pub fn dispatch(&self, frame: ResponseFrame) {
        let result: Result<AgentResponse, ErrorBody> = frame.result.into();
        let last = !frame.more || result.is_err();
        let mut p = self.pending.lock().expect("pending poisoned");
        match p.map.get(&frame.id) {
            Some(tx) => {
                let _ = tx.send((result, !last));
                if last {
                    p.map.remove(&frame.id);
                }
            }
            None => tracing::debug!(
                id = frame.id,
                "response for an unknown or cancelled request"
            ),
        }
    }

    fn forget(&self, id: u64) {
        self.pending
            .lock()
            .expect("pending poisoned")
            .map
            .remove(&id);
    }

    fn send_cancel(&self, id: u64) {
        self.forget(id);
        self.send(&HubMessage::Cancel { id });
    }

    /// Fails every in-flight request and refuses new ones.
    pub fn close_pending(&self) {
        let mut p = self.pending.lock().expect("pending poisoned");
        p.closed = true;
        p.map.clear();
    }

    /// Asks the writer task to say goodbye (optionally) and close.
    pub fn close(&self, goodbye: Option<ErrorBody>, code: u16, reason: &str) {
        if let Some(g) = goodbye {
            self.send(&HubMessage::Goodbye(g));
        }
        let _ = self.tx.send(Outbound::Close {
            code,
            reason: reason.to_string(),
        });
    }

    /// True once the connection's writer task has gone away.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

fn offline() -> ErrorBody {
    ErrorBody::new(ErrorCode::NodeOffline, "the node's agent is not connected")
}

/// The responses to one request. Dropping it before the last response arrives
/// tells the agent to stop (`Cancel`).
pub struct ResponseStream {
    handle: Arc<AgentHandle>,
    id: u64,
    rx: mpsc::UnboundedReceiver<Frame>,
    finished: bool,
    timeout: Duration,
}

impl ResponseStream {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Overrides the per-frame timeout (tests).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The next response and whether more follow.
    pub async fn next(&mut self) -> Result<(AgentResponse, bool), ErrorBody> {
        if self.finished {
            return Err(ErrorBody::new(
                ErrorCode::Internal,
                "response stream already finished",
            ));
        }
        match tokio::time::timeout(self.timeout, self.rx.recv()).await {
            Err(_) => Err(ErrorBody::new(
                ErrorCode::Timeout,
                "the agent did not answer in time",
            )),
            Ok(None) => {
                self.finished = true;
                Err(offline())
            }
            Ok(Some((result, more))) => {
                if !more || result.is_err() {
                    self.finished = true;
                }
                result.map(|r| (r, more))
            }
        }
    }

    /// Waits for the single answer of a one-response request.
    pub async fn single(mut self) -> Result<AgentResponse, ErrorBody> {
        let (resp, _more) = self.next().await?;
        Ok(resp)
    }

    /// Collects all `DirChunk`s of a listing.
    pub async fn collect_entries(mut self) -> Result<Vec<FileEntry>, ErrorBody> {
        let mut out = Vec::new();
        loop {
            match self.next().await? {
                (AgentResponse::DirChunk { entries }, more) => {
                    out.extend(entries);
                    if out.len() > MAX_LISTING_ENTRIES {
                        return Err(ErrorBody::new(
                            ErrorCode::Io,
                            "the folder has too many entries to list",
                        ));
                    }
                    if !more {
                        return Ok(out);
                    }
                }
                (other, _) => {
                    return Err(ErrorBody::new(
                        ErrorCode::Internal,
                        format!("unexpected response to a listing: {other:?}"),
                    ));
                }
            }
        }
    }

    /// A guard that cancels this request when dropped, for requests whose
    /// work continues after the first response (`ReadRange`).
    pub fn cancel_guard(&self) -> CancelGuard {
        CancelGuard {
            handle: Some(self.handle.clone()),
            id: self.id,
        }
    }
}

impl Drop for ResponseStream {
    fn drop(&mut self) {
        if !self.finished {
            self.handle.send_cancel(self.id);
        }
    }
}

/// Sends `Cancel{id}` to the agent when dropped, unless disarmed.
pub struct CancelGuard {
    handle: Option<Arc<AgentHandle>>,
    id: u64,
}

impl CancelGuard {
    pub fn disarm(&mut self) {
        self.handle = None;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.send_cancel(self.id);
        }
    }
}

/// All online agents, by node id.
pub struct AgentRegistry {
    online: Mutex<HashMap<String, Arc<AgentHandle>>>,
    next_conn: AtomicU64,
    /// Bumped whenever a node comes online or goes offline.
    changes: watch::Sender<u64>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        AgentRegistry {
            online: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(0),
            changes: watch::channel(0).0,
        }
    }
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A receiver that wakes whenever any node comes online or goes
    /// offline. Waiters should also re-check on a timer: this is a hint.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn changed(&self) {
        self.changes.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn next_conn_id(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Registers a connection; returns the connection it replaced, if any.
    pub fn register(&self, handle: Arc<AgentHandle>) -> Option<Arc<AgentHandle>> {
        let old = self
            .online
            .lock()
            .expect("registry poisoned")
            .insert(handle.node_id.clone(), handle);
        self.changed();
        old
    }

    /// Removes the connection, but only if it is still the registered one.
    pub fn unregister(&self, node_id: &str, conn_id: u64) {
        let mut m = self.online.lock().expect("registry poisoned");
        if m.get(node_id).is_some_and(|h| h.conn_id == conn_id) {
            m.remove(node_id);
            drop(m);
            self.changed();
        }
    }

    pub fn get(&self, node_id: &str) -> Option<Arc<AgentHandle>> {
        self.online
            .lock()
            .expect("registry poisoned")
            .get(node_id)
            .cloned()
    }

    pub fn is_online(&self, node_id: &str) -> bool {
        self.get(node_id).is_some()
    }

    pub fn online_ids(&self) -> HashSet<String> {
        self.online
            .lock()
            .expect("registry poisoned")
            .keys()
            .cloned()
            .collect()
    }

    /// Disconnects a node's live connection, if any. The node stops counting
    /// as online immediately, not once its socket task notices the close.
    pub fn disconnect(&self, node_id: &str, goodbye: Option<ErrorBody>, code: u16, reason: &str) {
        let removed = self
            .online
            .lock()
            .expect("registry poisoned")
            .remove(node_id);
        if let Some(h) = removed {
            h.close(goodbye, code, reason);
            self.changed();
        }
    }

    /// Disconnects everyone (hub shutdown).
    pub fn close_all(&self) {
        let all: Vec<_> = self
            .online
            .lock()
            .expect("registry poisoned")
            .values()
            .cloned()
            .collect();
        for h in all {
            h.close(None, 1001, "hub shutting down");
        }
    }

    /// Sends a request to a node and returns the response stream.
    pub fn stream(
        &self,
        node_id: &str,
        request: AgentRequest,
    ) -> Result<ResponseStream, ErrorBody> {
        self.get(node_id)
            .ok_or_else(offline)?
            .request_stream(request)
    }

    /// One request, one answer.
    pub async fn request(
        &self,
        node_id: &str,
        request: AgentRequest,
    ) -> Result<AgentResponse, ErrorBody> {
        self.stream(node_id, request)?.single().await
    }

    /// Lists a folder, collecting every chunk.
    pub async fn list_dir(&self, node_id: &str, path: &str) -> Result<Vec<FileEntry>, ErrorBody> {
        self.stream(
            node_id,
            AgentRequest::ListDir {
                path: path.to_string(),
            },
        )?
        .collect_entries()
        .await
    }

    pub async fn stat(&self, node_id: &str, path: &str) -> Result<FileEntry, ErrorBody> {
        match self
            .request(
                node_id,
                AgentRequest::Stat {
                    path: path.to_string(),
                },
            )
            .await?
        {
            AgentResponse::Entry { entry } => Ok(entry),
            other => Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("unexpected response to stat: {other:?}"),
            )),
        }
    }

    /// A node's [`Details`](AgentRequest::Details) for one path: the entry
    /// and what the agent knows beyond it. An agent without `fs.details`
    /// answers with a plain stat and no details.
    pub async fn details(
        &self,
        node_id: &str,
        path: &str,
    ) -> Result<(FileEntry, Option<EntryDetails>), ErrorBody> {
        let agent = self.get(node_id).ok_or_else(offline)?;
        let supported = agent
            .hello
            .capabilities
            .iter()
            .any(|c| c == keepnet_proto::agent::CAP_DETAILS);
        if !supported {
            return Ok((self.stat(node_id, path).await?, None));
        }
        let request = AgentRequest::Details {
            path: path.to_string(),
        };
        match agent.request_stream(request)?.single().await? {
            AgentResponse::Details { entry, details } => Ok((entry, Some(details))),
            other => Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("unexpected response to details: {other:?}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::agent::{CAP_FS_READ, ResponseResult};
    use keepnet_proto::{EntryKind, fs::Volume};

    fn handle() -> (Arc<AgentHandle>, mpsc::UnboundedReceiver<Outbound>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let hello = Hello {
            protocol_version: 1,
            agent_version: "t".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            hostname: "h".into(),
            capabilities: vec![CAP_FS_READ.into()],
            read_only_paths: vec![],
            home_path: None,
            start_path: None,
            places: vec![],
        };
        (
            AgentHandle::new("n1".into(), "node-a".into(), 1, hello, tx),
            rx,
        )
    }

    fn sent(rx: &mut mpsc::UnboundedReceiver<Outbound>) -> HubMessage {
        match rx.try_recv().expect("a message was sent") {
            Outbound::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn ok_frame(id: u64, more: bool, r: AgentResponse) -> ResponseFrame {
        ResponseFrame {
            id,
            more,
            result: ResponseResult::Ok(r),
        }
    }

    #[tokio::test]
    async fn single_response_round_trip() {
        let (h, mut rx) = handle();
        let s = h.request_stream(AgentRequest::Volumes).unwrap();
        let HubMessage::Request(f) = sent(&mut rx) else {
            panic!()
        };
        assert_eq!(f.request, AgentRequest::Volumes);
        h.dispatch(ok_frame(
            f.id,
            false,
            AgentResponse::Volumes {
                volumes: Vec::<Volume>::new(),
            },
        ));
        assert!(matches!(
            s.single().await.unwrap(),
            AgentResponse::Volumes { .. }
        ));
        // Finished requests are not cancelled on drop.
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn chunked_listing_is_collected_in_order() {
        let (h, mut rx) = handle();
        let s = h
            .request_stream(AgentRequest::ListDir { path: "/".into() })
            .unwrap();
        let HubMessage::Request(f) = sent(&mut rx) else {
            panic!()
        };
        let e = |n: &str| FileEntry::new(n, format!("/{n}"), EntryKind::File, 1);
        h.dispatch(ok_frame(
            f.id,
            true,
            AgentResponse::DirChunk {
                entries: vec![e("a"), e("b")],
            },
        ));
        h.dispatch(ok_frame(
            f.id,
            true,
            AgentResponse::DirChunk {
                entries: vec![e("c")],
            },
        ));
        h.dispatch(ok_frame(
            f.id,
            false,
            AgentResponse::DirChunk { entries: vec![] },
        ));
        let names: Vec<_> = s
            .collect_entries()
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[tokio::test]
    async fn errors_end_the_request() {
        let (h, mut rx) = handle();
        let s = h
            .request_stream(AgentRequest::Stat { path: "/x".into() })
            .unwrap();
        let HubMessage::Request(f) = sent(&mut rx) else {
            panic!()
        };
        h.dispatch(ResponseFrame {
            id: f.id,
            more: false,
            result: ResponseResult::Err(ErrorBody::new(ErrorCode::NotFound, "gone")),
        });
        let err = s.single().await.unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn dropping_sends_cancel_once() {
        let (h, mut rx) = handle();
        let s = h
            .request_stream(AgentRequest::ListDir { path: "/".into() })
            .unwrap();
        let HubMessage::Request(f) = sent(&mut rx) else {
            panic!()
        };
        drop(s);
        assert_eq!(sent(&mut rx), HubMessage::Cancel { id: f.id });
        // A late response is ignored.
        h.dispatch(ok_frame(
            f.id,
            false,
            AgentResponse::DirChunk { entries: vec![] },
        ));
    }

    #[tokio::test]
    async fn timeout_then_cancel() {
        let (h, mut rx) = handle();
        let mut s = h
            .request_stream(AgentRequest::Volumes)
            .unwrap()
            .with_timeout(Duration::from_millis(30));
        let HubMessage::Request(f) = sent(&mut rx) else {
            panic!()
        };
        assert_eq!(s.next().await.unwrap_err().code, ErrorCode::Timeout);
        drop(s);
        assert_eq!(sent(&mut rx), HubMessage::Cancel { id: f.id });
    }

    #[tokio::test]
    async fn closing_fails_pending_and_refuses_new() {
        let (h, mut rx) = handle();
        let s = h.request_stream(AgentRequest::Volumes).unwrap();
        let _ = sent(&mut rx);
        h.close_pending();
        assert_eq!(s.single().await.unwrap_err().code, ErrorCode::NodeOffline);
        assert_eq!(
            h.request_stream(AgentRequest::Volumes).err().unwrap().code,
            ErrorCode::NodeOffline
        );
    }

    #[tokio::test]
    async fn capability_is_enforced() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let hello = Hello {
            protocol_version: 1,
            agent_version: "t".into(),
            os: "linux".into(),
            arch: "x".into(),
            hostname: "h".into(),
            capabilities: vec![],
            read_only_paths: vec![],
            home_path: None,
            start_path: None,
            places: vec![],
        };
        let h = AgentHandle::new("n".into(), "n".into(), 1, hello, tx);
        assert_eq!(
            h.request_stream(AgentRequest::Volumes).err().unwrap().code,
            ErrorCode::Unsupported
        );
    }

    #[tokio::test]
    async fn arrivals_and_departures_wake_subscribers() {
        let reg = AgentRegistry::new();
        let mut rx = reg.subscribe();
        let (a, _ra) = handle();
        reg.register(a);
        assert!(rx.has_changed().unwrap(), "a node came online");
        rx.borrow_and_update();
        reg.unregister("n1", 99);
        assert!(
            !rx.has_changed().unwrap(),
            "a stale unregister is no change"
        );
        reg.disconnect("n1", None, 1001, "test");
        assert!(rx.has_changed().unwrap(), "a node went offline");
        rx.borrow_and_update();
        reg.disconnect("n1", None, 1001, "test");
        assert!(!rx.has_changed().unwrap(), "nothing was online");
        let (a, _ra) = handle();
        reg.register(a);
        rx.borrow_and_update();
        reg.unregister("n1", 1);
        assert!(rx.has_changed().unwrap());
    }

    #[tokio::test]
    async fn newer_connection_replaces_older() {
        let reg = AgentRegistry::new();
        let (a, _ra) = handle();
        let (tx, _rb) = mpsc::unbounded_channel();
        let b = AgentHandle::new("n1".into(), "node-a".into(), 2, a.hello.clone(), tx);
        assert!(reg.register(a.clone()).is_none());
        let old = reg.register(b.clone()).unwrap();
        assert_eq!(old.conn_id, 1);
        reg.unregister("n1", 1);
        assert!(reg.is_online("n1"), "stale unregister is ignored");
        reg.unregister("n1", 2);
        assert!(!reg.is_online("n1"));
        assert_eq!(
            reg.request("n1", AgentRequest::Volumes)
                .await
                .unwrap_err()
                .code,
            ErrorCode::NodeOffline
        );
    }
}
