// Generated from crates/keepnet-proto. Do not edit by hand.
// Regenerate: KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings

export type ErrorCode = "invalid_request" | "unauthorized" | "forbidden" | "csrf_required" | "rate_limited" | "setup_required" | "already_set_up" | "invalid_token" | "node_not_found" | "node_offline" | "not_found" | "permission_denied" | "not_a_directory" | "is_a_directory" | "conflict" | "read_only_path" | "no_space" | "range_not_satisfiable" | "unsupported" | "timeout" | "cancelled" | "io" | "internal";

export type ErrorBody = { code: ErrorCode, message: string, 
/**
 * For [`ErrorCode::RateLimited`]: how long to wait before retrying.
 */
retry_after_ms?: number, };

export type EntryKind = "file" | "dir" | "other";

export type FileCategory = "folder" | "image" | "video" | "audio" | "document" | "code" | "archive" | "other";

export type FileEntry = { 
/**
 * The final path segment. On Windows drive roots this is like `C:`.
 */
name: string, 
/**
 * Absolute wire path (see [`crate::path`]), e.g. `/home/user/a.txt` or
 * `/C:/Users/user/a.txt`.
 */
path: string, kind: EntryKind, category: FileCategory, 
/**
 * Size in bytes (0 for folders).
 */
size: number, 
/**
 * Last modification time, Unix milliseconds.
 */
mtime_ms?: number, 
/**
 * The entry is a symbolic link; `kind`, `size` and `mtime_ms` describe
 * its target.
 */
is_symlink?: boolean, 
/**
 * The link target as stored in the link, when `is_symlink`.
 */
link_target?: string, 
/**
 * Dotfile on Unix, hidden attribute on Windows.
 */
hidden?: boolean, 
/**
 * The agent can't read this entry (listing succeeded, open won't).
 */
unreadable?: boolean, };

export type Volume = { 
/**
 * Wire path of the mount point: `/`, `/home`, `/C:`.
 */
mount_point: string, 
/**
 * Display label (volume label, or the mount point when there is none).
 */
label: string, 
/**
 * Filesystem type as the OS reports it (`ext4`, `apfs`, `NTFS`, ...).
 */
fs_type: string, total_bytes: number, 
/**
 * Bytes available to the agent's user.
 */
free_bytes: number, 
/**
 * `total_bytes - free_bytes` as the OS counts it.
 */
used_bytes: number, removable: boolean, read_only: boolean, };

export type Location = { node: string, path: string, };

export type ApiError = { error: ErrorBody, };

export type SessionInfo = { 
/**
 * No owner account exists yet; show the first-run screen.
 */
setup_required: boolean, 
/**
 * The signed-in user, if any.
 */
user: UserInfo | null, 
/**
 * Hub version (semver).
 */
version: string, 
/**
 * The hub runs with `dev_mode = true` (dev-only tools are available).
 */
dev_mode: boolean, };

export type UserInfo = { username: string, };

export type SetupRequest = { username: string, 
/**
 * At least [`MIN_PASSWORD_LEN`] characters.
 */
password: string, };

export type LoginRequest = { username: string, password: string, };

export type NodeList = { 
/**
 * Sorted by name.
 */
nodes: Array<NodeSummary>, };

export type NodeSummary = { 
/**
 * Stable id (a UUID). Admin endpoints use it.
 */
id: string, 
/**
 * Unique, URL-safe name (see `path::validate_node_name`). Browsing URLs
 * use it.
 */
name: string, online: boolean, 
/**
 * Last time the agent was connected (now, when online), Unix ms.
 */
last_seen_ms: number | null, 
/**
 * From the agent's last hello; empty until first connect.
 */
os: string, arch: string, hostname: string, agent_version: string, enrolled_at_ms: number, 
/**
 * Credential revoked; the agent can't connect until re-enrolled.
 */
revoked: boolean, 
/**
 * Last known volumes (kept while offline).
 */
volumes: Array<Volume>, };

export type ListResponse = { node: string, 
/**
 * Canonical wire path of the folder.
 */
path: string, 
/**
 * Unsorted; the UI sorts.
 */
entries: Array<FileEntry>, 
/**
 * The listing came from the hub's index because the node is offline.
 * Symlink targets and the `unreadable` flag aren't kept in the index.
 */
cached: boolean, };

export type StatResponse = { node: string, entry: FileEntry, };

export type CreateJoinTokenRequest = { 
/**
 * Name for the new node. When omitted, the agent's hostname (slugified,
 * de-duplicated) is used at join time.
 */
node_name?: string, 
/**
 * Re-enroll an existing node: joining with this token replaces that
 * node's credential (and clears a revocation) instead of adding a node.
 */
reenroll_node_id?: string, };

export type JoinTokenResponse = { 
/**
 * One-time token, shown once.
 */
token: string, expires_at_ms: number, 
/**
 * Ready-to-paste command, e.g.
 * `keepnet-agent join https://hub.example.lan --token kjt_...`.
 */
join_command: string, };

export type RenameNodeRequest = { name: string, };

export type AuditList = { 
/**
 * Newest first.
 */
entries: Array<AuditEntry>, };

export type AuditEntry = { id: number, at_ms: number, 
/**
 * `owner`, `agent:<node name>`, `cli`, or `anonymous`.
 */
actor: string, 
/**
 * Dotted action name, e.g. `auth.login`, `auth.login_failed`,
 * `node.enrolled`, `node.revoked`, `file.trash` (M4).
 */
action: string, 
/**
 * What was acted on: a location, node name, or username.
 */
target: string, 
/**
 * `ok` or an error code.
 */
result: string, 
/**
 * Extra detail (client IP, old name, ...).
 */
detail: string, };

export type UploadProbeResponse = { files: Array<UploadProbeFile>, };

export type UploadProbeFile = { 
/**
 * Relative path as sent, e.g. `photos/2024/a.jpg`.
 */
relative_path: string, size: number, };

export type PreviewKind = "image" | "converted_image" | "video" | "audio" | "pdf" | "office" | "markdown" | "text" | "none";

export type PreviewInfo = { node: string, entry: FileEntry, kind: PreviewKind, 
/**
 * Set when this hub can't show the preview, in words for the UI: a
 * missing tool ("Office previews need LibreOffice, which this hub
 * doesn't have"), a file over a size limit, and so on. The UI then shows
 * the metadata panel with this message.
 */
unavailable?: string, 
/**
 * The hub can make a thumbnail of this file.
 */
thumbnail: boolean, 
/**
 * Video and audio only.
 */
media?: MediaInfo, };

export type MediaInfo = { duration_ms?: number, 
/**
 * ffprobe's container name, e.g. `matroska,webm` or `mov,mp4,m4a,3gp,3g2,mj2`.
 */
container?: string, 
/**
 * ffprobe codec names, e.g. `h264`, `hevc`, `vp9`, `aac`, `opus`.
 */
video_codec?: string, audio_codec?: string, width?: number, height?: number, 
/**
 * Browsers can very likely play the raw file, so the UI streams it
 * from the raw endpoint (Range requests, native seeking). The UI still
 * falls back to the transcode stream if the player reports an error.
 */
direct_play: boolean, 
/**
 * The hub can transcode it (ffmpeg is available).
 */
transcode: boolean, };

export type HwAccel = "none" | "vaapi" | "qsv";

export type PreviewFeature = "image_thumbnails" | "heic" | "raw" | "tiff" | "psd" | "video_thumbnails" | "video_transcode" | "pdf_thumbnails" | "office";

export type ToolStatus = { 
/**
 * `ffmpeg`, `ffprobe`, `vips`, `magick`, `pdfium` or `libreoffice`.
 */
name: string, available: boolean, 
/**
 * Version string, when the tool reports one.
 */
version?: string, 
/**
 * Where it was found, or why it isn't usable.
 */
detail?: string, };

export type DisabledFeature = { feature: PreviewFeature, reason: string, };

export type PreviewCapabilities = { tools: Array<ToolStatus>, 
/**
 * Features that work on this hub.
 */
enabled: Array<PreviewFeature>, 
/**
 * Features turned off because a tool is missing.
 */
disabled: Array<DisabledFeature>, hw_accel: HwAccel, 
/**
 * Lower-case extensions without the dot that the hub can thumbnail
 * right now. The UI asks for thumbnails of these only.
 */
thumbnail_extensions: Array<string>, 
/**
 * Longest edge of a thumbnail, in pixels.
 */
thumbnail_px: number, 
/**
 * Bytes the text viewer loads per chunk (Range requests on the raw
 * endpoint).
 */
text_chunk_bytes: number, 
/**
 * Text files larger than this open read-only (quick edits are M4).
 */
text_edit_max_bytes: number, };

export type IndexSettings = { 
/**
 * Ignore patterns (see [`crate::ignore`]). Matching entries are neither
 * indexed nor searchable; browsing them still works.
 */
ignore: Array<string>, 
/**
 * Network mounts (wire paths of mount points) the owner opted in to.
 * Every other network mount is left out of the index.
 */
network_mounts: Array<string>, };

export type IndexSyncMode = "journal" | "full" | "reconcile" | "disabled";

export type IndexPhase = "starting" | "walking" | "reconciling" | "watching" | "disabled";

export type ExclusionReason = "pseudo" | "overlay" | "network" | "config";

export type ExcludedMount = { mount_point: string, fs_type: string, reason: ExclusionReason, };

export type NetworkMount = { mount_point: string, fs_type: string, enabled: boolean, };

export type WalkProgress = { dirs: number, entries: number, started_ms: number, };

export type AgentIndexStatus = { phase: IndexPhase, 
/**
 * Wire paths the walk starts from.
 */
roots: Array<string>, excluded: Array<ExcludedMount>, network_mounts: Array<NetworkMount>, 
/**
 * Folders with a live change watch.
 */
watched_dirs: number, 
/**
 * Folders covered by scheduled rescans instead (watch limit reached,
 * network mounts, watch errors).
 */
unwatched_dirs: number, last_full_scan_ms?: number, next_rescan_ms?: number, walk?: WalkProgress, 
/**
 * Problems worth showing, e.g. "inotify watch limit reached
 * (max_user_watches = 8192): 1,200 folders use scheduled rescans".
 */
errors: Array<string>, };

export type SearchQuery = { q: string, 
/**
 * Node names.
 */
node?: Array<string>, kind?: Array<FileCategory>, 
/**
 * Bytes, inclusive. Folders have size 0.
 */
min_size?: number, max_size?: number, 
/**
 * Unix ms, inclusive.
 */
modified_after?: number, modified_before?: number, 
/**
 * 1..=[`SEARCH_MAX_LIMIT`], default [`SEARCH_DEFAULT_LIMIT`].
 */
limit?: number, };

export type MatchKind = "exact" | "prefix" | "substring" | "path" | "filter";

export type SearchHit = { 
/**
 * Node name (for URLs).
 */
node: string, 
/**
 * Whether the node is online right now. Results from offline nodes come
 * from the index and can't be downloaded until the node is back.
 */
online: boolean, entry: FileEntry, matched: MatchKind, };

export type SearchResponse = { 
/**
 * The query as the hub understood it (trimmed).
 */
q: string, hits: Array<SearchHit>, 
/**
 * More results exist beyond `limit`.
 */
truncated: boolean, 
/**
 * Server-side time spent, in ms.
 */
took_ms: number, 
/**
 * A hint for the user, e.g. that short terms only match name starts.
 */
note?: string, };

export type IndexStatusList = { 
/**
 * Sorted by node name.
 */
nodes: Array<NodeIndexStatus>, };

export type NodeIndexStatus = { node_id: string, node: string, online: boolean, 
/**
 * The node's agent advertises the `index` capability (false for older
 * agents, and for nodes that never connected).
 */
supported: boolean, 
/**
 * Entries the hub holds for the node.
 */
entries: number, 
/**
 * When the hub last applied a change batch from the node.
 */
last_update_ms?: number, 
/**
 * The agent's last reported status (kept while offline).
 */
agent?: AgentIndexStatus, };

export type IndexSettingsView = { 
/**
 * The hub-wide ignore list.
 */
ignore: Array<string>, 
/**
 * [`crate::ignore::DEFAULT_IGNORE`], for a "restore defaults" button.
 */
default_ignore: Array<string>, 
/**
 * Sorted by node name.
 */
nodes: Array<NodeIndexSettings>, };

export type NodeIndexSettings = { node_id: string, node: string, 
/**
 * Network mounts the agent last reported, with whether each is opted in.
 * Opted-in mounts the agent no longer reports are listed too.
 */
network_mounts: Array<NetworkMount>, };

export type UpdateIgnoreRequest = { ignore: Array<string>, };

export type UpdateNetworkMountsRequest = { enabled: Array<string>, };

export const CSRF_HEADER = "x-keepnet-csrf";
export const CSRF_HEADER_VALUE = "1";
export const SESSION_COOKIE = "keepnet_session";
export const MIN_PASSWORD_LEN = 10;
export const SEARCH_MAX_LIMIT = 200;
export const SEARCH_DEFAULT_LIMIT = 50;
export const SEARCH_MAX_QUERY_CHARS = 256;
export const IGNORE_MAX_PATTERNS = 500;
export const IGNORE_MAX_PATTERN_LEN = 1024;

/** API route templates; fill `{name}` and `{*path}` placeholders. */
export const ROUTES = {
  session: "/api/v1/session",
  setup: "/api/v1/setup",
  login: "/api/v1/login",
  logout: "/api/v1/logout",
  logoutAll: "/api/v1/logout-all",
  nodes: "/api/v1/nodes",
  nodeList: "/api/v1/nodes/{node}/list",
  nodeStat: "/api/v1/nodes/{node}/stat",
  nodeRaw: "/api/v1/nodes/{node}/raw/{*path}",
  nodeZip: "/api/v1/nodes/{node}/zip",
  adminJoinTokens: "/api/v1/admin/join-tokens",
  adminNode: "/api/v1/admin/nodes/{id}",
  adminNodeRevoke: "/api/v1/admin/nodes/{id}/revoke",
  adminAudit: "/api/v1/admin/audit",
  devUploadProbe: "/api/v1/dev/upload-probe",
  previewCapabilities: "/api/v1/previews/capabilities",
  nodePreviewInfo: "/api/v1/nodes/{node}/preview/info",
  nodeThumb: "/api/v1/nodes/{node}/thumb/{*path}",
  nodePreviewImage: "/api/v1/nodes/{node}/preview/image/{*path}",
  nodePreviewPdf: "/api/v1/nodes/{node}/preview/pdf/{*path}",
  nodePreviewStream: "/api/v1/nodes/{node}/preview/stream/{*path}",
  search: "/api/v1/search",
  indexStatus: "/api/v1/index/status",
  indexSettings: "/api/v1/index/settings",
  indexIgnore: "/api/v1/index/settings/ignore",
  indexNodeNetworkMounts: "/api/v1/index/nodes/{id}/network-mounts",
  indexNodeRescan: "/api/v1/index/nodes/{id}/rescan",
} as const;
