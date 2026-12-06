//! A tiny fake hub for the agent's integration tests. It serves `/join`,
//! upgrades `/connect`, lets tests send requests over the WebSocket and
//! collects the bytes the agent POSTs to the transfer endpoint.
#![allow(dead_code)]

pub mod mirror;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::StreamExt;
use keepnet_proto::agent::index::{
    AgentIndexStatus, IndexBatch, IndexCursor, IndexRequest, IndexResponse, IndexSettings,
    IndexSyncMode,
};
use keepnet_proto::agent::{
    AgentEvent, AgentMessage, AgentRequest, AgentResponse, Hello, HubMessage, RequestFrame,
    ResponseFrame, ResponseResult, Welcome,
};
use keepnet_proto::api::{ApiError, JoinRequest, JoinResponse};
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub const JOIN_TOKEN: &str = "kjt_test-token";

/// Awaits `fut`, panicking if it takes longer than `secs`: a stuck wait
/// fails the test with a message instead of hanging the run.
pub async fn within<T>(secs: u64, what: &str, fut: impl Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(v) => v,
        Err(_) => panic!("timed out after {secs}s waiting for {what}"),
    }
}

/// What the agent POSTed for one transfer.
#[derive(Debug)]
pub struct TransferResult {
    pub bytes: Vec<u8>,
    /// The body ended normally (no connection error).
    pub complete: bool,
    pub content_length: Option<u64>,
}

struct Transfer {
    tx: oneshot::Sender<TransferResult>,
    progress: Arc<AtomicU64>,
}

pub struct Shared {
    pub credential: Mutex<String>,
    conns_tx: mpsc::UnboundedSender<AgentConn>,
    transfers: Mutex<HashMap<String, Transfer>>,
    pub connect_attempts: AtomicUsize,
    /// Answer the next N connection attempts with HTTP 401.
    pub reject_next: AtomicUsize,
    pub seen_credentials: Mutex<Vec<String>>,
    /// Pause after each received body chunk, in milliseconds.
    pub chunk_delay_ms: AtomicU64,
    pub joins: Mutex<Vec<JoinRequest>>,
    pub node_name: Mutex<String>,
}

pub struct FakeHub {
    pub addr: SocketAddr,
    pub tls: bool,
    pub shared: Arc<Shared>,
    conns_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<AgentConn>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeHub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl FakeHub {
    pub async fn start() -> Self {
        Self::start_with(None).await
    }

    /// Serves HTTPS/WSS when given a TLS acceptor.
    pub async fn start_with(tls: Option<tokio_rustls::TlsAcceptor>) -> Self {
        let (conns_tx, conns_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            credential: Mutex::new("kac_node-1.secret-one".into()),
            conns_tx,
            transfers: Mutex::new(HashMap::new()),
            connect_attempts: AtomicUsize::new(0),
            reject_next: AtomicUsize::new(0),
            seen_credentials: Mutex::new(Vec::new()),
            chunk_delay_ms: AtomicU64::new(0),
            joins: Mutex::new(Vec::new()),
            node_name: Mutex::new("node-a".into()),
        });
        let app = router(shared.clone());
        let listener = within(
            30,
            "the fake hub to bind",
            tokio::net::TcpListener::bind("127.0.0.1:0"),
        )
        .await
        .unwrap();
        let addr = listener.local_addr().unwrap();
        let is_tls = tls.is_some();
        let server = tokio::spawn(async move {
            match tls {
                None => axum::serve(listener, app).await.unwrap(),
                Some(acceptor) => axum::serve(
                    TlsListener {
                        tcp: listener,
                        acceptor,
                    },
                    app,
                )
                .await
                .unwrap(),
            }
        });
        Self {
            addr,
            tls: is_tls,
            shared,
            conns_rx: tokio::sync::Mutex::new(conns_rx),
            server,
        }
    }

    pub fn url(&self) -> String {
        format!(
            "{}://{}",
            if self.tls { "https" } else { "http" },
            self.addr
        )
    }

    /// Waits for the next agent connection that finished its handshake (a
    /// minute is a hang: a slow machine needs seconds).
    pub async fn accept(&self) -> AgentConn {
        self.accept_within(Duration::from_secs(60))
            .await
            .expect("no agent connected in time")
    }

    /// The lock is taken inside the bound too, so a concurrent `accept`
    /// can't make this one wait past `d`.
    pub async fn accept_within(&self, d: Duration) -> Option<AgentConn> {
        tokio::time::timeout(d, async { self.conns_rx.lock().await.recv().await })
            .await
            .ok()
            .flatten()
    }

    pub fn set_credential(&self, c: &str) {
        *self.shared.credential.lock().unwrap() = c.to_string();
    }
}

fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/api/agent/v1/join", post(join))
        .route("/api/agent/v1/connect", get(connect))
        .route("/api/agent/v1/transfers/{id}", post(transfer))
        .with_state(shared)
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::to_string)
}

async fn join(State(st): State<Arc<Shared>>, axum::Json(req): axum::Json<JoinRequest>) -> Response {
    if req.token != JOIN_TOKEN {
        let body = ApiError::from(ErrorBody::new(
            ErrorCode::InvalidToken,
            "join token is unknown, used or expired",
        ));
        return (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
    }
    st.joins.lock().unwrap().push(req);
    let credential = st.credential.lock().unwrap().clone();
    axum::Json(JoinResponse {
        node_id: "node-1".into(),
        node_name: st.node_name.lock().unwrap().clone(),
        credential,
    })
    .into_response()
}

async fn connect(
    State(st): State<Arc<Shared>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    st.connect_attempts.fetch_add(1, Ordering::SeqCst);
    let presented = bearer(&headers).unwrap_or_default();
    st.seen_credentials.lock().unwrap().push(presented.clone());
    let reject = loop {
        let n = st.reject_next.load(Ordering::SeqCst);
        if n == 0 {
            break false;
        }
        if st
            .reject_next
            .compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            break true;
        }
    };
    if reject || presented != *st.credential.lock().unwrap() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| serve_socket(st, socket))
}

/// Commands from a test to the socket task.
pub enum ToAgent {
    Msg(HubMessage),
    Raw(String),
    Close(u16),
    Ping,
    /// Drop the TCP connection without a close frame.
    Drop,
}

async fn serve_socket(st: Arc<Shared>, mut socket: WebSocket) {
    let hello = loop {
        match socket.recv().await {
            Some(Ok(Message::Text(t))) => match serde_json::from_str::<AgentMessage>(&t) {
                Ok(AgentMessage::Hello(h)) => break h,
                _ => return,
            },
            Some(Ok(_)) => continue,
            _ => return,
        }
    };
    let welcome = HubMessage::Welcome(Welcome {
        protocol_version: hello.protocol_version,
        node_id: "node-1".into(),
        node_name: st.node_name.lock().unwrap().clone(),
    });
    if socket
        .send(Message::text(serde_json::to_string(&welcome).unwrap()))
        .await
        .is_err()
    {
        return;
    }

    let (to_tx, mut to_rx) = mpsc::unbounded_channel::<ToAgent>();
    let (from_tx, from_rx) = mpsc::unbounded_channel::<AgentMessage>();
    let pongs = Arc::new(AtomicUsize::new(0));
    let conn = AgentConn {
        hello,
        to_agent: to_tx,
        from_agent: from_rx,
        events: Vec::new(),
        status: None,
        statuses: Vec::new(),
        next_id: 1,
        shared: st.clone(),
        pongs: pongs.clone(),
        closed_by_agent: Arc::new(AtomicUsize::new(0)),
    };
    let closed = conn.closed_by_agent.clone();
    let _ = st.conns_tx.send(conn);

    loop {
        tokio::select! {
            cmd = to_rx.recv() => match cmd {
                None | Some(ToAgent::Drop) => return,
                Some(ToAgent::Msg(m)) => {
                    let _ = socket.send(Message::text(serde_json::to_string(&m).unwrap())).await;
                }
                Some(ToAgent::Raw(s)) => { let _ = socket.send(Message::text(s)).await; }
                Some(ToAgent::Ping) => { let _ = socket.send(Message::Ping(vec![1, 2, 3].into())).await; }
                Some(ToAgent::Close(code)) => {
                    let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: "test".into() }))).await;
                    // Wait for the agent's reply, then end.
                    let _ = tokio::time::timeout(Duration::from_secs(1), socket.recv()).await;
                    return;
                }
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(m) = serde_json::from_str::<AgentMessage>(&t) {
                        let _ = from_tx.send(m);
                    }
                }
                Some(Ok(Message::Pong(_))) => { pongs.fetch_add(1, Ordering::SeqCst); }
                Some(Ok(Message::Close(_))) => {
                    closed.fetch_add(1, Ordering::SeqCst);
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
                Some(Ok(_)) => {}
                _ => return,
            }
        }
    }
}

async fn transfer(
    State(st): State<Arc<Shared>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if bearer(&headers).as_deref() != Some(st.credential.lock().unwrap().as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(t) = st.transfers.lock().unwrap().remove(&id) else {
        return StatusCode::GONE.into_response();
    };
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    let mut complete = true;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(c) => {
                bytes.extend_from_slice(&c);
                t.progress.store(bytes.len() as u64, Ordering::SeqCst);
                let delay = st.chunk_delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
            }
            Err(_) => {
                complete = false;
                break;
            }
        }
    }
    let _ = t.tx.send(TransferResult {
        bytes,
        complete,
        content_length,
    });
    StatusCode::NO_CONTENT.into_response()
}

/// A connected agent, seen from the hub's side.
pub struct AgentConn {
    pub hello: Hello,
    pub to_agent: mpsc::UnboundedSender<ToAgent>,
    from_agent: mpsc::UnboundedReceiver<AgentMessage>,
    pub events: Vec<AgentMessage>,
    /// The latest `IndexStatus` seen, and every one in order.
    pub status: Option<AgentIndexStatus>,
    pub statuses: Vec<AgentIndexStatus>,
    next_id: u64,
    shared: Arc<Shared>,
    pub pongs: Arc<AtomicUsize>,
    pub closed_by_agent: Arc<AtomicUsize>,
}

pub struct ReadStarted {
    pub size: u64,
    pub length: u64,
    pub mtime_ms: Option<i64>,
}

/// A transfer the test expects the agent to POST.
pub struct PendingTransfer {
    pub rx: oneshot::Receiver<TransferResult>,
    pub progress: Arc<AtomicU64>,
}

impl PendingTransfer {
    pub async fn finish(self) -> TransferResult {
        tokio::time::timeout(Duration::from_secs(60), self.rx)
            .await
            .expect("the agent never uploaded")
            .expect("the transfer was dropped")
    }
}

impl AgentConn {
    pub fn send(&self, cmd: ToAgent) {
        let _ = self.to_agent.send(cmd);
    }

    pub fn next_request_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Sends a request and returns its id.
    pub fn start(&mut self, request: AgentRequest) -> u64 {
        let id = self.next_request_id();
        self.send(ToAgent::Msg(HubMessage::Request(RequestFrame {
            id,
            request,
        })));
        id
    }

    /// Next response frame (any id); events are stashed in `events`.
    pub async fn next_frame(&mut self) -> ResponseFrame {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(60), self.from_agent.recv())
                .await
                .expect("timed out waiting for the agent")
                .expect("the agent connection closed");
            match m {
                AgentMessage::Response(f) => return f,
                other => self.events.push(other),
            }
        }
    }

    pub async fn next_frame_within(&mut self, d: Duration) -> Option<ResponseFrame> {
        tokio::time::timeout(d, self.next_frame()).await.ok()
    }

    /// Next non-response message (events), waiting up to `d`.
    pub async fn next_event_within(&mut self, d: Duration) -> Option<AgentMessage> {
        let deadline = tokio::time::Instant::now() + d;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, self.from_agent.recv()).await {
                Ok(Some(AgentMessage::Response(_))) => continue,
                Ok(Some(m)) => return Some(m),
                _ => return None,
            }
        }
    }

    /// The next `places` event within `d` (other events are skipped), as
    /// `(home_path, start_path, places)`.
    pub async fn next_places_within(
        &mut self,
        d: Duration,
    ) -> Option<(Option<String>, Option<String>, Vec<keepnet_proto::Place>)> {
        let deadline = tokio::time::Instant::now() + d;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.next_event_within(left).await? {
                AgentMessage::Event(AgentEvent::Places {
                    home_path,
                    start_path,
                    places,
                }) => return Some((home_path, start_path, places)),
                _ => continue,
            }
        }
    }

    /// The next message of any kind: stashed events first, then the socket.
    async fn pump(&mut self, d: Duration) -> Option<AgentMessage> {
        if !self.events.is_empty() {
            return Some(self.events.remove(0));
        }
        tokio::time::timeout(d, self.from_agent.recv())
            .await
            .ok()
            .flatten()
    }

    /// The next index batch within `d`; status events are recorded on the way.
    pub async fn next_batch(&mut self, d: Duration) -> Option<IndexBatch> {
        let deadline = tokio::time::Instant::now() + d;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.pump(left).await? {
                AgentMessage::Event(AgentEvent::IndexBatch(b)) => return Some(b),
                AgentMessage::Event(AgentEvent::IndexStatus { status }) => {
                    self.status = Some(status.clone());
                    self.statuses.push(status);
                }
                _ => {}
            }
        }
    }

    pub fn ack(&self, seq: u64) {
        self.send(ToAgent::Msg(HubMessage::IndexAck { seq }));
    }

    /// Sends `Start` and returns the agent's epoch and chosen mode.
    pub async fn index_start(
        &mut self,
        settings: IndexSettings,
        cursor: Option<IndexCursor>,
    ) -> (String, IndexSyncMode) {
        let r = self
            .call(AgentRequest::Index(IndexRequest::Start {
                settings,
                cursor,
            }))
            .await
            .expect("start failed");
        match r {
            AgentResponse::Index(IndexResponse::Started { epoch, mode }) => (epoch, mode),
            other => panic!("unexpected start response: {other:?}"),
        }
    }

    pub async fn index_call(&mut self, request: IndexRequest) -> IndexResponse {
        match self
            .call(AgentRequest::Index(request))
            .await
            .expect("index request failed")
        {
            AgentResponse::Index(r) => r,
            other => panic!("unexpected response: {other:?}"),
        }
    }

    /// Applies batches (acknowledging each) until `done` is true or `within`
    /// passes. Returns whether `done` became true.
    pub async fn sync_until(
        &mut self,
        mirror: &mut mirror::Mirror,
        within: Duration,
        mut done: impl FnMut(&mirror::Mirror, Option<&AgentIndexStatus>) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            if done(mirror, self.status.as_ref()) {
                return true;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            let step = left.min(Duration::from_millis(200));
            if let Some(b) = self.next_batch(step).await {
                mirror.apply(&b);
                self.ack(b.seq);
            }
        }
    }

    /// The next `n` batches, not acknowledged, however long they take (a
    /// minute is a hang): for waiting on something that must happen.
    pub async fn batches_until(&mut self, n: usize) -> Vec<IndexBatch> {
        let mut out = Vec::new();
        while out.len() < n {
            match self.next_batch(Duration::from_secs(60)).await {
                Some(b) => out.push(b),
                None => panic!("only {} of {n} batches arrived: {out:?}", out.len()),
            }
        }
        out
    }

    /// Batches that arrive within `d`, not acknowledged.
    pub async fn batches_within(&mut self, d: Duration) -> Vec<IndexBatch> {
        let mut out = Vec::new();
        let deadline = tokio::time::Instant::now() + d;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.next_batch(left).await {
                Some(b) => out.push(b),
                None => return out,
            }
        }
    }

    /// Collects every frame of one request, in order.
    pub async fn collect(&mut self, id: u64) -> Vec<ResponseFrame> {
        let mut frames = Vec::new();
        loop {
            let f = self.next_frame().await;
            assert_eq!(f.id, id, "frame for another request");
            let last = !f.more;
            frames.push(f);
            if last {
                return frames;
            }
        }
    }

    /// A request with exactly one answer.
    pub async fn call(&mut self, request: AgentRequest) -> Result<AgentResponse, ErrorBody> {
        let id = self.start(request);
        let mut frames = self.collect(id).await;
        assert_eq!(frames.len(), 1, "expected a single response: {frames:?}");
        frames.remove(0).result.into()
    }

    /// `ListDir`: the entries of each chunk, plus each chunk's `more` flag.
    pub async fn list(&mut self, path: &str) -> Result<Vec<(bool, Vec<FileEntry>)>, ErrorBody> {
        let id = self.start(AgentRequest::ListDir { path: path.into() });
        let mut out = Vec::new();
        for f in self.collect(id).await {
            match f.result {
                ResponseResult::Ok(AgentResponse::DirChunk { entries }) => {
                    out.push((f.more, entries))
                }
                ResponseResult::Err(e) => return Err(e),
                other => panic!("unexpected list response: {other:?}"),
            }
        }
        Ok(out)
    }

    pub async fn list_all(&mut self, path: &str) -> Vec<FileEntry> {
        self.list(path)
            .await
            .unwrap()
            .into_iter()
            .flat_map(|(_, e)| e)
            .collect()
    }

    pub async fn stat(&mut self, path: &str) -> Result<FileEntry, ErrorBody> {
        match self.call(AgentRequest::Stat { path: path.into() }).await? {
            AgentResponse::Entry { entry } => Ok(entry),
            other => panic!("unexpected stat response: {other:?}"),
        }
    }

    pub async fn volumes(&mut self) -> Vec<keepnet_proto::Volume> {
        match self.call(AgentRequest::Volumes).await.unwrap() {
            AgentResponse::Volumes { volumes } => volumes,
            other => panic!("unexpected volumes response: {other:?}"),
        }
    }

    /// Registers a transfer and sends `ReadRange`; returns the request id and
    /// the pending upload. The caller reads the `ReadStarted` frame.
    pub fn start_read(
        &mut self,
        path: &str,
        offset: u64,
        length: Option<u64>,
    ) -> (u64, PendingTransfer) {
        let transfer_id = format!("t{}", rand_suffix());
        let (tx, rx) = oneshot::channel();
        let progress = Arc::new(AtomicU64::new(0));
        self.shared.transfers.lock().unwrap().insert(
            transfer_id.clone(),
            Transfer {
                tx,
                progress: progress.clone(),
            },
        );
        let id = self.start(AgentRequest::ReadRange {
            transfer_id,
            path: path.into(),
            offset,
            length,
        });
        (id, PendingTransfer { rx, progress })
    }

    /// Whole round trip: `ReadStarted`, then the uploaded bytes.
    pub async fn read_range(
        &mut self,
        path: &str,
        offset: u64,
        length: Option<u64>,
    ) -> Result<(ReadStarted, TransferResult), ErrorBody> {
        let (id, pending) = self.start_read(path, offset, length);
        let mut frames = self.collect(id).await;
        assert_eq!(frames.len(), 1);
        match Result::<AgentResponse, ErrorBody>::from(frames.remove(0).result)? {
            AgentResponse::ReadStarted {
                size,
                length,
                mtime_ms,
            } => Ok((
                ReadStarted {
                    size,
                    length,
                    mtime_ms,
                },
                pending.finish().await,
            )),
            other => panic!("unexpected read response: {other:?}"),
        }
    }
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::AtomicU64;
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// A config path inside a fresh temp dir.
pub struct Sandbox {
    pub dir: tempfile::TempDir,
}

impl Sandbox {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.path().join("cfg").join("agent.toml")
    }

    /// A data folder for files the agent will serve.
    pub fn data(&self) -> PathBuf {
        let p = self.dir.path().join("data");
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}

/// Accepts TLS connections for `axum::serve`; failed handshakes are skipped.
pub struct TlsListener {
    tcp: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.tcp.accept().await {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Ok(tls) = self.acceptor.accept(stream).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// A self-signed certificate for 127.0.0.1 and localhost: the acceptor for the
/// fake hub and the PEM the agent should trust.
pub fn self_signed() -> (tokio_rustls::TlsAcceptor, String) {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    let cert_der = certified.cert.der().clone();
    let key_der =
        rustls_pki_types::PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .unwrap();
    (
        tokio_rustls::TlsAcceptor::from(Arc::new(config)),
        certified.cert.pem(),
    )
}

/// A self-signed certificate covering exactly `names` (DNS names or IP
/// addresses): the acceptor for a fake hub and the PEM the agent should
/// trust. With `expired`, the certificate's validity ended years ago.
pub fn self_signed_for(names: &[&str], expired: bool) -> (tokio_rustls::TlsAcceptor, String) {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params =
        rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
            .unwrap();
    if expired {
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    }
    let cert = params.self_signed(&key).unwrap();
    let key_der = rustls_pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key_der)
        .unwrap();
    (
        tokio_rustls::TlsAcceptor::from(Arc::new(config)),
        cert.pem(),
    )
}
