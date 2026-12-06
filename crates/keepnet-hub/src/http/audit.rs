//! `GET /api/v1/audit`: the audit log with filters.

use super::extract::ApiQuery;
use crate::audit;
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use keepnet_proto::api::{AuditList, AuditQuery};

pub fn routes() -> Router<Shared> {
    Router::new().route(keepnet_proto::routes::AUDIT, get(list))
}

async fn list(
    State(state): State<Shared>,
    ApiQuery(q): ApiQuery<AuditQuery>,
) -> ApiResult<Json<AuditList>> {
    if let Some(r) = q.result.as_deref().map(str::trim)
        && !matches!(r, "" | "ok" | "error")
    {
        return Err(ApiErr::invalid("result must be \"ok\" or \"error\""));
    }
    let mut q = q;
    if let Some(raw) = q.target.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let (node, path) = audit::parse_target(raw).map_err(ApiErr::invalid)?;
        q.target = Some(crate::fileops::location(&node, &path));
    }
    let entries = state.db.call(move |c| audit::list_filtered(c, &q)).await?;
    Ok(Json(AuditList { entries }))
}
