//! URL paths, header names and cookie names shared by the hub, agent and UI.
//!
//! Browser-facing API routes live under [`API_PREFIX`]; agent-facing routes
//! under [`AGENT_PREFIX`]. Path parameters are written `{name}`; `{*path}`
//! is a wire path without its leading `/`, each segment percent-encoded.

/// Prefix of the browser/CLI JSON API.
pub const API_PREFIX: &str = "/api/v1";
/// Prefix of agent-facing endpoints.
pub const AGENT_PREFIX: &str = "/api/agent/v1";

/// Header every mutating API request (POST, PUT, PATCH, DELETE) must carry,
/// with value [`CSRF_HEADER_VALUE`]. Browsers can't add custom headers to
/// cross-site requests without a CORS preflight the hub never grants.
pub const CSRF_HEADER: &str = "x-keepnet-csrf";
pub const CSRF_HEADER_VALUE: &str = "1";

/// Session cookie name. HttpOnly, SameSite=Strict, Secure unless the hub runs
/// in loopback dev mode.
pub const SESSION_COOKIE: &str = "keepnet_session";

// --- Browser API (all JSON unless noted) ---------------------------------

/// GET -> `api::SessionInfo` (works signed out).
pub const SESSION: &str = "/api/v1/session";
/// POST `api::SetupRequest` -> `api::SessionInfo` (first run only).
pub const SETUP: &str = "/api/v1/setup";
/// POST `api::LoginRequest` -> `api::SessionInfo`.
pub const LOGIN: &str = "/api/v1/login";
/// POST -> 204. Ends this session.
pub const LOGOUT: &str = "/api/v1/logout";
/// POST -> 204. Ends every session of the user.
pub const LOGOUT_ALL: &str = "/api/v1/logout-all";

/// GET -> `api::NodeList`.
pub const NODES: &str = "/api/v1/nodes";
/// GET `?path=<wire path>` -> `api::ListResponse`. While the node is
/// offline the listing comes from the index (`cached: true`); a folder the
/// index doesn't hold answers 503 `node_offline`.
pub const NODE_LIST: &str = "/api/v1/nodes/{node}/list";
/// GET `?path=<wire path>` -> `api::StatResponse`.
pub const NODE_STAT: &str = "/api/v1/nodes/{node}/stat";
/// GET -> file bytes, with Range support. `?download=1` sets
/// `Content-Disposition: attachment`; otherwise `inline`.
pub const NODE_RAW: &str = "/api/v1/nodes/{node}/raw/{*path}";
/// GET `?path=<p>&path=<p>...&name=<zip name>` -> a zip streamed on the fly.
/// Each `path` is a file or folder (folders are included recursively).
pub const NODE_ZIP: &str = "/api/v1/nodes/{node}/zip";

// --- Previews --------------------------------------------------------------

/// GET -> `api::PreviewCapabilities`: detected tools and what they enable.
pub const PREVIEW_CAPABILITIES: &str = "/api/v1/previews/capabilities";
/// GET `?path=<wire path>` -> `api::PreviewInfo` (stats the file; probes
/// video and audio with ffprobe).
pub const NODE_PREVIEW_INFO: &str = "/api/v1/nodes/{node}/preview/info";
/// GET `?v=<size>-<mtime_ms>` -> a thumbnail (`image/webp` or `image/jpeg`).
/// `v` is the listing's size and mtime: with it, a cached thumbnail is served
/// without asking the agent (so offline nodes keep their thumbnails), and the
/// response is cacheable for a year. 501 `unsupported` when the hub can't
/// thumbnail this type.
pub const NODE_THUMB: &str = "/api/v1/nodes/{node}/thumb/{*path}";
/// GET `?v=<size>-<mtime_ms>` -> the image converted to `image/webp` (HEIC,
/// RAW, TIFF, PSD), EXIF orientation applied. Cached on the hub.
pub const NODE_PREVIEW_IMAGE: &str = "/api/v1/nodes/{node}/preview/image/{*path}";
/// GET `?v=<size>-<mtime_ms>` -> an Office/OpenDocument file converted to
/// `application/pdf` by LibreOffice, with Range support. Cached on the hub.
pub const NODE_PREVIEW_PDF: &str = "/api/v1/nodes/{node}/preview/pdf/{*path}";
/// GET `?start=<seconds>` -> video or audio transcoded on the fly to
/// H.264/AAC fragmented MP4 (`video/mp4`, or `audio/mp4` for audio), starting
/// at `start`. Not seekable: seeking means a new request with a new `start`.
/// 429 `rate_limited` when the hub is already running its maximum number of
/// transcodes.
pub const NODE_PREVIEW_STREAM: &str = "/api/v1/nodes/{node}/preview/stream/{*path}";

// --- Index and search ------------------------------------------------------

/// GET `api::SearchQuery` as the query string -> `api::SearchResponse`.
pub const SEARCH: &str = "/api/v1/search";
/// GET -> `api::IndexStatusList`.
pub const INDEX_STATUS: &str = "/api/v1/index/status";
/// GET -> `api::IndexSettingsView`.
pub const INDEX_SETTINGS: &str = "/api/v1/index/settings";
/// PUT `api::UpdateIgnoreRequest` -> `api::IndexSettingsView`.
pub const INDEX_IGNORE: &str = "/api/v1/index/settings/ignore";
/// PUT `api::UpdateNetworkMountsRequest` -> `api::IndexSettingsView`.
/// `{id}` is the node id.
pub const INDEX_NODE_NETWORK_MOUNTS: &str = "/api/v1/index/nodes/{id}/network-mounts";
/// POST -> 204. Asks the node's agent for a full rescan (503 `node_offline`
/// when it isn't connected, 501 `unsupported` for agents without `index`).
pub const INDEX_NODE_RESCAN: &str = "/api/v1/index/nodes/{id}/rescan";

/// POST `api::CreateJoinTokenRequest` -> `api::JoinTokenResponse`.
pub const ADMIN_JOIN_TOKENS: &str = "/api/v1/admin/join-tokens";
/// PATCH `api::RenameNodeRequest` -> `api::NodeSummary`; DELETE -> 204
/// (removes a revoked node).
pub const ADMIN_NODE: &str = "/api/v1/admin/nodes/{id}";
/// POST -> `api::NodeSummary`. Revokes the agent credential and disconnects.
pub const ADMIN_NODE_REVOKE: &str = "/api/v1/admin/nodes/{id}/revoke";
/// GET `?limit=<n>&before=<id>` -> `api::AuditList`.
pub const ADMIN_AUDIT: &str = "/api/v1/admin/audit";

/// Dev mode only (`dev_mode = true` in the hub config): POST
/// `multipart/form-data` made of repeated pairs: a text field `path` holding
/// the file's relative path (e.g. `photos/2024/a.jpg`), then a file field
/// `file` with its bytes -> `api::UploadProbeResponse`. Proves dropped folders
/// keep their structure; nothing is written to disk. 404 when not in dev mode.
pub const DEV_UPLOAD_PROBE: &str = "/api/v1/dev/upload-probe";

// --- Agent endpoints ------------------------------------------------------

/// POST `api::JoinRequest` -> `api::JoinResponse`. Unauthenticated; the join
/// token is the credential.
pub const AGENT_JOIN: &str = "/api/agent/v1/join";
/// GET, WebSocket upgrade, `Authorization: Bearer <agent credential>`.
/// Carries `agent::AgentMessage` / `agent::HubMessage` JSON text frames.
pub const AGENT_CONNECT: &str = "/api/agent/v1/connect";
/// POST, `Authorization: Bearer <agent credential>`, body = raw file bytes
/// for the transfer the hub asked for. 204 when the hub consumed it all; 410
/// if the hub no longer wants it.
pub const AGENT_TRANSFER: &str = "/api/agent/v1/transfers/{transfer_id}";

/// Fills `{name}` placeholders in a route template. `{*path}` takes the value
/// as-is (callers percent-encode segments).
pub fn fill(template: &str, params: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in params {
        out = out.replace(&format!("{{{k}}}"), v);
        out = out.replace(&format!("{{*{k}}}"), v);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn fill_templates() {
        assert_eq!(
            super::fill(super::AGENT_TRANSFER, &[("transfer_id", "abc")]),
            "/api/agent/v1/transfers/abc"
        );
        assert_eq!(
            super::fill(super::NODE_RAW, &[("node", "node-a"), ("path", "C:/x.txt")]),
            "/api/v1/nodes/node-a/raw/C:/x.txt"
        );
    }
}
