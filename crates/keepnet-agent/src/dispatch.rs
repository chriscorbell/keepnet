//! Routes one request from the hub to its operation and sends the answers.

use crate::endpoint::HubEndpoints;
use crate::index::IndexSession;
use crate::ops::{self, read};
use keepnet_proto::agent::index::{
    DIR_STAMPS_KEEPALIVE_SECS, DirStamp, IndexRequest, IndexResponse, RESCAN_MAX_DIRS,
};
use keepnet_proto::agent::{
    AgentMessage, AgentRequest, AgentResponse, ResponseFrame, ResponseResult,
};
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// How long `Stat`, `Volumes` and a silent stretch of a `ListDir` may take
/// before the request fails with `Timeout`. A dead network mount blocks
/// `stat`/`readdir`/`statvfs` forever; this keeps the request from hanging with
/// it. (The blocked thread itself can't be interrupted: it stays on the
/// blocking pool until the OS gives up.)
pub const OP_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs `fut`, failing with a `Timeout` error after `limit`.
pub async fn with_timeout<T>(
    limit: Duration,
    what: &str,
    fut: impl Future<Output = Result<T, ErrorBody>>,
) -> Result<T, ErrorBody> {
    tokio::time::timeout(limit, fut)
        .await
        .unwrap_or_else(|_| Err(timeout_error(limit, what)))
}

fn timeout_error(limit: Duration, what: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Timeout,
        format!(
            "{what} didn't answer within {}s (an unresponsive network drive?)",
            limit.as_secs().max(1)
        ),
    )
}

/// Everything a request handler needs, shared by all requests of a connection.
pub struct Ctx {
    pub http: reqwest::Client,
    pub endpoints: HubEndpoints,
    pub credential: String,
    /// This connection's handle on the process-wide indexer.
    pub index: IndexSession,
    /// Read-only paths, trash settings and upload locks for `fs.write`.
    pub write: Arc<ops::write::WriteCtx>,
}

/// The writer's queue; handlers send finished frames here.
pub type Out = mpsc::Sender<Message>;

/// Encodes an agent message as a text frame.
pub fn frame(msg: &AgentMessage) -> Message {
    Message::text(serde_json::to_string(msg).expect("agent messages always serialize"))
}

pub(crate) async fn respond(
    out: &Out,
    id: u64,
    more: bool,
    result: Result<AgentResponse, ErrorBody>,
) -> bool {
    let msg = AgentMessage::Response(ResponseFrame {
        id,
        more,
        result: ResponseResult::from(result),
    });
    out.send(frame(&msg)).await.is_ok()
}

/// Answers a request the agent can't decode (an operation from a newer hub).
pub async fn respond_unsupported(out: Out, id: u64) {
    let err = ErrorBody::new(
        ErrorCode::Unsupported,
        "this agent doesn't support that operation",
    );
    respond(&out, id, false, Err(err)).await;
}

/// Answers a request the agent refuses (for example a reused id).
pub async fn respond_error(out: Out, id: u64, err: ErrorBody) {
    respond(&out, id, false, Err(err)).await;
}

/// Serves one request to completion. Runs as its own task; aborting the task
/// (on `Cancel`) stops everything it started, including an upload.
pub async fn handle(ctx: Arc<Ctx>, out: Out, id: u64, request: AgentRequest) {
    match request {
        AgentRequest::ListDir { path } => list_dir(&out, id, path).await,
        AgentRequest::Stat { path } => {
            let what = format!("looking up {path}");
            let result = with_timeout(OP_TIMEOUT, &what, ops::fs::stat(path))
                .await
                .map(|entry| AgentResponse::Entry { entry });
            respond(&out, id, false, result).await;
        }
        AgentRequest::Volumes => {
            let result = with_timeout(OP_TIMEOUT, "listing the volumes", async {
                Ok(ops::volumes::collect().await)
            })
            .await
            .map(|volumes| AgentResponse::Volumes { volumes });
            respond(&out, id, false, result).await;
        }
        AgentRequest::ReadRange {
            transfer_id,
            path,
            offset,
            length,
        } => read_range(&ctx, &out, id, transfer_id, path, offset, length).await,
        AgentRequest::Index(request) => index_request(&ctx, &out, id, request).await,
        AgentRequest::Write(request) => ops::write::handle(&ctx, &out, id, request).await,
        AgentRequest::Hash(request) => ops::hash::handle(&ctx, &out, id, request).await,
        AgentRequest::Tree { path } => ops::hash::tree(&ctx, &out, id, path).await,
        AgentRequest::Partials(request) => {
            ops::write::partials::handle(&ctx, &out, id, request).await
        }
        AgentRequest::Details { path } => {
            let what = format!("looking up {path}");
            let result = with_timeout(OP_TIMEOUT, &what, ops::details::details(path))
                .await
                .map(|(entry, details)| AgentResponse::Details { entry, details });
            respond(&out, id, false, result).await;
        }
    }
}

/// Serves one `index` request (see [`crate::index`]).
async fn index_request(ctx: &Ctx, out: &Out, id: u64, request: IndexRequest) {
    match request {
        IndexRequest::Start { settings, cursor } => {
            let result = ctx.index.start(settings, cursor).await;
            let started = result.is_ok();
            respond(out, id, false, result.map(AgentResponse::Index)).await;
            if started {
                // The answer is queued first, so the hub sees `Started`
                // before the first batch.
                ctx.index.open_stream();
            }
        }
        IndexRequest::Settings { settings } => {
            let result = ctx
                .index
                .settings(settings)
                .await
                .map(|()| AgentResponse::Index(IndexResponse::Ack));
            respond(out, id, false, result).await;
        }
        IndexRequest::FullRescan => {
            let result = ctx
                .index
                .full_rescan()
                .await
                .map(|()| AgentResponse::Index(IndexResponse::Ack));
            respond(out, id, false, result).await;
        }
        IndexRequest::Rescan { dirs, recursive } => {
            let result = match validate_dirs(&dirs) {
                Ok(dirs) => ctx
                    .index
                    .rescan(dirs, recursive)
                    .await
                    .map(|()| AgentResponse::Index(IndexResponse::Ack)),
                Err(e) => Err(e),
            };
            respond(out, id, false, result).await;
        }
        IndexRequest::DirStamps => {
            let (rx, done) = ctx.index.dir_stamps();
            let keepalive = Duration::from_secs(DIR_STAMPS_KEEPALIVE_SECS / 2);
            if forward_stamps(out, id, rx, keepalive).await {
                ctx.index.stamps_delivered(&done);
            }
        }
    }
}

/// The hub isn't trusted: every folder must be a clean absolute wire path.
fn validate_dirs(dirs: &[String]) -> Result<Vec<String>, ErrorBody> {
    if dirs.len() > RESCAN_MAX_DIRS {
        return Err(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!("at most {RESCAN_MAX_DIRS} folders per rescan"),
        ));
    }
    dirs.iter()
        .map(|d| crate::paths::resolve_current(d).map(|t| t.wire().to_string()))
        .collect()
}

/// Sends the stamp chunks arriving on `rx` as `DirStamps` responses (`more`
/// on all but the last). While the walk is silent for `keepalive`, an empty
/// chunk goes out so the hub's per-frame timeout doesn't fire. True when the
/// final chunk went out.
async fn forward_stamps(
    out: &Out,
    id: u64,
    mut rx: mpsc::Receiver<Vec<DirStamp>>,
    keepalive: Duration,
) -> bool {
    let chunk = |stamps| Ok(AgentResponse::Index(IndexResponse::DirStamps { stamps }));
    // Hold one chunk back so the final one can carry `more: false`.
    let mut pending: Option<Vec<DirStamp>> = None;
    loop {
        match tokio::time::timeout(keepalive, rx.recv()).await {
            Ok(Some(c)) => {
                if let Some(prev) = pending.replace(c)
                    && !respond(out, id, true, chunk(prev)).await
                {
                    return false;
                }
            }
            Ok(None) => break,
            Err(_) => {
                let c = pending.take().unwrap_or_default();
                if !respond(out, id, true, chunk(c)).await {
                    return false;
                }
            }
        }
    }
    respond(out, id, false, chunk(pending.unwrap_or_default())).await
}

async fn list_dir(out: &Out, id: u64, path: String) {
    let what = format!("listing {path}");
    let (tx, rx) = mpsc::channel(2);
    let walk = ops::fs::list_dir(path, tx);
    let forward = forward_listing(out, id, rx, OP_TIMEOUT, &what);
    // `walk` ends when the blocking listing returns, which may never happen on
    // a dead mount: finish when the forwarder does, and drop (detach) the walk.
    let walk = async {
        walk.await;
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = forward => {}
        () = walk => {}
    }
}

/// Sends the chunks arriving on `rx` as `DirChunk` responses, the last one with
/// `more: false`. Fails with `Timeout` when no chunk arrives for `idle`; a long
/// listing that keeps producing chunks is never cut off.
async fn forward_listing(
    out: &Out,
    id: u64,
    mut rx: mpsc::Receiver<Result<Vec<FileEntry>, ErrorBody>>,
    idle: Duration,
    what: &str,
) {
    // Hold one chunk back so the final one can be sent with `more: false`.
    let mut pending: Option<Vec<FileEntry>> = None;
    loop {
        let item = match tokio::time::timeout(idle, rx.recv()).await {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                respond(out, id, false, Err(timeout_error(idle, what))).await;
                return;
            }
        };
        match item {
            Ok(chunk) => {
                if let Some(prev) = pending.replace(chunk) {
                    let r = Ok(AgentResponse::DirChunk { entries: prev });
                    if !respond(out, id, true, r).await {
                        return;
                    }
                }
            }
            Err(e) => {
                respond(out, id, false, Err(e)).await;
                return;
            }
        }
    }
    let entries = pending.unwrap_or_default();
    respond(out, id, false, Ok(AgentResponse::DirChunk { entries })).await;
}

async fn read_range(
    ctx: &Ctx,
    out: &Out,
    id: u64,
    transfer_id: String,
    path: String,
    offset: u64,
    length: Option<u64>,
) {
    if transfer_id.is_empty() {
        let err = ErrorBody::new(ErrorCode::InvalidRequest, "missing transfer id");
        respond(out, id, false, Err(err)).await;
        return;
    }
    let range = match read::open_range(&path, offset, length).await {
        Ok(r) => r,
        Err(e) => {
            respond(out, id, false, Err(e)).await;
            return;
        }
    };
    let started = AgentResponse::ReadStarted {
        size: range.size,
        length: range.length,
        mtime_ms: range.mtime_ms,
    };
    if !respond(out, id, false, Ok(started)).await {
        return;
    }
    let wire = range.wire.clone();
    let url = ctx.endpoints.transfer_url(&transfer_id);
    // From here on the hub already has its answer; upload problems are the
    // hub's to notice (it sees a short or missing body).
    match read::upload(&ctx.http, url, &ctx.credential, range).await {
        Ok(read::UploadOutcome::Done) => tracing::debug!("sent {wire} (transfer {transfer_id})"),
        Ok(read::UploadOutcome::Abandoned) => {
            tracing::debug!("the hub dropped transfer {transfer_id} ({wire})");
        }
        Err(e) => tracing::warn!("uploading {wire} (transfer {transfer_id}) failed: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::EntryKind;

    #[tokio::test]
    async fn with_timeout_reports_a_timeout_error() {
        let err = with_timeout(
            Duration::from_millis(20),
            "looking up /srv/data",
            std::future::pending::<Result<(), ErrorBody>>(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
        assert!(err.message.contains("/srv/data"), "{}", err.message);
        let ok = with_timeout(Duration::from_secs(5), "x", async { Ok(7) }).await;
        assert_eq!(ok.unwrap(), 7);
    }

    fn decode(msg: Message) -> ResponseFrame {
        let Message::Text(text) = msg else {
            panic!("not a text frame")
        };
        match serde_json::from_str::<AgentMessage>(&text).unwrap() {
            AgentMessage::Response(r) => r,
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn dir_stamps_stream_with_keepalives_and_a_final_chunk() {
        use keepnet_proto::agent::index::DirStamp;
        fn stamps_of(r: &ResponseFrame) -> Vec<String> {
            match &r.result {
                ResponseResult::Ok(AgentResponse::Index(IndexResponse::DirStamps { stamps })) => {
                    stamps.iter().map(|s| s.path.clone()).collect()
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let stamp = |p: &str| DirStamp {
            path: p.into(),
            mtime_ms: Some(1),
        };
        let (out, mut out_rx) = mpsc::channel(16);
        let (tx, rx) = mpsc::channel(2);
        let producer = tokio::spawn(async move {
            tx.send(vec![stamp("/a")]).await.unwrap();
            // A silent stretch much longer than the keepalive period.
            tokio::time::sleep(Duration::from_millis(150)).await;
            tx.send(vec![stamp("/b")]).await.unwrap();
        });
        forward_stamps(&out, 9, rx, Duration::from_millis(30)).await;
        producer.await.unwrap();
        let mut frames = Vec::new();
        while let Ok(m) = out_rx.try_recv() {
            frames.push(decode(m));
        }
        assert!(frames.len() >= 3, "{} frames", frames.len());
        assert!(frames.iter().all(|f| f.id == 9));
        // Only the last frame ends the stream, and it carries the last stamp.
        assert!(frames[..frames.len() - 1].iter().all(|f| f.more));
        let last = frames.last().unwrap();
        assert!(!last.more);
        assert_eq!(stamps_of(last), ["/b"]);
        // Nothing is lost or repeated, and the silence produced empty chunks.
        let all: Vec<String> = frames.iter().flat_map(stamps_of).collect();
        assert_eq!(all, ["/a", "/b"]);
        assert!(frames.iter().any(|f| stamps_of(f).is_empty() && f.more));

        // No stamps at all is one empty, final chunk.
        let (tx, rx) = mpsc::channel(2);
        drop(tx);
        forward_stamps(&out, 10, rx, Duration::from_millis(30)).await;
        let f = decode(out_rx.recv().await.unwrap());
        assert!(!f.more && stamps_of(&f).is_empty());
    }

    #[tokio::test]
    async fn stamps_report_whether_every_chunk_was_delivered() {
        let stamp = |p: &str| DirStamp {
            path: p.into(),
            mtime_ms: Some(1),
        };
        // The connection is gone before the last chunk can be sent.
        let (out, out_rx) = mpsc::channel(16);
        drop(out_rx);
        let (tx, rx) = mpsc::channel(2);
        tx.send(vec![stamp("/a")]).await.unwrap();
        drop(tx);
        assert!(!forward_stamps(&out, 1, rx, Duration::from_millis(30)).await);
        // All of it went out.
        let (out, mut out_rx) = mpsc::channel(16);
        let (tx, rx) = mpsc::channel(2);
        tx.send(vec![stamp("/a")]).await.unwrap();
        tx.send(vec![stamp("/b")]).await.unwrap();
        drop(tx);
        assert!(forward_stamps(&out, 2, rx, Duration::from_millis(30)).await);
        assert!(out_rx.recv().await.is_some());
    }

    #[test]
    fn rescan_folders_from_the_hub_are_validated() {
        // On Windows a wire path starts with a drive.
        let drive = if cfg!(windows) { "/C:" } else { "" };
        let ok = validate_dirs(&[format!("{drive}/srv//data/"), format!("{drive}/a")]).unwrap();
        assert_eq!(ok, [format!("{drive}/srv/data"), format!("{drive}/a")]);
        for bad in ["relative", "/a/../b", "/a\0b"] {
            let e = validate_dirs(&[bad.into()]).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidRequest, "{bad:?}");
        }
        let many: Vec<String> = (0..=RESCAN_MAX_DIRS)
            .map(|i| format!("{drive}/d{i}"))
            .collect();
        assert_eq!(
            validate_dirs(&many).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    #[tokio::test]
    async fn a_silent_listing_times_out_but_a_slow_one_does_not() {
        // Silent: the sender stays alive and never sends (a hung readdir).
        let (out, mut out_rx) = mpsc::channel(8);
        let (tx, rx) = mpsc::channel(2);
        forward_listing(&out, 4, rx, Duration::from_millis(30), "listing /mnt/nfs").await;
        let r = decode(out_rx.recv().await.unwrap());
        assert_eq!((r.id, r.more), (4, false));
        match r.result {
            ResponseResult::Err(error) => assert_eq!(error.code, ErrorCode::Timeout),
            other => panic!("expected a timeout, got {other:?}"),
        }
        drop(tx);

        // Slow but steady: each chunk arrives within the idle limit.
        let (tx, rx) = mpsc::channel(2);
        let producer = tokio::spawn(async move {
            for i in 0..3 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let e = FileEntry::new(format!("f{i}"), format!("/f{i}"), EntryKind::File, 1);
                tx.send(Ok(vec![e])).await.unwrap();
            }
        });
        forward_listing(&out, 5, rx, Duration::from_millis(200), "listing /x").await;
        producer.await.unwrap();
        let mut more = Vec::new();
        while let Ok(m) = out_rx.try_recv() {
            more.push(decode(m).more);
        }
        assert_eq!(more, [true, true, false]);
    }
}
