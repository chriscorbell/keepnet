//! Copy and move within the node (owner: A2).

use super::{Work, WriteCtx};
use keepnet_proto::ErrorBody;
use keepnet_proto::agent::write::{TransferOp, WriteResponse};
use keepnet_proto::api::ConflictMode;

/// Copies or moves `source` into `dest_dir` (blocking). Answers
/// `Done { entry }`, `Conflict { existing }` or `Skipped { existing }`.
pub fn transfer(
    ctx: &WriteCtx,
    op: TransferOp,
    source: &str,
    dest_dir: &str,
    mode: ConflictMode,
    work: &Work,
) -> Result<WriteResponse, ErrorBody> {
    let _ = (ctx, op, source, dest_dir, mode, work);
    todo!("A2")
}
