//! A fake agent: connects to the hub's WebSocket, speaks the real protocol
//! and serves files from a directory (wire path `/x` is `<root>/x`).

use super::{Hub, within};
use futures_util::{SinkExt, StreamExt};
use keepnet_proto::agent::index::{
    AgentIndexStatus, CAP_INDEX, DirStamp, IndexBatch, IndexChange, IndexCursor, IndexEntry,
    IndexRequest, IndexResponse, IndexSettings, IndexSyncMode,
};
use keepnet_proto::agent::write::WriteRequest;
use keepnet_proto::agent::{
    AgentEvent, AgentMessage, AgentRequest, AgentResponse, CAP_FS_READ, CAP_FS_WRITE, Hello,
    HubMessage, ResponseFrame, ResponseResult, Welcome,
};
use keepnet_proto::{EntryKind, ErrorBody, ErrorCode, FileEntry, Place, Volume, path, routes};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

#[derive(Clone)]
pub struct FakeOpts {
    /// Entries per `DirChunk` frame.
    pub chunk_size: usize,
    pub capabilities: Vec<String>,
    pub protocol_version: u32,
    /// When set, uploads go out in 32 KiB pieces with this pause between them.
    pub slow_ms: Option<u64>,
    pub volumes: Vec<Volume>,
    pub hostname: String,
    /// The `os` the agent announces (`linux`, `windows`, ...).
    pub os: String,
    /// Reads behave as if the file had shrunk to nothing after the stat.
    pub read_as_empty: bool,
    /// The initial answers to index requests (see [`FakeAgent::script`]).
    pub index: IndexScript,
    /// Pause before answering a write request (with `with_writes`).
    pub write_delay_ms: u64,
    /// The hello's `home_path`, `start_path` and `places` (an older agent
    /// sends none of them).
    pub home_path: Option<String>,
    pub start_path: Option<String>,
    pub places: Vec<Place>,
}

impl FakeOpts {
    /// Advertises `fs.write`. The fake only understands `Delete` (it answers
    /// `Ack` after `write_delay_ms`, changing nothing on disk) and records
    /// every request it finished in [`Shared::writes_done`]; a request the
    /// hub cancels mid-delay is never recorded.
    pub fn with_writes(mut self, delay_ms: u64) -> Self {
        self.capabilities.push(CAP_FS_WRITE.to_string());
        self.write_delay_ms = delay_ms;
        self
    }

    /// Advertises the `partials` capability: the fake answers a sweep with
    /// zero counts and records it in [`FakeAgent::requests`].
    pub fn with_partials(mut self) -> Self {
        self.capabilities
            .push(keepnet_proto::agent::CAP_PARTIALS.to_string());
        self
    }

    /// Advertises `fs.details`: the fake then answers `Details` with a made-up
    /// owner, a mode by kind and, for a folder, its real item count.
    pub fn with_details(mut self) -> Self {
        self.capabilities
            .push(keepnet_proto::agent::CAP_DETAILS.to_string());
        self
    }

    /// Advertises the `index` capability.
    pub fn with_index(mut self) -> Self {
        self.capabilities.push(CAP_INDEX.to_string());
        self
    }
}

impl Default for FakeOpts {
    fn default() -> Self {
        FakeOpts {
            chunk_size: 2000,
            capabilities: vec![CAP_FS_READ.to_string()],
            protocol_version: keepnet_proto::PROTOCOL_VERSION,
            slow_ms: None,
            volumes: vec![],
            hostname: "fake-host".into(),
            os: "linux".into(),
            read_as_empty: false,
            index: IndexScript::default(),
            write_delay_ms: 0,
            home_path: None,
            start_path: None,
            places: vec![],
        }
    }
}

/// How the fake agent answers index requests (change it at any time).
#[derive(Clone)]
pub struct IndexScript {
    pub mode: IndexSyncMode,
    pub epoch: String,
    /// The answer to `DirStamps`.
    pub stamps: Vec<DirStamp>,
    /// Stamps per `DirStamps` frame.
    pub stamps_chunk: usize,
    /// `Rescan` requests are recorded but never answered (an agent whose
    /// connection is about to drop).
    pub hold_rescans: bool,
}

impl Default for IndexScript {
    fn default() -> Self {
        IndexScript {
            mode: IndexSyncMode::Full,
            epoch: "epoch-1".into(),
            stamps: vec![],
            stamps_chunk: 2000,
            hold_rescans: false,
        }
    }
}

#[derive(Default)]
pub struct Shared {
    pub index: Mutex<IndexScript>,
    /// `seq` of every `IndexAck` the hub sent, in order.
    pub acks: Mutex<Vec<u64>>,
    pub requests: Mutex<Vec<AgentRequest>>,
    pub cancels: Mutex<Vec<u64>>,
    /// Write requests the fake finished (see [`FakeOpts::with_writes`]).
    pub writes_done: Mutex<Vec<WriteRequest>>,
    pub goodbyes: Mutex<Vec<ErrorBody>>,
    pub transfer_statuses: Mutex<Vec<u16>>,
}

pub struct Rejected {
    pub goodbye: Option<ErrorBody>,
    pub close_code: Option<u16>,
}

pub struct FakeAgent {
    pub welcome: Welcome,
    pub shared: Arc<Shared>,
    close_rx: watch::Receiver<Option<u16>>,
    out: mpsc::UnboundedSender<Message>,
    task: JoinHandle<()>,
}

pub fn volume(mount: &str) -> Volume {
    Volume {
        mount_point: mount.into(),
        label: mount.into(),
        fs_type: "ext4".into(),
        total_bytes: 1000,
        free_bytes: 400,
        used_bytes: 600,
        removable: false,
        read_only: false,
    }
}

impl FakeAgent {
    /// Connects and expects a successful handshake.
    pub async fn connect(hub: &Hub, credential: &str, root: &Path, opts: FakeOpts) -> FakeAgent {
        match FakeAgent::try_connect(hub, credential, root, opts).await {
            Ok(Ok(a)) => a,
            Ok(Err(_)) => panic!("hub rejected the agent"),
            Err(e) => panic!("websocket connect failed: {e}"),
        }
    }

    /// Outer error: the upgrade failed. Inner error: the hub said goodbye.
    pub async fn try_connect(
        hub: &Hub,
        credential: &str,
        root: &Path,
        opts: FakeOpts,
    ) -> Result<Result<FakeAgent, Rejected>, tokio_tungstenite::tungstenite::Error> {
        let mut req = hub.ws_url(routes::AGENT_CONNECT).into_client_request()?;
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {credential}").parse().unwrap(),
        );
        let (ws, _resp) = within(
            30,
            "the agent websocket to connect",
            tokio_tungstenite::connect_async(req),
        )
        .await?;
        let (mut sink, mut stream) = ws.split();

        let hello = AgentMessage::Hello(Hello {
            protocol_version: opts.protocol_version,
            agent_version: "0.0.0-fake".into(),
            os: opts.os.clone(),
            arch: "x86_64".into(),
            hostname: opts.hostname.clone(),
            capabilities: opts.capabilities.clone(),
            read_only_paths: vec![],
            home_path: opts.home_path.clone(),
            start_path: opts.start_path.clone(),
            places: opts.places.clone(),
        });
        within(
            30,
            "the agent hello to be sent",
            sink.send(Message::text(serde_json::to_string(&hello).unwrap())),
        )
        .await?;

        // Welcome, or goodbye + close.
        let mut goodbye = None;
        let welcome = loop {
            match within(30, "the hub's welcome", stream.next()).await {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<HubMessage>(&t).unwrap()
                {
                    HubMessage::Welcome(w) => break w,
                    HubMessage::Goodbye(g) => goodbye = Some(g),
                    other => panic!("unexpected first message {other:?}"),
                },
                Some(Ok(Message::Close(frame))) => {
                    return Ok(Err(Rejected {
                        goodbye,
                        close_code: frame.map(|f| u16::from(f.code)),
                    }));
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e),
                None => {
                    return Ok(Err(Rejected {
                        goodbye,
                        close_code: None,
                    }));
                }
            }
        };

        let shared = Arc::new(Shared {
            index: Mutex::new(opts.index.clone()),
            ..Shared::default()
        });
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let (close_tx, close_rx) = watch::channel(None);
        let credential = credential.to_string();
        let base = hub.base.clone();
        let root = root.to_path_buf();
        let sh = shared.clone();
        let out2 = out_tx.clone();
        let http = super::client();

        let task = tokio::spawn(async move {
            let mut inflight: HashMap<u64, JoinHandle<()>> = HashMap::new();
            loop {
                tokio::select! {
                    out = out_rx.recv() => match out {
                        Some(m) => {
                            if sink.send(m).await.is_err() { break; }
                        }
                        None => break,
                    },
                    msg = stream.next() => match msg {
                        Some(Ok(Message::Text(t))) => match serde_json::from_str::<HubMessage>(&t) {
                            Ok(HubMessage::Request(frame)) => {
                                sh.requests.lock().unwrap().push(frame.request.clone());
                                let ctx = Ctx {
                                    root: root.clone(),
                                    out: out2.clone(),
                                    opts: opts.clone(),
                                    http: http.clone(),
                                    base: base.clone(),
                                    credential: credential.clone(),
                                    shared: sh.clone(),
                                };
                                let id = frame.id;
                                inflight.insert(id, tokio::spawn(async move { ctx.handle(frame.id, frame.request).await }));
                            }
                            Ok(HubMessage::Cancel { id }) => {
                                sh.cancels.lock().unwrap().push(id);
                                if let Some(h) = inflight.remove(&id) {
                                    h.abort();
                                }
                            }
                            Ok(HubMessage::Goodbye(g)) => sh.goodbyes.lock().unwrap().push(g),
                            Ok(HubMessage::IndexAck { seq }) => sh.acks.lock().unwrap().push(seq),
                            Ok(HubMessage::Welcome(_)) | Err(_) => {}
                        },
                        Some(Ok(Message::Close(frame))) => {
                            let _ = close_tx.send(Some(frame.map(|f| u16::from(f.code)).unwrap_or(1005)));
                            break;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => break,
                    },
                }
            }
            for (_, h) in inflight {
                h.abort();
            }
            let _ = close_tx.send_if_modified(|v| {
                if v.is_none() {
                    *v = Some(0);
                    true
                } else {
                    false
                }
            });
        });

        Ok(Ok(FakeAgent {
            welcome,
            shared,
            close_rx,
            out: out_tx,
            task,
        }))
    }

    pub fn node_id(&self) -> &str {
        &self.welcome.node_id
    }

    /// Waits for the hub to close the socket; returns the close code (0 when
    /// the connection dropped without a close frame).
    pub async fn closed(&self, secs: u64) -> Option<u16> {
        let mut rx = self.close_rx.clone();
        tokio::time::timeout(Duration::from_secs(secs), async {
            loop {
                if let Some(code) = *rx.borrow_and_update() {
                    return code;
                }
                if rx.changed().await.is_err() {
                    return 0;
                }
            }
        })
        .await
        .ok()
    }

    /// Sends a volumes event to the hub.
    pub fn push_volumes(&self, volumes: Vec<Volume>) {
        let m = AgentMessage::Event(keepnet_proto::agent::AgentEvent::Volumes { volumes });
        let _ = self
            .out
            .send(Message::text(serde_json::to_string(&m).unwrap()));
    }

    /// Sends a places event to the hub: the node's places changed since the
    /// hello.
    pub fn push_places(
        &self,
        home_path: Option<&str>,
        start_path: Option<&str>,
        places: Vec<Place>,
    ) {
        let m = AgentMessage::Event(AgentEvent::Places {
            home_path: home_path.map(str::to_string),
            start_path: start_path.map(str::to_string),
            places,
        });
        let _ = self
            .out
            .send(Message::text(serde_json::to_string(&m).unwrap()));
    }

    /// Drops the connection abruptly (no close frame).
    pub fn kill(&self) {
        self.task.abort();
    }

    fn send_event(&self, event: AgentEvent) {
        let m = AgentMessage::Event(event);
        let _ = self
            .out
            .send(Message::text(serde_json::to_string(&m).unwrap()));
    }

    /// Sends an index change batch.
    pub fn push_batch(&self, epoch: &str, seq: u64, changes: Vec<IndexChange>) {
        self.send_event(AgentEvent::IndexBatch(IndexBatch {
            epoch: epoch.into(),
            seq,
            changes,
        }));
    }

    pub fn push_index_status(&self, status: AgentIndexStatus) {
        self.send_event(AgentEvent::IndexStatus { status });
    }

    /// Changes how index requests are answered.
    pub fn script(&self, f: impl FnOnce(&mut IndexScript)) {
        f(&mut self.shared.index.lock().unwrap());
    }

    pub fn acks(&self) -> Vec<u64> {
        self.shared.acks.lock().unwrap().clone()
    }

    /// Every index request the hub sent, in order.
    pub fn index_requests(&self) -> Vec<IndexRequest> {
        self.requests()
            .into_iter()
            .filter_map(|r| match r {
                AgentRequest::Index(i) => Some(i),
                _ => None,
            })
            .collect()
    }

    /// The `(settings, cursor)` of every `Start` the hub sent.
    pub fn starts(&self) -> Vec<(IndexSettings, Option<IndexCursor>)> {
        self.index_requests()
            .into_iter()
            .filter_map(|r| match r {
                IndexRequest::Start { settings, cursor } => Some((settings, cursor)),
                _ => None,
            })
            .collect()
    }

    /// Folders the hub asked to rescan, one group per `Rescan` request.
    pub fn rescans(&self) -> Vec<Vec<String>> {
        self.index_requests()
            .into_iter()
            .filter_map(|r| match r {
                IndexRequest::Rescan { dirs, .. } => Some(dirs),
                _ => None,
            })
            .collect()
    }

    pub fn requests(&self) -> Vec<AgentRequest> {
        self.shared.requests.lock().unwrap().clone()
    }

    /// Write requests the fake finished answering.
    pub fn writes_done(&self) -> Vec<WriteRequest> {
        self.shared.writes_done.lock().unwrap().clone()
    }

    /// The id lists of every partial-file sweep the hub asked for:
    /// `(live uploads, live receives)`, each sorted.
    pub fn sweeps(&self) -> Vec<(Vec<String>, Vec<String>)> {
        self.requests()
            .into_iter()
            .filter_map(|r| match r {
                AgentRequest::Partials(
                    keepnet_proto::agent::partials::PartialsRequest::Sweep {
                        mut live_uploads,
                        mut live_receives,
                    },
                ) => {
                    live_uploads.sort();
                    live_receives.sort();
                    Some((live_uploads, live_receives))
                }
                _ => None,
            })
            .collect()
    }

    pub fn read_requests(&self) -> usize {
        self.requests()
            .iter()
            .filter(|r| matches!(r, AgentRequest::ReadRange { .. }))
            .count()
    }

    pub fn close(&self) {
        let _ = self.out.send(Message::Close(Some(CloseFrame {
            code: 1000.into(),
            reason: "bye".into(),
        })));
    }
}

impl Drop for FakeAgent {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Ctx {
    root: PathBuf,
    out: mpsc::UnboundedSender<Message>,
    opts: FakeOpts,
    http: reqwest::Client,
    base: String,
    credential: String,
    shared: Arc<Shared>,
}

fn io_error(e: &std::io::Error) -> ErrorBody {
    let code = match e.kind() {
        std::io::ErrorKind::NotFound => ErrorCode::NotFound,
        std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        std::io::ErrorKind::NotADirectory => ErrorCode::NotADirectory,
        std::io::ErrorKind::IsADirectory => ErrorCode::IsADirectory,
        _ => ErrorCode::Io,
    };
    ErrorBody::new(code, e.to_string())
}

fn mtime_ms(md: &std::fs::Metadata) -> Option<i64> {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

impl Ctx {
    fn native(&self, wire: &str) -> PathBuf {
        self.root.join(wire.trim_start_matches('/'))
    }

    fn reply(&self, id: u64, more: bool, result: Result<AgentResponse, ErrorBody>) {
        let frame = ResponseFrame {
            id,
            more,
            result: ResponseResult::from(result),
        };
        let _ = self.out.send(Message::text(
            serde_json::to_string(&AgentMessage::Response(frame)).unwrap(),
        ));
    }

    fn entry(&self, wire: &str) -> Result<FileEntry, ErrorBody> {
        let native = self.native(wire);
        let link = std::fs::symlink_metadata(&native).map_err(|e| io_error(&e))?;
        let md = std::fs::metadata(&native).unwrap_or_else(|_| link.clone());
        let kind = if md.is_dir() {
            EntryKind::Dir
        } else if md.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        let name = path::file_name(wire).to_string();
        let mut e = FileEntry::new(name, wire, kind, if md.is_file() { md.len() } else { 0 });
        e.mtime_ms = mtime_ms(&md);
        e.is_symlink = link.file_type().is_symlink();
        Ok(e)
    }

    fn handle_index(&self, id: u64, req: IndexRequest) {
        let script = self.shared.index.lock().unwrap().clone();
        match req {
            IndexRequest::Start { .. } => self.reply(
                id,
                false,
                Ok(AgentResponse::Index(IndexResponse::Started {
                    epoch: script.epoch,
                    mode: script.mode,
                })),
            ),
            IndexRequest::DirStamps => {
                let chunks: Vec<Vec<DirStamp>> = if script.stamps.is_empty() {
                    vec![vec![]]
                } else {
                    script
                        .stamps
                        .chunks(script.stamps_chunk.max(1))
                        .map(<[_]>::to_vec)
                        .collect()
                };
                let last = chunks.len() - 1;
                for (i, stamps) in chunks.into_iter().enumerate() {
                    self.reply(
                        id,
                        i != last,
                        Ok(AgentResponse::Index(IndexResponse::DirStamps { stamps })),
                    );
                }
            }
            IndexRequest::Rescan { .. } if script.hold_rescans => {}
            IndexRequest::Settings { .. }
            | IndexRequest::Rescan { .. }
            | IndexRequest::FullRescan => {
                self.reply(id, false, Ok(AgentResponse::Index(IndexResponse::Ack)))
            }
        }
    }

    async fn handle(self, id: u64, req: AgentRequest) {
        match req {
            AgentRequest::Volumes => {
                self.reply(
                    id,
                    false,
                    Ok(AgentResponse::Volumes {
                        volumes: self.opts.volumes.clone(),
                    }),
                );
            }
            AgentRequest::Stat { path } => {
                self.reply(
                    id,
                    false,
                    self.entry(&path)
                        .map(|entry| AgentResponse::Entry { entry }),
                );
            }
            AgentRequest::Details { path } => {
                self.reply(
                    id,
                    false,
                    self.entry(&path).map(|entry| {
                        let dir = entry.kind == EntryKind::Dir;
                        let details = keepnet_proto::fs::EntryDetails {
                            created_ms: entry.mtime_ms,
                            owner: Some("alice".into()),
                            group: Some("staff".into()),
                            mode: Some(if dir { 0o755 } else { 0o644 }),
                            read_only: Some(false),
                            item_count: dir.then(|| {
                                std::fs::read_dir(self.native(&path))
                                    .map(|r| r.count() as u64)
                                    .unwrap_or(0)
                            }),
                            width: None,
                            height: None,
                        };
                        AgentResponse::Details { entry, details }
                    }),
                );
            }
            AgentRequest::ListDir { path } => {
                let native = self.native(&path);
                let read = match std::fs::read_dir(&native) {
                    Ok(r) => r,
                    Err(e) => return self.reply(id, false, Err(io_error(&e))),
                };
                let mut entries = Vec::new();
                for item in read.flatten() {
                    let wire = path::join(&path, &item.file_name().to_string_lossy());
                    if let Ok(e) = self.entry(&wire) {
                        entries.push(e);
                    }
                }
                if entries.is_empty() {
                    return self.reply(id, false, Ok(AgentResponse::DirChunk { entries }));
                }
                let chunks: Vec<_> = entries
                    .chunks(self.opts.chunk_size)
                    .map(<[_]>::to_vec)
                    .collect();
                let last = chunks.len() - 1;
                for (i, chunk) in chunks.into_iter().enumerate() {
                    self.reply(
                        id,
                        i != last,
                        Ok(AgentResponse::DirChunk { entries: chunk }),
                    );
                }
            }
            AgentRequest::Index(req) => self.handle_index(id, req),
            // Only `with_writes` agents advertise `fs.write` (the hub never
            // sends writes to others); real writes use the real agent (see
            // `common::agent`).
            AgentRequest::Write(w) => {
                tokio::time::sleep(Duration::from_millis(self.opts.write_delay_ms)).await;
                let result = match &w {
                    WriteRequest::Delete { .. } => Ok(AgentResponse::Write(
                        keepnet_proto::agent::write::WriteResponse::Ack,
                    )),
                    _ => Err(keepnet_proto::ErrorBody::new(
                        keepnet_proto::ErrorCode::Unsupported,
                        "the fake agent can't do that write",
                    )),
                };
                self.shared.writes_done.lock().unwrap().push(w);
                self.reply(id, false, result);
            }
            AgentRequest::ReadRange {
                transfer_id,
                path,
                offset,
                length,
            } => {
                self.read_range(id, transfer_id, path, offset, length).await;
            }
            AgentRequest::Partials(_) => self.reply(
                id,
                false,
                Ok(AgentResponse::Partials(
                    keepnet_proto::agent::partials::PartialsResponse::Swept {
                        removed_uploads: 0,
                        removed_receives: 0,
                        forgotten: 0,
                        kept: 0,
                    },
                )),
            ),
            // The fake agent never advertises `hash`.
            AgentRequest::Hash(_) | AgentRequest::Tree { .. } => self.reply(
                id,
                false,
                Err(ErrorBody::new(
                    ErrorCode::Unsupported,
                    "the fake agent can't hash",
                )),
            ),
        }
    }

    async fn read_range(
        &self,
        id: u64,
        transfer_id: String,
        wire: String,
        offset: u64,
        length: Option<u64>,
    ) {
        let native = self.native(&wire);
        if native.file_name().is_some_and(|n| n == "denied.bin") {
            return self.reply(
                id,
                false,
                Err(ErrorBody::new(
                    ErrorCode::PermissionDenied,
                    "permission denied",
                )),
            );
        }
        let md = match std::fs::metadata(&native) {
            Ok(m) => m,
            Err(e) => return self.reply(id, false, Err(io_error(&e))),
        };
        if md.is_dir() {
            return self.reply(
                id,
                false,
                Err(ErrorBody::new(ErrorCode::IsADirectory, "is a directory")),
            );
        }
        let size = if self.opts.read_as_empty { 0 } else { md.len() };
        if offset > size {
            return self.reply(
                id,
                false,
                Err(ErrorBody::new(
                    ErrorCode::RangeNotSatisfiable,
                    "offset past the end",
                )),
            );
        }
        let len = length.unwrap_or(u64::MAX).min(size - offset);
        let data = {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = match std::fs::File::open(&native) {
                Ok(f) => f,
                Err(e) => return self.reply(id, false, Err(io_error(&e))),
            };
            let _ = f.seek(SeekFrom::Start(offset));
            let mut buf = Vec::new();
            let _ = f.take(len).read_to_end(&mut buf);
            buf
        };
        self.reply(
            id,
            false,
            Ok(AgentResponse::ReadStarted {
                size,
                length: data.len() as u64,
                mtime_ms: mtime_ms(&md),
            }),
        );
        let url = format!(
            "{}{}",
            self.base,
            routes::fill(routes::AGENT_TRANSFER, &[("transfer_id", &transfer_id)])
        );
        let body = match self.opts.slow_ms {
            Some(ms) => {
                let pieces: Vec<Vec<u8>> = data.chunks(32 * 1024).map(<[u8]>::to_vec).collect();
                let stream =
                    futures_util::stream::unfold(pieces.into_iter(), move |mut it| async move {
                        let next = it.next()?;
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        Some((Ok::<_, std::io::Error>(bytes::Bytes::from(next)), it))
                    });
                reqwest::Body::wrap_stream(stream)
            }
            None => reqwest::Body::from(data),
        };
        let status = match self
            .http
            .post(url)
            .bearer_auth(&self.credential)
            .body(body)
            .send()
            .await
        {
            Ok(r) => r.status().as_u16(),
            Err(_) => 0,
        };
        self.shared.transfer_statuses.lock().unwrap().push(status);
    }
}

// --- Index test helpers ----------------------------------------------------

pub fn ifile(name: &str, size: u64) -> IndexEntry {
    IndexEntry {
        name: name.into(),
        kind: EntryKind::File,
        size,
        mtime_ms: Some(1_700_000_000_000),
        symlink: false,
        hidden: false,
    }
}

pub fn idir(name: &str) -> IndexEntry {
    IndexEntry {
        name: name.into(),
        kind: EntryKind::Dir,
        size: 0,
        mtime_ms: Some(1_700_000_000_000),
        symlink: false,
        hidden: false,
    }
}

/// A complete one-part listing of `dir` with folder mtime `mtime`.
pub fn ilisting(dir: &str, mtime: i64, entries: Vec<IndexEntry>) -> IndexChange {
    IndexChange::Listing {
        dir: dir.into(),
        dir_mtime_ms: Some(mtime),
        part: 0,
        last: true,
        entries,
    }
}

pub fn stamp(path: &str, mtime: Option<i64>) -> DirStamp {
    DirStamp {
        path: path.into(),
        mtime_ms: mtime,
    }
}
