//! Receiving a copy from another node (M5): the `receive_*` write requests.
//! Builds the item in a hidden stage next to its target and renames it into
//! place once every file is verified. See `keepnet_proto::agent::write`.
//!
//! Skeleton from the M5 contract; the agent builder fills it in.

use super::upload::Puller;
use super::{Work, WriteCtx};
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::{ErrorBody, ErrorCode};
use std::sync::Arc;

/// Runs one `receive_*` request. The second value lists wire paths the
/// index should look at again (the finished item, created parents).
pub async fn run(
    ctx: &Arc<WriteCtx>,
    pull: &Puller<'_>,
    req: WriteRequest,
    work: &Work,
) -> (Result<WriteResponse, ErrorBody>, Vec<String>) {
    let _ = (ctx, pull, req, work);
    (
        Err(ErrorBody::new(
            ErrorCode::Unsupported,
            "not implemented yet",
        )),
        Vec::new(),
    )
}
