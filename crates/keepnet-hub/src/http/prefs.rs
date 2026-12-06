//! `GET` and `PATCH /api/v1/prefs`: the signed-in user's view preferences.
//!
//! The whole `Prefs` document is one JSON row per user. A patch is checked
//! first, then merged into the stored document inside one write transaction,
//! so two devices changing different settings at once don't lose either.
//! Preferences are view settings, so changes aren't audited.

use super::extract::ApiJson;
use crate::auth::AuthUser;
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use crate::util::now_ms;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use keepnet_proto::api::{
    PREFS_MAX_FOLDER_VIEWS, PREFS_MAX_START_FOLDERS, PrefFolderView, Prefs, PrefsPatch,
    PrefsResponse,
};
use keepnet_proto::path;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::{BTreeMap, HashSet};

/// Longest node id accepted in a preference.
const MAX_NODE_ID_CHARS: usize = 64;
/// Longest path (bytes) accepted in a preference.
const MAX_PATH_BYTES: usize = 4096;

pub fn routes() -> Router<Shared> {
    Router::new().route(
        keepnet_proto::routes::PREFS,
        get(get_prefs).patch(patch_prefs),
    )
}

async fn get_prefs(
    State(state): State<Shared>,
    AuthUser(session): AuthUser,
) -> ApiResult<Json<PrefsResponse>> {
    let user = session.user_id;
    let resp = state.db.call(move |c| load(c, user)).await?;
    Ok(Json(resp))
}

async fn patch_prefs(
    State(state): State<Shared>,
    AuthUser(session): AuthUser,
    ApiJson(patch): ApiJson<PrefsPatch>,
) -> ApiResult<Json<PrefsResponse>> {
    let patch = check(patch)?;
    let user = session.user_id;
    let resp = state
        .db
        .call(move |c| {
            // Immediate: take the write lock before reading, so the merge
            // sees (and keeps) whatever a concurrent patch stored.
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let before = load(&tx, user)?;
            let mut prefs = before.prefs.clone();
            merge(&mut prefs, patch);
            // Nothing changed: no write, and `updated_at_ms` keeps meaning
            // "last real change" (0 while nothing was ever set).
            if prefs == before.prefs {
                return Ok(before);
            }
            let now = now_ms();
            let json = serde_json::to_string(&prefs)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            tx.execute(
                "INSERT INTO owner_prefs(user_id, prefs_json, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(user_id) DO UPDATE SET prefs_json = excluded.prefs_json, \
                 updated_at = excluded.updated_at",
                params![user, json, now],
            )?;
            tx.commit()?;
            Ok(PrefsResponse {
                prefs,
                updated_at_ms: now,
            })
        })
        .await?;
    Ok(Json(resp))
}

/// The stored document, or the defaults when there is none (or it can't be
/// read, which only a downgrade could cause).
fn load(conn: &Connection, user: i64) -> rusqlite::Result<PrefsResponse> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT prefs_json, updated_at FROM owner_prefs WHERE user_id = ?1",
            [user],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((json, updated)) => PrefsResponse {
            prefs: serde_json::from_str(&json).unwrap_or_default(),
            updated_at_ms: updated,
        },
        None => PrefsResponse {
            prefs: Prefs::default(),
            updated_at_ms: 0,
        },
    })
}

fn check_node_id(id: &str) -> ApiResult<()> {
    if id.is_empty() || id.chars().count() > MAX_NODE_ID_CHARS {
        return Err(ApiErr::invalid(format!(
            "a node id must be 1 to {MAX_NODE_ID_CHARS} characters"
        )));
    }
    Ok(())
}

fn check_path(raw: &str) -> ApiResult<String> {
    if raw.len() > MAX_PATH_BYTES {
        return Err(ApiErr::invalid(format!(
            "a path can be at most {MAX_PATH_BYTES} bytes"
        )));
    }
    path::normalize(raw).map_err(|e| ApiErr::invalid(e.to_string()))
}

/// Validates a patch and returns it with its paths normalized, folder views
/// without duplicates, and only the newest [`PREFS_MAX_FOLDER_VIEWS`].
fn check(mut patch: PrefsPatch) -> ApiResult<PrefsPatch> {
    if let Some(views) = patch.folder_views.take() {
        let mut checked: Vec<PrefFolderView> = Vec::with_capacity(views.len());
        for v in views {
            check_node_id(&v.node_id)?;
            checked.push(PrefFolderView {
                path: check_path(&v.path)?,
                ..v
            });
        }
        // The last choice for a folder wins, and keeps its place at the end.
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut newest_first: Vec<PrefFolderView> = Vec::new();
        for v in checked.into_iter().rev() {
            if seen.insert((v.node_id.clone(), v.path.clone())) {
                newest_first.push(v);
            }
        }
        newest_first.truncate(PREFS_MAX_FOLDER_VIEWS);
        newest_first.reverse();
        patch.folder_views = Some(newest_first);
    }
    if let Some(folders) = patch.start_folders.take() {
        if folders.len() > PREFS_MAX_START_FOLDERS {
            return Err(ApiErr::invalid(format!(
                "at most {PREFS_MAX_START_FOLDERS} start folders"
            )));
        }
        let mut checked = BTreeMap::new();
        for (node, p) in folders {
            check_node_id(&node)?;
            checked.insert(node, check_path(&p)?);
        }
        patch.start_folders = Some(checked);
    }
    Ok(patch)
}

/// Applies a checked patch: a present field replaces the stored one (and
/// `null` resets `theme`, `sort` and `default_view`); absent fields stay.
fn merge(prefs: &mut Prefs, patch: PrefsPatch) {
    // Destructured, so a new field can't be forgotten here.
    let PrefsPatch {
        show_hidden,
        theme,
        sort,
        default_view,
        folder_views,
        start_folders,
        details_open,
    } = patch;
    if let Some(v) = show_hidden {
        prefs.show_hidden = v;
    }
    if let Some(v) = theme {
        prefs.theme = v;
    }
    if let Some(v) = sort {
        prefs.sort = v;
    }
    if let Some(v) = default_view {
        prefs.default_view = v;
    }
    if let Some(v) = folder_views {
        prefs.folder_views = v;
    }
    if let Some(v) = start_folders {
        prefs.start_folders = v;
    }
    if let Some(v) = details_open {
        prefs.details_open = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::api::PrefView;

    fn view(node: &str, path: &str, view: PrefView) -> PrefFolderView {
        PrefFolderView {
            node_id: node.into(),
            path: path.into(),
            view,
        }
    }

    #[test]
    fn folder_views_dedupe_keeping_the_last_and_cap_at_the_newest() {
        let mut views = vec![
            view("n1", "/a", PrefView::List),
            view("n1", "/b", PrefView::List),
            view("n1", "/a/", PrefView::Grid),
        ];
        let p = check(PrefsPatch {
            folder_views: Some(views.clone()),
            ..PrefsPatch::default()
        })
        .unwrap();
        assert_eq!(
            p.folder_views.unwrap(),
            [
                view("n1", "/b", PrefView::List),
                view("n1", "/a", PrefView::Grid)
            ]
        );
        views = (0..PREFS_MAX_FOLDER_VIEWS + 3)
            .map(|i| view("n1", &format!("/d{i}"), PrefView::List))
            .collect();
        let kept = check(PrefsPatch {
            folder_views: Some(views),
            ..PrefsPatch::default()
        })
        .unwrap()
        .folder_views
        .unwrap();
        assert_eq!(kept.len(), PREFS_MAX_FOLDER_VIEWS);
        assert_eq!(kept[0].path, "/d3");
        assert_eq!(
            kept.last().unwrap().path,
            format!("/d{}", PREFS_MAX_FOLDER_VIEWS + 2)
        );
    }

    #[test]
    fn bad_paths_and_ids_are_rejected() {
        let bad = |p: PrefsPatch| check(p).is_err();
        assert!(bad(PrefsPatch {
            folder_views: Some(vec![view("n1", "relative", PrefView::List)]),
            ..PrefsPatch::default()
        }));
        assert!(bad(PrefsPatch {
            folder_views: Some(vec![view("", "/a", PrefView::List)]),
            ..PrefsPatch::default()
        }));
        assert!(bad(PrefsPatch {
            start_folders: Some(BTreeMap::from([("n".repeat(65), "/a".into())])),
            ..PrefsPatch::default()
        }));
        assert!(bad(PrefsPatch {
            start_folders: Some(BTreeMap::from([("n1".into(), "/a/../b".into())])),
            ..PrefsPatch::default()
        }));
    }
}
