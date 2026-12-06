//! Dev-only helpers (`dev_mode = true`).

use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use axum::extract::{DefaultBodyLimit, Multipart};
use axum::routing::post;
use axum::{Json, Router};
use keepnet_proto::api::{UploadProbeFile, UploadProbeResponse};
use keepnet_proto::routes;

use crate::auth::AuthUser;

pub fn routes() -> Router<Shared> {
    Router::new().route(
        routes::DEV_UPLOAD_PROBE,
        post(upload_probe).layer(DefaultBodyLimit::disable()),
    )
}

/// Reads and discards a multipart upload made of `path` + `file` pairs and
/// reports what arrived, in order. Proves dropped folders keep their
/// structure; nothing touches the disk.
async fn upload_probe(
    AuthUser(_user): AuthUser,
    mut multipart: Multipart,
) -> ApiResult<Json<UploadProbeResponse>> {
    let mut files = Vec::new();
    let mut pending_path: Option<String> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiErr::invalid(e.to_string()))?
    {
        match field.name() {
            Some("path") => {
                pending_path = Some(
                    field
                        .text()
                        .await
                        .map_err(|e| ApiErr::invalid(e.to_string()))?,
                );
            }
            Some("file") => {
                let fallback = field.file_name().map(str::to_string);
                let mut size = 0u64;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|e| ApiErr::invalid(e.to_string()))?
                {
                    size += chunk.len() as u64;
                }
                let relative_path = pending_path
                    .take()
                    .or(fallback)
                    .ok_or_else(|| ApiErr::invalid("a file field arrived without a path field"))?;
                files.push(UploadProbeFile {
                    relative_path,
                    size,
                });
            }
            _ => {}
        }
    }
    Ok(Json(UploadProbeResponse { files }))
}
