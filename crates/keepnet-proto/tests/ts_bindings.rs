//! Generates `web/src/proto/generated.ts` from the proto types and fails when
//! the committed file is stale.
//!
//! Regenerate with:
//! `KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings`

use keepnet_proto::{agent, api, error, fs, ignore, names, path, routes};
use std::path::PathBuf;
use ts_rs::{Config, TS};

fn decl<T: TS>(cfg: &Config, out: &mut String) {
    out.push_str("export ");
    out.push_str(&T::decl(cfg));
    out.push_str("\n\n");
}

fn generate() -> String {
    let cfg = Config::new().with_large_int("number");
    let mut out = String::from(
        "// Generated from crates/keepnet-proto. Do not edit by hand.\n\
         // Regenerate: KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings\n\n",
    );
    // Shared building blocks.
    decl::<error::ErrorCode>(&cfg, &mut out);
    decl::<error::ErrorBody>(&cfg, &mut out);
    decl::<fs::EntryKind>(&cfg, &mut out);
    decl::<fs::FileCategory>(&cfg, &mut out);
    decl::<fs::FileEntry>(&cfg, &mut out);
    decl::<fs::Volume>(&cfg, &mut out);
    decl::<fs::EntryDetails>(&cfg, &mut out);
    decl::<fs::Place>(&cfg, &mut out);
    decl::<fs::PlaceKind>(&cfg, &mut out);
    decl::<path::Location>(&cfg, &mut out);
    // HTTP API, by area.
    decl::<api::ApiError>(&cfg, &mut out);
    decl::<api::SessionInfo>(&cfg, &mut out);
    decl::<api::UserInfo>(&cfg, &mut out);
    decl::<api::SetupRequest>(&cfg, &mut out);
    decl::<api::LoginRequest>(&cfg, &mut out);
    decl::<api::NodeList>(&cfg, &mut out);
    decl::<api::NodeSummary>(&cfg, &mut out);
    decl::<api::ListResponse>(&cfg, &mut out);
    decl::<api::StatResponse>(&cfg, &mut out);
    decl::<api::DetailsResponse>(&cfg, &mut out);
    decl::<api::CreateJoinTokenRequest>(&cfg, &mut out);
    decl::<api::JoinTokenResponse>(&cfg, &mut out);
    decl::<api::RenameNodeRequest>(&cfg, &mut out);
    decl::<api::AuditList>(&cfg, &mut out);
    decl::<api::AuditEntry>(&cfg, &mut out);
    decl::<api::PreviewKind>(&cfg, &mut out);
    decl::<api::PreviewInfo>(&cfg, &mut out);
    decl::<api::MediaInfo>(&cfg, &mut out);
    decl::<api::HwAccel>(&cfg, &mut out);
    decl::<api::PreviewFeature>(&cfg, &mut out);
    decl::<api::ToolStatus>(&cfg, &mut out);
    decl::<api::DisabledFeature>(&cfg, &mut out);
    decl::<api::PreviewCapabilities>(&cfg, &mut out);
    // Index and search (M2).
    decl::<agent::index::IndexSettings>(&cfg, &mut out);
    decl::<agent::index::IndexSyncMode>(&cfg, &mut out);
    decl::<agent::index::IndexPhase>(&cfg, &mut out);
    decl::<agent::index::ExclusionReason>(&cfg, &mut out);
    decl::<agent::index::ExcludedMount>(&cfg, &mut out);
    decl::<agent::index::NetworkMount>(&cfg, &mut out);
    decl::<agent::index::WalkProgress>(&cfg, &mut out);
    decl::<agent::index::AgentIndexStatus>(&cfg, &mut out);
    decl::<api::SearchQuery>(&cfg, &mut out);
    decl::<api::MatchKind>(&cfg, &mut out);
    decl::<api::SearchHit>(&cfg, &mut out);
    decl::<api::SearchResponse>(&cfg, &mut out);
    decl::<api::LargestFilesQuery>(&cfg, &mut out);
    decl::<api::LargestFile>(&cfg, &mut out);
    decl::<api::LargestFilesResponse>(&cfg, &mut out);
    decl::<api::IndexStatusList>(&cfg, &mut out);
    decl::<api::NodeIndexStatus>(&cfg, &mut out);
    decl::<api::IndexSettingsView>(&cfg, &mut out);
    decl::<api::NodeIndexSettings>(&cfg, &mut out);
    decl::<api::UpdateIgnoreRequest>(&cfg, &mut out);
    decl::<api::UpdateNetworkMountsRequest>(&cfg, &mut out);
    // File management (M4).
    decl::<api::ConflictMode>(&cfg, &mut out);
    decl::<api::ItemStatus>(&cfg, &mut out);
    decl::<api::ItemResult>(&cfg, &mut out);
    decl::<api::BatchResponse>(&cfg, &mut out);
    decl::<api::MkdirRequest>(&cfg, &mut out);
    decl::<api::RenameEntryRequest>(&cfg, &mut out);
    decl::<api::CopyMoveRequest>(&cfg, &mut out);
    decl::<api::PathsRequest>(&cfg, &mut out);
    decl::<api::TrashItem>(&cfg, &mut out);
    decl::<api::TrashIdsRequest>(&cfg, &mut out);
    decl::<api::PurgeResponse>(&cfg, &mut out);
    decl::<api::TrashList>(&cfg, &mut out);
    decl::<api::NodeTrash>(&cfg, &mut out);
    decl::<api::CreateUploadRequest>(&cfg, &mut out);
    decl::<api::UploadOpenStatus>(&cfg, &mut out);
    decl::<api::CreateUploadResponse>(&cfg, &mut out);
    decl::<api::UploadSession>(&cfg, &mut out);
    decl::<api::FinishUploadRequest>(&cfg, &mut out);
    decl::<api::SaveTextQuery>(&cfg, &mut out);
    decl::<api::PinList>(&cfg, &mut out);
    decl::<api::Pin>(&cfg, &mut out);
    decl::<api::CreatePinRequest>(&cfg, &mut out);
    decl::<api::RecentAction>(&cfg, &mut out);
    decl::<api::RecentList>(&cfg, &mut out);
    decl::<api::RecentItem>(&cfg, &mut out);
    decl::<api::RecordRecentRequest>(&cfg, &mut out);
    decl::<api::AuditQuery>(&cfg, &mut out);
    // Transfers between nodes (M5).
    decl::<api::TransferKind>(&cfg, &mut out);
    decl::<api::CreateTransferRequest>(&cfg, &mut out);
    decl::<api::TransferState>(&cfg, &mut out);
    decl::<api::TransferPhase>(&cfg, &mut out);
    decl::<api::TransferItemStatus>(&cfg, &mut out);
    decl::<api::TransferFileError>(&cfg, &mut out);
    decl::<api::TransferItem>(&cfg, &mut out);
    decl::<api::TransferJob>(&cfg, &mut out);
    decl::<api::TransferList>(&cfg, &mut out);
    decl::<api::TransferAnswer>(&cfg, &mut out);
    decl::<api::ResolveTransferRequest>(&cfg, &mut out);
    // Owner preferences.
    decl::<api::PrefTheme>(&cfg, &mut out);
    decl::<api::PrefView>(&cfg, &mut out);
    decl::<api::PrefSortKey>(&cfg, &mut out);
    decl::<api::PrefSortDir>(&cfg, &mut out);
    decl::<api::PrefSort>(&cfg, &mut out);
    decl::<api::PrefFolderView>(&cfg, &mut out);
    decl::<api::Prefs>(&cfg, &mut out);
    decl::<api::PrefsPatch>(&cfg, &mut out);
    decl::<api::PrefsResponse>(&cfg, &mut out);

    // Constants.
    let consts: &[(&str, &str)] = &[
        ("CSRF_HEADER", routes::CSRF_HEADER),
        ("CSRF_HEADER_VALUE", routes::CSRF_HEADER_VALUE),
        ("SESSION_COOKIE", routes::SESSION_COOKIE),
    ];
    for (k, v) in consts {
        out.push_str(&format!("export const {k} = {v:?};\n"));
    }
    out.push_str(&format!(
        "export const MIN_PASSWORD_LEN = {};\n",
        api::MIN_PASSWORD_LEN
    ));
    out.push_str(&format!(
        "export const SEARCH_MAX_LIMIT = {};\nexport const SEARCH_DEFAULT_LIMIT = {};\nexport const SEARCH_MAX_QUERY_CHARS = {};\n",
        api::SEARCH_MAX_LIMIT,
        api::SEARCH_DEFAULT_LIMIT,
        api::SEARCH_MAX_QUERY_CHARS
    ));
    out.push_str(&format!(
        "export const STORAGE_MAX_LIMIT = {};\nexport const STORAGE_DEFAULT_LIMIT = {};\n",
        api::STORAGE_MAX_LIMIT,
        api::STORAGE_DEFAULT_LIMIT
    ));
    out.push_str(&format!(
        "export const IGNORE_MAX_PATTERNS = {};\nexport const IGNORE_MAX_PATTERN_LEN = {};\n\n",
        ignore::MAX_PATTERNS,
        ignore::MAX_PATTERN_LEN
    ));
    out.push_str(&format!(
        "export const MAX_FINISHED_TRANSFERS = {};\nexport const MAX_ITEM_FAILURES = {};\nexport const MAX_BATCH_ITEMS = {};\nexport const MAX_RECENT = {};\nexport const UPLOAD_CHUNK_BYTES = {};\nexport const MAX_NAME_BYTES = {};\nexport const TRASH_DIR_NAME = {:?};\nexport const PARTIAL_PREFIX = {:?};\n\n",
        api::MAX_FINISHED_TRANSFERS,
        api::MAX_ITEM_FAILURES,
        api::MAX_BATCH_ITEMS,
        api::MAX_RECENT,
        api::UPLOAD_CHUNK_BYTES,
        names::MAX_NAME_BYTES,
        names::TRASH_DIR_NAME,
        names::PARTIAL_PREFIX
    ));
    out.push_str(&format!(
        "export const PREFS_MAX_FOLDER_VIEWS = {};\nexport const PREFS_MAX_START_FOLDERS = {};\n\n",
        api::PREFS_MAX_FOLDER_VIEWS,
        api::PREFS_MAX_START_FOLDERS
    ));
    let route_list: &[(&str, &str)] = &[
        ("session", routes::SESSION),
        ("setup", routes::SETUP),
        ("login", routes::LOGIN),
        ("logout", routes::LOGOUT),
        ("logoutAll", routes::LOGOUT_ALL),
        ("nodes", routes::NODES),
        ("nodeList", routes::NODE_LIST),
        ("nodeStat", routes::NODE_STAT),
        ("nodeDetails", routes::NODE_DETAILS),
        ("nodeRaw", routes::NODE_RAW),
        ("nodeZip", routes::NODE_ZIP),
        ("adminJoinTokens", routes::ADMIN_JOIN_TOKENS),
        ("adminNode", routes::ADMIN_NODE),
        ("adminNodeRevoke", routes::ADMIN_NODE_REVOKE),
        ("adminAudit", routes::ADMIN_AUDIT),
        ("previewCapabilities", routes::PREVIEW_CAPABILITIES),
        ("nodePreviewInfo", routes::NODE_PREVIEW_INFO),
        ("nodeThumb", routes::NODE_THUMB),
        ("nodePreviewImage", routes::NODE_PREVIEW_IMAGE),
        ("nodePreviewPdf", routes::NODE_PREVIEW_PDF),
        ("nodePreviewStream", routes::NODE_PREVIEW_STREAM),
        ("nodePreviewHls", routes::NODE_PREVIEW_HLS),
        ("search", routes::SEARCH),
        ("storageLargest", routes::STORAGE_LARGEST),
        ("indexStatus", routes::INDEX_STATUS),
        ("indexSettings", routes::INDEX_SETTINGS),
        ("indexIgnore", routes::INDEX_IGNORE),
        ("indexNodeNetworkMounts", routes::INDEX_NODE_NETWORK_MOUNTS),
        ("indexNodeRescan", routes::INDEX_NODE_RESCAN),
        ("nodeMkdir", routes::NODE_MKDIR),
        ("nodeRename", routes::NODE_RENAME),
        ("nodeCopy", routes::NODE_COPY),
        ("nodeMove", routes::NODE_MOVE),
        ("nodeTrash", routes::NODE_TRASH),
        ("nodeDelete", routes::NODE_DELETE),
        ("nodeTrashRestore", routes::NODE_TRASH_RESTORE),
        ("nodeTrashPurge", routes::NODE_TRASH_PURGE),
        ("nodeTrashEmpty", routes::NODE_TRASH_EMPTY),
        ("trash", routes::TRASH),
        ("nodeText", routes::NODE_TEXT),
        ("nodeUploads", routes::NODE_UPLOADS),
        ("upload", routes::UPLOAD),
        ("uploadFinish", routes::UPLOAD_FINISH),
        ("pins", routes::PINS),
        ("pin", routes::PIN),
        ("recent", routes::RECENT),
        ("prefs", routes::PREFS),
        ("audit", routes::AUDIT),
        ("transfers", routes::TRANSFERS),
        ("transfersClear", routes::TRANSFERS_CLEAR),
        ("transfer", routes::TRANSFER),
        ("transferCancel", routes::TRANSFER_CANCEL),
        ("transferPause", routes::TRANSFER_PAUSE),
        ("transferResume", routes::TRANSFER_RESUME),
        ("transferRetry", routes::TRANSFER_RETRY),
        ("transferResolve", routes::TRANSFER_RESOLVE),
    ];
    out.push_str("/** API route templates; fill `{name}` and `{*path}` placeholders. */\n");
    out.push_str("export const ROUTES = {\n");
    for (k, v) in route_list {
        out.push_str(&format!("  {k}: {v:?},\n"));
    }
    out.push_str("} as const;\n");
    out
}

#[test]
fn typescript_bindings_are_up_to_date() {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/src/proto/generated.ts");
    let fresh = generate();
    if std::env::var_os("KEEPNET_UPDATE_TS").is_some() {
        std::fs::write(&target, &fresh).expect("write generated.ts");
        return;
    }
    let current = std::fs::read_to_string(&target).unwrap_or_default();
    assert!(
        current == fresh,
        "web/src/proto/generated.ts is stale. Regenerate it with:\n  \
         KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings"
    );
}
