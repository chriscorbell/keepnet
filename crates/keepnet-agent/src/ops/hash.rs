//! The `hash` capability (M5): BLAKE3 of a file, the hashed source read of a
//! copy between nodes, and the tree walk a copy starts with. See
//! `keepnet_proto::agent::hash` for the protocol.
//!
//! Skeleton from the M5 contract; the agent builder fills it in.

use crate::dispatch::{Ctx, Out, respond};
use keepnet_proto::agent::hash::HashRequest;
use keepnet_proto::{ErrorBody, ErrorCode};

/// Serves one [`HashRequest`] to completion (progress frames, then the
/// result), like `ops::write::handle`.
pub async fn handle(ctx: &Ctx, out: &Out, id: u64, req: HashRequest) {
    let _ = (ctx, req);
    let err = ErrorBody::new(ErrorCode::Unsupported, "not implemented yet");
    respond(out, id, false, Err(err)).await;
}

/// Serves one `Tree` walk: `Tree` chunks with `more: true`, the last one
/// with `more: false`.
pub async fn tree(ctx: &Ctx, out: &Out, id: u64, path: String) {
    let _ = (ctx, path);
    let err = ErrorBody::new(ErrorCode::Unsupported, "not implemented yet");
    respond(out, id, false, Err(err)).await;
}
