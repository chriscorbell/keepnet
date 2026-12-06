//! Routes one request from the hub to its operation and sends the answers.

use crate::endpoint::HubEndpoints;
use crate::ops::{self, read};
use keepnet_proto::agent::{
    AgentMessage, AgentRequest, AgentResponse, ResponseFrame, ResponseResult,
};
use keepnet_proto::{ErrorBody, ErrorCode, FileEntry};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Everything a request handler needs, shared by all requests of a connection.
pub struct Ctx {
    pub http: reqwest::Client,
    pub endpoints: HubEndpoints,
    pub credential: String,
}

/// The writer's queue; handlers send finished frames here.
pub type Out = mpsc::Sender<Message>;

/// Encodes an agent message as a text frame.
pub fn frame(msg: &AgentMessage) -> Message {
    Message::text(serde_json::to_string(msg).expect("agent messages always serialize"))
}

async fn respond(out: &Out, id: u64, more: bool, result: Result<AgentResponse, ErrorBody>) -> bool {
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

/// Serves one request to completion. Runs as its own task; aborting the task
/// (on `Cancel`) stops everything it started, including an upload.
pub async fn handle(ctx: Arc<Ctx>, out: Out, id: u64, request: AgentRequest) {
    match request {
        AgentRequest::ListDir { path } => list_dir(&out, id, path).await,
        AgentRequest::Stat { path } => {
            let result = ops::fs::stat(path)
                .await
                .map(|entry| AgentResponse::Entry { entry });
            respond(&out, id, false, result).await;
        }
        AgentRequest::Volumes => {
            let volumes = ops::volumes::collect().await;
            respond(&out, id, false, Ok(AgentResponse::Volumes { volumes })).await;
        }
        AgentRequest::ReadRange {
            transfer_id,
            path,
            offset,
            length,
        } => read_range(&ctx, &out, id, transfer_id, path, offset, length).await,
    }
}

async fn list_dir(out: &Out, id: u64, path: String) {
    let (tx, mut rx) = mpsc::channel(2);
    let walk = ops::fs::list_dir(path, tx);
    let forward = async {
        // Hold one chunk back so the final one can be sent with `more: false`.
        let mut pending: Option<Vec<FileEntry>> = None;
        while let Some(item) = rx.recv().await {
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
    };
    tokio::join!(walk, forward);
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
