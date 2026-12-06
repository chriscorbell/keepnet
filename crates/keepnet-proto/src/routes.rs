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
/// `GET ?path=` -> `DetailsResponse` (the Details pane).
pub const NODE_DETAILS: &str = "/api/v1/nodes/{node}/details";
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
/// GET -> video or audio as HLS with fMP4 segments, made on demand (for
/// Safari and iOS, and any player with native seeking).
///
/// Without `part`: the media playlist (`application/vnd.apple.mpegurl`), its
/// segment URIs relative to the playlist's own URL. With
/// `?v=<size>-<mtime_ms>&p=<profile>&part=init` or `&part=<n>`: the init
/// segment or media segment `n` (`video/mp4`, `audio/mp4` for profile
/// `audio`), cached on the hub and served without asking the agent when
/// cached. `p` is `sw`, `vaapi`, `qsv` or `audio`. 409 `conflict` when the
/// file changed (`v` no longer matches) or the hardware profile isn't usable
/// any more: reload the playlist. 429 `rate_limited` when the hub is already
/// transcoding as much as it's allowed to.
pub const NODE_PREVIEW_HLS: &str = "/api/v1/nodes/{node}/preview/hls/{*path}";

// --- Index and search ------------------------------------------------------

/// GET `api::SearchQuery` as the query string -> `api::SearchResponse`.
pub const SEARCH: &str = "/api/v1/search";
/// GET `api::LargestFilesQuery` as the query string ->
/// `api::LargestFilesResponse`: the largest indexed files, for the Storage
/// page.
pub const STORAGE_LARGEST: &str = "/api/v1/storage/largest";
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

// --- File management (M4) ---------------------------------------------------
//
// Every one of these needs the node online with an agent that supports
// `fs.write` (503 `node_offline`, 501 `unsupported`), and every change is
// recorded in the audit log.

/// POST `api::MkdirRequest` -> `api::StatResponse`.
pub const NODE_MKDIR: &str = "/api/v1/nodes/{node}/mkdir";
/// POST `api::RenameEntryRequest` -> `api::StatResponse`.
pub const NODE_RENAME: &str = "/api/v1/nodes/{node}/rename";
/// POST `api::CopyMoveRequest` -> `api::BatchResponse`.
pub const NODE_COPY: &str = "/api/v1/nodes/{node}/copy";
/// POST `api::CopyMoveRequest` -> `api::BatchResponse`.
pub const NODE_MOVE: &str = "/api/v1/nodes/{node}/move";
/// POST `api::PathsRequest` -> `api::BatchResponse` (moves to the trash).
pub const NODE_TRASH: &str = "/api/v1/nodes/{node}/trash";
/// POST `api::PathsRequest` -> `api::BatchResponse` (deletes permanently).
pub const NODE_DELETE: &str = "/api/v1/nodes/{node}/delete";
/// POST `api::TrashIdsRequest` -> `api::BatchResponse`.
pub const NODE_TRASH_RESTORE: &str = "/api/v1/nodes/{node}/trash/restore";
/// POST `api::TrashIdsRequest` -> `api::BatchResponse` (deletes permanently).
pub const NODE_TRASH_PURGE: &str = "/api/v1/nodes/{node}/trash/purge";
/// POST -> `api::PurgeResponse` (deletes everything in the node's trash).
pub const NODE_TRASH_EMPTY: &str = "/api/v1/nodes/{node}/trash/empty";
/// GET -> `api::TrashList`: every node's trash.
pub const TRASH: &str = "/api/v1/trash";
/// PUT `?path=...` (`api::SaveTextQuery`), body = the file's new bytes ->
/// `api::StatResponse`. Quick text edits.
pub const NODE_TEXT: &str = "/api/v1/nodes/{node}/text";
/// POST `api::CreateUploadRequest` -> `api::CreateUploadResponse`.
pub const NODE_UPLOADS: &str = "/api/v1/nodes/{node}/uploads";
/// GET -> `api::UploadSession`; PUT `?offset=<n>`, body = bytes ->
/// `api::UploadSession`; DELETE -> 204 (cancels, removes the partial file).
pub const UPLOAD: &str = "/api/v1/uploads/{id}";
/// POST `api::FinishUploadRequest` -> `api::ItemResult`.
pub const UPLOAD_FINISH: &str = "/api/v1/uploads/{id}/finish";
/// GET -> `api::PinList`; POST `api::CreatePinRequest` -> `api::Pin`.
/// Pins are what the UI calls starred items (folders and files).
pub const PINS: &str = "/api/v1/pins";
/// DELETE -> 204.
pub const PIN: &str = "/api/v1/pins/{id}";
/// GET `?limit=<n>` -> `api::RecentList`; POST `api::RecordRecentRequest`
/// -> 204; DELETE -> 204 (clears the list).
pub const RECENT: &str = "/api/v1/recent";
/// GET -> `api::PrefsResponse`; PATCH `api::PrefsPatch` ->
/// `api::PrefsResponse`. The owner's preferences, kept on the hub so they
/// follow the user across devices and survive signing out.
pub const PREFS: &str = "/api/v1/prefs";
/// GET `api::AuditQuery` as the query string -> `api::AuditList`.
pub const AUDIT: &str = "/api/v1/audit";

// --- Transfers between nodes (M5) -------------------------------------------
//
// Jobs live on the hub (see `api::TransferJob`). Every mutation is recorded
// in the audit log. Poll `TRANSFERS` (about once a second while anything is
// active) for live progress.

/// GET -> `api::TransferList`; POST `api::CreateTransferRequest` ->
/// `api::TransferJob` (201).
pub const TRANSFERS: &str = "/api/v1/transfers";
/// POST -> 204. Forgets every finished job (a failed one is cancelled first,
/// which removes its partial data).
pub const TRANSFERS_CLEAR: &str = "/api/v1/transfers/clear";
/// GET -> `api::TransferJob`; DELETE -> 204 forgets a finished job (409
/// `conflict` while it is unfinished; a failed one is cancelled first).
pub const TRANSFER: &str = "/api/v1/transfers/{id}";
/// POST -> `api::TransferJob`. Stops the job and removes its partial data on
/// the destination (later, if the node is offline). Items already done stay.
pub const TRANSFER_CANCEL: &str = "/api/v1/transfers/{id}/cancel";
/// POST -> `api::TransferJob`. Stops the work in flight; what was confirmed
/// stays. 409 `conflict` for a finished job.
pub const TRANSFER_PAUSE: &str = "/api/v1/transfers/{id}/pause";
/// POST -> `api::TransferJob`. Continues a paused job from the last
/// confirmed byte.
pub const TRANSFER_RESUME: &str = "/api/v1/transfers/{id}/resume";
/// POST -> `api::TransferJob`. Runs the items of a failed or cancelled job
/// that aren't done again, from where they stopped.
pub const TRANSFER_RETRY: &str = "/api/v1/transfers/{id}/retry";
/// POST `api::ResolveTransferRequest` -> `api::TransferJob`.
pub const TRANSFER_RESOLVE: &str = "/api/v1/transfers/{id}/resolve";

/// POST `api::CreateJoinTokenRequest` -> `api::JoinTokenResponse`.
pub const ADMIN_JOIN_TOKENS: &str = "/api/v1/admin/join-tokens";
/// PATCH `api::RenameNodeRequest` -> `api::NodeSummary`; DELETE -> 204
/// (removes a revoked node).
pub const ADMIN_NODE: &str = "/api/v1/admin/nodes/{id}";
/// POST -> `api::NodeSummary`. Revokes the agent credential and disconnects.
pub const ADMIN_NODE_REVOKE: &str = "/api/v1/admin/nodes/{id}/revoke";
/// GET `?limit=<n>&before=<id>` -> `api::AuditList`.
pub const ADMIN_AUDIT: &str = "/api/v1/admin/audit";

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

/// GET, `Authorization: Bearer <agent credential>`: the bytes the hub holds
/// for an upload chunk or edit (`agent::write`), exactly the length the
/// request named. 410 if the hub no longer has them; 403 for another node's
/// transfer.
pub const AGENT_PULL: &str = "/api/agent/v1/pull/{transfer_id}";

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
