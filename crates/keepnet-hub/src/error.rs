//! The hub's HTTP error type: an [`ErrorBody`] rendered as `api::ApiError`.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use keepnet_proto::api::ApiError;
use keepnet_proto::{ErrorBody, ErrorCode};

#[derive(Debug, Clone)]
pub struct ApiErr(pub ErrorBody);

pub type ApiResult<T> = Result<T, ApiErr>;

impl ApiErr {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ApiErr(ErrorBody::new(code, message))
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(ErrorCode::Unauthorized, "sign in required")
    }

    /// Logs the real cause and returns a generic 500.
    pub fn internal(cause: impl std::fmt::Display) -> Self {
        tracing::error!("internal error: {cause}");
        Self::new(ErrorCode::Internal, "internal error")
    }

    pub fn code(&self) -> ErrorCode {
        self.0.code
    }
}

impl std::fmt::Display for ApiErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl From<ErrorBody> for ApiErr {
    fn from(e: ErrorBody) -> Self {
        ApiErr(e)
    }
}

impl From<crate::db::DbError> for ApiErr {
    fn from(e: crate::db::DbError) -> Self {
        ApiErr::internal(e)
    }
}

impl From<rusqlite::Error> for ApiErr {
    fn from(e: rusqlite::Error) -> Self {
        ApiErr::internal(e)
    }
}

impl From<anyhow::Error> for ApiErr {
    fn from(e: anyhow::Error) -> Self {
        ApiErr::internal(format!("{e:#}"))
    }
}

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let retry_after = self.0.retry_after_ms;
        let mut resp = (status, Json(ApiError::from(self.0))).into_response();
        if let Some(ms) = retry_after
            && let Ok(v) = HeaderValue::from_str(&ms.div_ceil(1000).max(1).to_string())
        {
            resp.headers_mut().insert(header::RETRY_AFTER, v);
        }
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn renders_status_and_body() {
        let resp = ApiErr::new(ErrorCode::NodeOffline, "gone").into_response();
        assert_eq!(resp.status(), 503);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let parsed: ApiError = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed.error.code, ErrorCode::NodeOffline);

        let mut e = ApiErr::new(ErrorCode::RateLimited, "slow down");
        e.0.retry_after_ms = Some(1500);
        let resp = e.into_response();
        assert_eq!(resp.status(), 429);
        assert_eq!(resp.headers()[header::RETRY_AFTER], "2");
    }
}
