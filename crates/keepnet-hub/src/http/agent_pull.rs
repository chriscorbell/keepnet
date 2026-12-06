//! `GET /api/agent/v1/pull/{transfer_id}`: an agent fetches the bytes the hub
//! holds for it (an upload chunk or a quick edit). Agent bearer auth; outside
//! the browser guard.

use crate::agents::pull::PullClaim;
use crate::auth::agent::authenticate;
use crate::error::ApiErr;
use crate::state::Shared;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use keepnet_proto::{ErrorCode, routes};

pub fn routes() -> Router<Shared> {
    Router::new().route(routes::AGENT_PULL, get(pull))
}

async fn pull(
    State(state): State<Shared>,
    Path(transfer_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let node = authenticate(&state, &headers).await?;
    let offered = match state.pulls.claim(&transfer_id, &node.id) {
        PullClaim::Granted(o) => o,
        PullClaim::Gone => return Ok(StatusCode::GONE.into_response()),
        PullClaim::WrongNode => {
            return Err(ApiErr::new(
                ErrorCode::Forbidden,
                "that transfer belongs to another node",
            ));
        }
    };
    let mut resp = Response::new(offered.body);
    resp.headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(offered.length));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}
