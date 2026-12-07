// Generated from crates/keepnet-proto. Do not edit by hand.
// Regenerate: KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings

export type ErrorCode = "invalid_request" | "unauthorized" | "forbidden" | "csrf_required" | "rate_limited" | "setup_required" | "already_set_up" | "invalid_token" | "node_not_found" | "node_offline" | "not_found" | "permission_denied" | "not_a_directory" | "is_a_directory" | "conflict" | "read_only_path" | "no_space" | "range_not_satisfiable" | "stale" | "cannot_trash" | "hash_mismatch" | "unsupported" | "timeout" | "cancelled" | "io" | "internal";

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

export type EntryDetails = { 
/**
 * Creation (birth) time, Unix milliseconds, where the filesystem keeps
 * one.
 */
created_ms?: number, 
/**
 * The owning user's name (Unix: from the uid, or the uid as a number
 * when it has no name; Windows: the owner account when it can be read).
 */
owner?: string, 
/**
 * The owning group's name (Unix only).
 */
group?: string, 
/**
 * Unix permission bits (`0o644` is 420); not set on Windows.
 */
mode?: number, 
/**
 * The read-only attribute (Windows) or no write permission for anyone
 * (Unix).
 */
read_only?: boolean, 
/**
 * For a folder: how many entries it holds directly (hidden ones
 * included). Not set for a folder the agent may not open.
 */
item_count?: number, 
/**
 * For an image: its width in pixels, read from the file's header (never
 * by decoding it). Not set when the format isn't recognized.
 */
width?: number, 
/**
 * For an image: its height in pixels (see `width`).
 */
height?: number, };

export type Place = { 
/**
 * Display name: "Home", "Documents", or the config entry's `name`.
 */
name: string, 
/**
 * Wire path of the folder.
 */
path: string, kind: PlaceKind, };

export type PlaceKind = "home" | "desktop" | "documents" | "downloads" | "pictures" | "music" | "videos" | "custom";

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
dev_mode: boolean, 
/**
 * Where to get this hub's source code (AGPL-3.0 section 13): the
 * `source_url` config key, else the URL baked in at build time. Absent
 * when neither is set; the UI then shows no source link.
 */
source_url?: string, };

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
volumes: Array<Volume>, 
/**
 * Online and its agent supports file changes (`fs.write`).
 */
writable: boolean, 
/**
 * Wire paths the agent refuses to write under (from its config, while
 * online). Writes there are disabled in the UI.
 */
read_only_paths: Array<string>, 
/**
 * Online and its agent supports verified copies between nodes (`hash`,
 * M5). A node needs this to be a transfer's source, and this plus
 * `writable` to be its destination.
 */
transfers: boolean, 
/**
 * Wire path of the agent user's home folder, from its last hello.
 */
home_path: string | null, 
/**
 * The agent's configured start folder (`start_path`), from its last
 * hello. The UI opens the node at the owner's own choice
 * ([`crate::api::Prefs::start_folders`]), else this, else
 * `home_path`, else `/`.
 */
start_path: string | null, 
/**
 * Shortcuts to folders on the node, from its last hello (kept while
 * offline). Volumes and shares are in `volumes`.
 */
places: Array<Place>, };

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

export type DetailsResponse = { node: string, entry: FileEntry, details: EntryDetails | null, 
/**
 * The answer came from the hub's index because the node is offline.
 */
cached: boolean, };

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
 * Text files larger than this open read-only; up to this size the text
 * viewer offers quick edits (`PUT /api/v1/nodes/{node}/text`).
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
limit?: number, 
/**
 * Leave out hidden entries: dotfiles, system-hidden files, and
 * anything inside a folder whose name starts with a dot (below the
 * node's index root). The UI sets
 * this while "Show hidden files" is off, unless the query itself names
 * a dotfile.
 */
exclude_hidden?: boolean, };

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

export type LargestFilesQuery = { 
/**
 * Only this node (its name). Every node when omitted. An unknown name is
 * 404 `node_not_found`.
 */
node?: string, 
/**
 * 1..=[`STORAGE_MAX_LIMIT`], default [`STORAGE_DEFAULT_LIMIT`].
 */
limit?: number, 
/**
 * `next_cursor` of the previous page; the first page when omitted. A
 * cursor that doesn't parse is 400 `invalid_request`.
 */
cursor?: string, 
/**
 * Leave out hidden files, exactly as search's `exclude_hidden` does.
 * The UI sets this while "Show hidden files" is off.
 */
exclude_hidden?: boolean, };

export type LargestFile = { 
/**
 * Node name (for URLs).
 */
node: string, 
/**
 * Whether the node is online right now (offline rows come from the
 * index and can't be downloaded or trashed until it is back).
 */
online: boolean, 
/**
 * Always a file (`kind` = `file`).
 */
entry: FileEntry, };

export type LargestFilesResponse = { items: Array<LargestFile>, 
/**
 * Pass as `cursor` for the next page; absent on the last page.
 */
next_cursor?: string, };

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

export type ConflictMode = "ask" | "replace" | "keep_both" | "skip";

export type ItemStatus = "done" | "conflict" | "skipped" | "failed";

export type ItemResult = { 
/**
 * The item as the request named it: a source path, a trash item id,
 * or an upload's target path.
 */
source: string, status: ItemStatus, 
/**
 * `done`: the entry as it is now (the copy, the moved or restored item,
 * the new folder). Absent for trash, delete and purge.
 */
entry?: FileEntry, 
/**
 * `conflict` and `skipped`: the entry already at the destination.
 */
existing?: FileEntry, 
/**
 * `done` for trash: where the item went.
 */
trash_item?: TrashItem, 
/**
 * `failed`: why. `cannot_trash` means the item has no trash on its
 * filesystem; the UI asks before deleting it permanently.
 */
error?: ErrorBody, };

export type BatchResponse = { node: string, 
/**
 * One per requested item, in request order.
 */
results: Array<ItemResult>, };

export type MkdirRequest = { path: string, };

export type RenameEntryRequest = { path: string, new_name: string, };

export type CopyMoveRequest = { sources: Array<string>, dest_dir: string, conflict?: ConflictMode, };

export type PathsRequest = { paths: Array<string>, };

export type TrashItem = { 
/**
 * Opaque id for restore and purge: the wire path of the item's entry
 * folder inside the trash, `<trash_dir>/<entry id>`.
 */
id: string, 
/**
 * The item's original name.
 */
name: string, 
/**
 * Where it was, as a wire path.
 */
original_path: string, deleted_at_ms: number, kind: EntryKind, category: FileCategory, 
/**
 * Bytes for a file; for a folder, the total recorded when it was
 * trashed (0 if unknown).
 */
size: number, 
/**
 * Wire path of the `.keepnet-trash` folder holding it.
 */
trash_dir: string, };

export type TrashIdsRequest = { ids: Array<string>, };

export type PurgeResponse = { purged: number, };

export type TrashList = { 
/**
 * Sorted by node name.
 */
nodes: Array<NodeTrash>, };

export type NodeTrash = { node: string, online: boolean, 
/**
 * The agent supports file changes (`fs.write`).
 */
writable: boolean, 
/**
 * Newest first. Empty while the node is offline (its trash lives on
 * the node).
 */
items: Array<TrashItem>, 
/**
 * Why the trash couldn't be read (offline, old agent, I/O error).
 */
error?: ErrorBody, };

export type CreateUploadRequest = { 
/**
 * Wire path of the folder the upload goes into.
 */
dir: string, 
/**
 * `/`-separated path below `dir`: `a.jpg`, or `photos/2024/a.jpg` for a
 * dropped folder. Every segment must be a valid name.
 */
relative_path: string, size: number, 
/**
 * The file's modification time, kept on the uploaded file.
 */
mtime_ms?: number, conflict?: ConflictMode, };

export type UploadOpenStatus = "ready" | "conflict" | "skipped";

export type CreateUploadResponse = { status: UploadOpenStatus, session?: UploadSession, existing?: FileEntry, };

export type UploadSession = { id: string, node: string, 
/**
 * Wire path the file will have (before any `keep_both` renaming at
 * finish).
 */
path: string, size: number, 
/**
 * Bytes the agent holds so far.
 */
offset: number, };

export type FinishUploadRequest = { 
/**
 * Overrides the mode the upload was opened with.
 */
conflict?: ConflictMode, };

export type SaveTextQuery = { path: string, base_size?: number, base_mtime_ms?: number, 
/**
 * Overwrite whatever is on disk now.
 */
force?: boolean, };

export type PinList = { 
/**
 * Oldest first (the order they were pinned).
 */
pins: Array<Pin>, };

export type Pin = { id: number, node: string, path: string, 
/**
 * Last path segment (the node name for `/`).
 */
name: string, 
/**
 * `dir` for a starred folder, `file` for a starred file. Pins made
 * before files could be starred are folders.
 */
kind: EntryKind, 
/**
 * From the name (and `kind`), for the icon.
 */
category: FileCategory, created_at_ms: number, };

export type CreatePinRequest = { node: string, path: string, 
/**
 * What is being starred; a folder when omitted (older clients only
 * pinned folders). `other` is refused.
 */
kind?: EntryKind, };

export type RecentAction = "opened" | "previewed" | "downloaded";

export type RecentList = { 
/**
 * Newest first, one row per file.
 */
items: Array<RecentItem>, };

export type RecentItem = { node: string, path: string, name: string, category: FileCategory, 
/**
 * The last thing done with it.
 */
action: RecentAction, at_ms: number, };

export type RecordRecentRequest = { node: string, path: string, action: RecentAction, };

export type AuditQuery = { 
/**
 * 1..=500, default 100.
 */
limit?: number, 
/**
 * Exclusive id cursor: entries older than this one.
 */
before?: number, 
/**
 * An exact action (`file.trash`) or a prefix ending in `.` (`file.`).
 */
action?: string, 
/**
 * Only entries whose target is on this node (`node:/...`).
 */
node?: string, 
/**
 * `ok`, or `error` for every failed entry.
 */
result?: string, 
/**
 * Substring of the target or detail, case-insensitive.
 */
q?: string, 
/**
 * One location, `node:/wire/path` (the Details pane's Activity tab):
 * entries whose target is that path or anything inside it, and moves
 * and renames whose destination is.
 */
target?: string, };

export type TransferKind = "copy" | "move";

export type CreateTransferRequest = { kind: TransferKind, source_node: string, sources: Array<string>, dest_node: string, dest_dir: string, conflict?: ConflictMode, };

export type TransferState = "queued" | "running" | "paused" | "waiting_node" | "needs_answer" | "done" | "failed" | "cancelled";

export type TransferPhase = "scanning" | "checking" | "copying" | "verifying" | "finishing" | "trashing";

export type TransferItemStatus = "pending" | "running" | "conflict" | "done" | "skipped" | "failed" | "cancelled";

export type TransferFileError = { 
/**
 * `/`-separated path below the item.
 */
rel: string, error: ErrorBody, };

export type TransferItem = { 
/**
 * Wire path on the source node.
 */
source: string, name: string, 
/**
 * `file` or `dir` (unknown until scanned: `file`).
 */
kind: EntryKind, status: TransferItemStatus, 
/**
 * The conflict mode in effect for this item.
 */
conflict: ConflictMode, 
/**
 * `done`: the copy's wire path on the destination node (a numbered name
 * with `keep_both`).
 */
dest?: string, 
/**
 * `conflict` and `skipped`: the entry already at the destination.
 */
existing?: FileEntry, bytes_total: number, 
/**
 * Bytes copied and confirmed (fsynced) by the destination, plus the
 * file in flight.
 */
bytes_done: number, 
/**
 * Files in the item (1 for a file item).
 */
files_total: number, 
/**
 * Files copied and verified.
 */
files_done: number, files_failed: number, 
/**
 * Symlinks and special files inside a folder, which aren't copied
 * between nodes.
 */
left_out: number, 
/**
 * A move whose copy is done but whose source stayed where it was, and
 * why (`read_only_path`, `cannot_trash`, `stale` when it changed after
 * it was copied, `invalid_request` when entries were left out).
 */
source_kept?: ErrorBody, 
/**
 * `failed`: why.
 */
error?: ErrorBody, 
/**
 * Files inside a folder item that failed (at most `MAX_ITEM_FAILURES`).
 */
failures?: Array<TransferFileError>, };

export type TransferJob = { id: string, kind: TransferKind, source_node: string, dest_node: string, dest_dir: string, state: TransferState, 
/**
 * While `running`.
 */
phase?: TransferPhase, 
/**
 * While `running`: the source wire path being worked on.
 */
current?: string, 
/**
 * `waiting_node`: the name of the node that is offline.
 */
waiting_for?: string, 
/**
 * Grows while folders are scanned.
 */
bytes_total: number, bytes_done: number, files_total: number, 
/**
 * Files copied and verified (equal BLAKE3 hashes on both nodes).
 */
files_done: number, 
/**
 * In request order.
 */
items: Array<TransferItem>, 
/**
 * `failed`: a summary. While retrying after a transient problem: the
 * last one.
 */
error?: ErrorBody, created_at_ms: number, updated_at_ms: number, finished_at_ms?: number, };

export type TransferList = { 
/**
 * Newest first: every unfinished job, every failed one (it still holds
 * its partial copy) and the newest `MAX_FINISHED_TRANSFERS` done or
 * cancelled ones.
 */
jobs: Array<TransferJob>, };

export type TransferAnswer = { 
/**
 * The item's source wire path.
 */
source: string, 
/**
 * `replace`, `keep_both` or `skip` (`ask` is refused).
 */
conflict: ConflictMode, };

export type ResolveTransferRequest = { answers: Array<TransferAnswer>, };

export type PrefTheme = "dark" | "light";

export type PrefView = "list" | "grid";

export type PrefSortKey = "name" | "size" | "mtime" | "kind";

export type PrefSortDir = "asc" | "desc";

export type PrefSort = { key: PrefSortKey, dir: PrefSortDir, };

export type PrefFolderView = { 
/**
 * The node's id (stable when the node is renamed).
 */
node_id: string, 
/**
 * Wire path of the folder.
 */
path: string, view: PrefView, };

export type Prefs = { 
/**
 * Show dotfiles and system-hidden files in listings, grids and search.
 */
show_hidden: boolean, 
/**
 * `null`: the default (dark).
 */
theme: PrefTheme | null, 
/**
 * `null`: by name, ascending.
 */
sort: PrefSort | null, 
/**
 * The view of a folder with no remembered view of its own. `null`:
 * list, or grid for a folder that is mostly images and videos.
 */
default_view: PrefView | null, 
/**
 * Views chosen for single folders, the most recently chosen last (at
 * most [`PREFS_MAX_FOLDER_VIEWS`]).
 */
folder_views: Array<PrefFolderView>, 
/**
 * The folder each node opens at, chosen with "Set as start folder":
 * node id -> wire path. A node without an entry opens at its agent's
 * `start_path`, else its home folder, else `/`.
 */
start_folders: { [key in string]: string }, 
/**
 * The Details pane beside the folder view is open.
 */
details_open: boolean, };

export type PrefsPatch = { show_hidden?: boolean, theme?: PrefTheme | null, sort?: PrefSort | null, default_view?: PrefView | null, folder_views?: Array<PrefFolderView>, start_folders?: { [key in string]: string }, details_open?: boolean, };

export type PrefsResponse = { prefs: Prefs, 
/**
 * When they last changed, Unix ms; 0 when never set.
 */
updated_at_ms: number, };

export const CSRF_HEADER = "x-keepnet-csrf";
export const CSRF_HEADER_VALUE = "1";
export const SESSION_COOKIE = "keepnet_session";
export const MIN_PASSWORD_LEN = 10;
export const SEARCH_MAX_LIMIT = 200;
export const SEARCH_DEFAULT_LIMIT = 50;
export const SEARCH_MAX_QUERY_CHARS = 256;
export const STORAGE_MAX_LIMIT = 200;
export const STORAGE_DEFAULT_LIMIT = 50;
export const IGNORE_MAX_PATTERNS = 500;
export const IGNORE_MAX_PATTERN_LEN = 1024;

export const MAX_FINISHED_TRANSFERS = 100;
export const MAX_ITEM_FAILURES = 20;
export const MAX_BATCH_ITEMS = 1000;
export const MAX_RECENT = 200;
export const UPLOAD_CHUNK_BYTES = 8388608;
export const MAX_NAME_BYTES = 255;
export const TRASH_DIR_NAME = ".keepnet-trash";
export const PARTIAL_PREFIX = ".keepnet-partial";

export const PREFS_MAX_FOLDER_VIEWS = 500;
export const PREFS_MAX_START_FOLDERS = 1000;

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
  nodeDetails: "/api/v1/nodes/{node}/details",
  nodeRaw: "/api/v1/nodes/{node}/raw/{*path}",
  nodeZip: "/api/v1/nodes/{node}/zip",
  adminJoinTokens: "/api/v1/admin/join-tokens",
  adminNode: "/api/v1/admin/nodes/{id}",
  adminNodeRevoke: "/api/v1/admin/nodes/{id}/revoke",
  adminAudit: "/api/v1/admin/audit",
  previewCapabilities: "/api/v1/previews/capabilities",
  nodePreviewInfo: "/api/v1/nodes/{node}/preview/info",
  nodeThumb: "/api/v1/nodes/{node}/thumb/{*path}",
  nodePreviewImage: "/api/v1/nodes/{node}/preview/image/{*path}",
  nodePreviewPdf: "/api/v1/nodes/{node}/preview/pdf/{*path}",
  nodePreviewStream: "/api/v1/nodes/{node}/preview/stream/{*path}",
  nodePreviewHls: "/api/v1/nodes/{node}/preview/hls/{*path}",
  search: "/api/v1/search",
  storageLargest: "/api/v1/storage/largest",
  indexStatus: "/api/v1/index/status",
  indexSettings: "/api/v1/index/settings",
  indexIgnore: "/api/v1/index/settings/ignore",
  indexNodeNetworkMounts: "/api/v1/index/nodes/{id}/network-mounts",
  indexNodeRescan: "/api/v1/index/nodes/{id}/rescan",
  nodeMkdir: "/api/v1/nodes/{node}/mkdir",
  nodeRename: "/api/v1/nodes/{node}/rename",
  nodeCopy: "/api/v1/nodes/{node}/copy",
  nodeMove: "/api/v1/nodes/{node}/move",
  nodeTrash: "/api/v1/nodes/{node}/trash",
  nodeDelete: "/api/v1/nodes/{node}/delete",
  nodeTrashRestore: "/api/v1/nodes/{node}/trash/restore",
  nodeTrashPurge: "/api/v1/nodes/{node}/trash/purge",
  nodeTrashEmpty: "/api/v1/nodes/{node}/trash/empty",
  trash: "/api/v1/trash",
  nodeText: "/api/v1/nodes/{node}/text",
  nodeUploads: "/api/v1/nodes/{node}/uploads",
  upload: "/api/v1/uploads/{id}",
  uploadFinish: "/api/v1/uploads/{id}/finish",
  pins: "/api/v1/pins",
  pin: "/api/v1/pins/{id}",
  recent: "/api/v1/recent",
  prefs: "/api/v1/prefs",
  audit: "/api/v1/audit",
  transfers: "/api/v1/transfers",
  transfersClear: "/api/v1/transfers/clear",
  transfer: "/api/v1/transfers/{id}",
  transferCancel: "/api/v1/transfers/{id}/cancel",
  transferPause: "/api/v1/transfers/{id}/pause",
  transferResume: "/api/v1/transfers/{id}/resume",
  transferRetry: "/api/v1/transfers/{id}/retry",
  transferResolve: "/api/v1/transfers/{id}/resolve",
} as const;
